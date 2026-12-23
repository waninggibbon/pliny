//! Text layout for lines of different sizes.
//!
//! GPUI shapes a single run of text at a single size. This module turns that into paragraphs:
//! each source line is shaped on its own, wrapped into rows, and given its own height. A
//! [`Column`] stacks them and answers the questions an editor asks, such as "where is byte 1,200?"
//! and "what is at this point?".
//!
//! Lines are shaped the first time something needs them. Until then their height is a guess.
//!
//! All coordinates are points from the top left of the text column. All offsets are UTF-8 bytes.

use std::ops::Range;
use std::rc::Rc;

use gpui::{Font, LineLayout, Pixels, TextRun, WindowTextSystem, font, px};
use unicode_segmentation::UnicodeSegmentation;

use crate::markdown::{Block, Line, Parsed, style};

pub const BODY_FONT: &str = "Charter";
pub const CODE_FONT: &str = "Menlo";
const CODE_SIZE: f32 = 15.0;
/// How far spaces that overflow the end of a row may push the cursor past the column.
const OVERHANG: f32 = 2.0;

impl Block {
    pub fn text_size(self) -> f32 {
        match self {
            Block::Body => 18.0,
            Block::Heading(1) => 34.0,
            Block::Heading(2) => 27.0,
            Block::Heading(3) => 22.0,
            Block::Heading(_) => 19.0,
            Block::Code => CODE_SIZE,
        }
    }

    pub fn row_height(self) -> f32 {
        let factor = match self {
            Block::Heading(_) => 1.3,
            Block::Body | Block::Code => 1.6,
        };
        self.text_size() * factor
    }

    fn base_style(self) -> u8 {
        match self {
            Block::Body => 0,
            Block::Heading(_) => style::BOLD,
            Block::Code => style::MONO,
        }
    }
}

/// The part of the text system that layout needs. Tests use one with made-up widths.
pub trait Shaper {
    /// Shapes text with no line breaks in it. `runs` holds byte lengths and font style flags.
    fn shape(&self, text: &str, size: f32, runs: &[(usize, u8)]) -> LineLayout;
    /// Ascent and descent of a font, both positive.
    fn metrics(&self, size: f32, flags: u8) -> (f32, f32);
}

/// Uses the window's own text system. A separate one would never forget the text it has shaped,
/// because only the window can tell it that a frame has ended.
pub struct GpuiShaper(pub Rc<WindowTextSystem>);

pub fn styled_font(flags: u8) -> Font {
    let family = if flags & style::MONO != 0 {
        CODE_FONT
    } else {
        BODY_FONT
    };
    let mut font = font(family);
    if flags & style::BOLD != 0 {
        font = font.bold();
    }
    if flags & style::ITALIC != 0 {
        font = font.italic();
    }
    font
}

impl Shaper for GpuiShaper {
    fn shape(&self, text: &str, size: f32, runs: &[(usize, u8)]) -> LineLayout {
        // GPUI shapes differently colored runs separately, which changes the spacing between them.
        // Every run here has the same color, and the real colors are only applied when painting,
        // so that fading a symbol can't move the text.
        let runs: Vec<TextRun> = runs
            .iter()
            .map(|(len, flags)| TextRun {
                len: *len,
                font: styled_font(*flags),
                ..TextRun::default()
            })
            .collect();
        let layout = self.0.layout_line(text, px(size), &runs, None);
        layout.split_at(text.len()).0
    }

    fn metrics(&self, size: f32, flags: u8) -> (f32, f32) {
        let font = self.0.resolve_font(&styled_font(flags));
        let descent = self.0.descent(font, px(size));
        (
            self.0.ascent(font, px(size)).into(),
            f32::from(descent).abs(),
        )
    }
}

/// Which row a position belongs to when it is both the end of one row and the start of the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Affinity {
    /// The start of the next row. The usual choice.
    #[default]
    Downstream,
    /// The end of the previous row, as after pressing Command-Right.
    Upstream,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
}

/// A run of text at one size, ready to paint.
pub struct Fragment {
    /// Start in bytes from the start of the line.
    pub start: usize,
    pub x: f32,
    pub layout: LineLayout,
}

/// One visual row of a wrapped line.
pub struct Row {
    /// Bytes from the start of the line, including the spaces at the end.
    pub range: Range<usize>,
    pub fragments: Vec<Fragment>,
    /// Every place the cursor can stand, and its x. Always has both ends of `range`.
    pub stops: Vec<(usize, f32)>,
}

impl Row {
    fn x_at(&self, offset: usize) -> f32 {
        let i = self.stops.partition_point(|(at, _)| *at < offset);
        self.stops[i.min(self.stops.len() - 1)].1
    }

    fn offset_at(&self, x: f32) -> usize {
        let i = self.stops.partition_point(|(_, at)| *at < x);
        let Some(&(after, after_x)) = self.stops.get(i) else {
            return self.range.end;
        };
        match i.checked_sub(1).map(|i| self.stops[i]) {
            Some((before, before_x)) if x - before_x < after_x - x => before,
            _ => after,
        }
    }
}

/// A shaped and wrapped line.
pub struct LineBox {
    pub rows: Vec<Row>,
    pub row_height: f32,
    /// Ascent and descent of the line's main font.
    pub metrics: (f32, f32),
}

impl LineBox {
    pub fn height(&self) -> f32 {
        self.row_height * self.rows.len() as f32
    }

    /// The row that a cursor at `offset` is drawn on.
    pub fn row_at(&self, offset: usize, affinity: Affinity) -> usize {
        let next = self.rows.partition_point(|row| row.range.start <= offset);
        let row = next.saturating_sub(1);
        if affinity == Affinity::Upstream && row > 0 && self.rows[row].range.start == offset {
            row - 1
        } else {
            row
        }
    }
}

/// Where the cursor can stand in `text`, given the glyphs' offsets and positions.
///
/// Usually each character has a glyph. When one glyph covers several characters, as in an "fi"
/// ligature, they share its width equally.
fn cursor_stops(text: &str, mut glyphs: Vec<(usize, f32)>, width: f32) -> Vec<(usize, f32)> {
    glyphs.sort_by_key(|(offset, _)| *offset);
    glyphs.dedup_by_key(|(offset, _)| *offset);
    glyphs.push((text.len(), width));
    let characters: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
    glyphs.retain(|(at, _)| *at == text.len() || characters.binary_search(at).is_ok());

    let mut stops = Vec::with_capacity(characters.len() + 1);
    let mut rest = characters.as_slice();
    let mut from_x = 0.0;
    for (to, to_x) in glyphs {
        let (inside, after) = rest.split_at(rest.partition_point(|at| *at < to));
        for (i, at) in inside.iter().enumerate() {
            stops.push((
                *at,
                from_x + (to_x - from_x) * i as f32 / inside.len() as f32,
            ));
        }
        rest = after;
        from_x = to_x;
    }
    stops.push((text.len(), width));
    stops
}

/// Splits a line into rows no wider than `width`, not counting the spaces at a row's end.
/// Returns indexes into `stops`.
fn wrap(text: &str, stops: &[(usize, f32)], width: f32) -> Vec<Range<usize>> {
    let mut breaks = unicode_linebreak::linebreaks(text)
        .map(|(at, _)| at)
        .peekable();
    let mut rows = Vec::new();
    let mut start = 0;
    let mut last_break = 0;
    for i in 0..stops.len() - 1 {
        let (at, _) = stops[i];
        while breaks.next_if(|b| *b < at).is_some() {}
        if breaks.peek() == Some(&at) && i > start {
            last_break = i;
        }
        let is_space = text[at..].starts_with([' ', '\t']);
        let end_x = stops[i + 1].1;
        if !is_space && end_x - stops[start].1 > width && i > start {
            let end = if last_break > start { last_break } else { i };
            rows.push(start..end);
            start = end;
        }
    }
    rows.push(start..stops.len() - 1);
    rows
}

/// Shapes and wraps one line. `text` has no line break.
pub fn lay_out_line(
    text: &str,
    block: Block,
    spans: &[(usize, u8)],
    width: f32,
    shaper: &dyn Shaper,
) -> LineBox {
    let base = block.base_style();
    let metrics = shaper.metrics(block.text_size(), base);

    // Inline code is smaller than the words around it, and GPUI shapes one size at a time.
    struct Segment {
        start: usize,
        size: f32,
        runs: Vec<(usize, u8)>,
    }
    let mut segments: Vec<Segment> = Vec::new();
    let mut at = 0;
    for (len, flags) in spans {
        let font = (flags & style::FONT) | base;
        let inline_code = block == Block::Body && flags & style::MONO != 0;
        let size = if inline_code {
            CODE_SIZE
        } else {
            block.text_size()
        };
        match segments.last_mut() {
            Some(segment) if segment.size == size => match segment.runs.last_mut() {
                Some((run, last)) if *last == font => *run += len,
                _ => segment.runs.push((*len, font)),
            },
            _ => segments.push(Segment {
                start: at,
                size,
                runs: vec![(*len, font)],
            }),
        }
        at += len;
    }

    let mut glyphs = Vec::new();
    let mut line_width = 0.0;
    let mut shaped: Vec<Fragment> = Vec::new();
    for segment in segments {
        let len: usize = segment.runs.iter().map(|(len, _)| len).sum();
        let part = &text[segment.start..segment.start + len];
        let mut layout = shaper.shape(part, segment.size, &segment.runs);
        // GPUI centers each piece of text in its row by its own ascent and descent. Giving every
        // piece the main font's keeps them all on one baseline.
        layout.ascent = px(metrics.0);
        layout.descent = px(metrics.1);
        for run in &layout.runs {
            for glyph in run.glyphs.iter() {
                let x = line_width + f32::from(glyph.position.x);
                glyphs.push((segment.start + glyph.index, x));
            }
        }
        let x = line_width;
        line_width += f32::from(layout.width);
        shaped.push(Fragment {
            start: segment.start,
            x,
            layout,
        });
    }

    let stops = cursor_stops(text, glyphs, line_width);
    let rows = wrap(text, &stops, width).into_iter().map(|row| {
        let (start, start_x) = stops[row.start];
        let (end, _) = stops[row.end];
        let fragments = shaped.iter().filter_map(|piece| {
            let from = start.max(piece.start);
            let to = end.min(piece.start + piece.layout.len);
            if from >= to {
                return None;
            }
            let skipped: Pixels = piece.layout.x_for_index(from - piece.start);
            let tail = piece.layout.split_at(from - piece.start).1;
            Some(Fragment {
                start: from,
                x: piece.x + f32::from(skipped) - start_x,
                layout: tail.split_at(to - from).0,
            })
        });
        let stops = &stops[row.start..=row.end];
        Row {
            range: start..end,
            fragments: fragments.collect(),
            stops: stops.iter().map(|(at, x)| (*at, x - start_x)).collect(),
        }
    });
    LineBox {
        rows: rows.collect(),
        row_height: block.row_height(),
        metrics,
    }
}

/// One line of the document in a [`Column`].
struct Entry {
    text: Box<str>,
    block: Block,
    spans: Vec<(usize, u8)>,
    laid_out: Option<LineBox>,
    /// The real height once laid out. A guess until then.
    height: f32,
}

impl Entry {
    fn new(text: &str, line: &Line, width: f32) -> Self {
        let mut entry = Self {
            text: text.into(),
            block: line.block,
            spans: line.spans.clone(),
            laid_out: None,
            height: 0.0,
        };
        entry.height = entry.guess_height(width);
        entry
    }

    fn guess_height(&self, width: f32) -> f32 {
        // Letters average a little under half an em in Charter.
        let text_width = self.text.chars().count() as f32 * self.block.text_size() * 0.47;
        (text_width / width).ceil().max(1.0) * self.block.row_height()
    }

    fn matches(&self, text: &str, line: &Line) -> bool {
        self.block == line.block
            && *self.text == text[line.range.clone()]
            && self.spans == line.spans
    }
}

/// All of a document's lines, stacked.
pub struct Column {
    shaper: Box<dyn Shaper>,
    width: f32,
    entries: Vec<Entry>,
    /// Where each line starts in the document, in bytes.
    starts: Vec<usize>,
    /// The top of each line, and the bottom of the last.
    tops: Vec<f32>,
}

/// A place in the text, and how to draw a cursor there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Position {
    pub offset: usize,
    pub affinity: Affinity,
}

impl From<usize> for Position {
    fn from(offset: usize) -> Self {
        let affinity = Affinity::Downstream;
        Self { offset, affinity }
    }
}

impl Column {
    pub fn new(shaper: Box<dyn Shaper>, width: f32) -> Self {
        Self {
            shaper,
            width,
            entries: Vec::new(),
            starts: Vec::new(),
            tops: vec![0.0],
        }
    }

    /// Takes on the document's new text. Lines that look the same keep their layout.
    pub fn update(&mut self, text: &str, parsed: &Parsed) {
        let lines = &parsed.lines;
        let common = self.entries.len().min(lines.len());
        let same = |entry: &Entry, line: &Line| entry.matches(text, line);
        let head = (0..common)
            .take_while(|i| same(&self.entries[*i], &lines[*i]))
            .count();
        let tail = (1..=common - head)
            .take_while(|i| {
                same(
                    &self.entries[self.entries.len() - i],
                    &lines[lines.len() - i],
                )
            })
            .count();
        let changed = lines[head..lines.len() - tail]
            .iter()
            .map(|line| Entry::new(&text[line.range.clone()], line, self.width));
        let old = head..self.entries.len() - tail;
        self.entries.splice(old, changed.collect::<Vec<_>>());
        self.starts = lines.iter().map(|line| line.range.start).collect();
        self.restack();
    }

    /// Changes the column's width. Every line has to be laid out again.
    pub fn set_width(&mut self, width: f32) {
        if width == self.width {
            return;
        }
        self.width = width;
        for entry in &mut self.entries {
            entry.laid_out = None;
            entry.height = entry.guess_height(width);
        }
        self.restack();
    }

    fn restack(&mut self) {
        self.tops.clear();
        self.tops.push(0.0);
        let mut top = 0.0;
        for entry in &self.entries {
            top += entry.height;
            self.tops.push(top);
        }
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn height(&self) -> f32 {
        self.tops[self.entries.len()]
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_laid_out(&self, line: usize) -> bool {
        self.entries[line].laid_out.is_some()
    }

    pub fn line_top(&self, line: usize) -> f32 {
        self.tops[line]
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.starts[line]
    }

    pub fn line_text(&self, line: usize) -> &str {
        &self.entries[line].text
    }

    pub fn line_style(&self, line: usize) -> (Block, &[(usize, u8)]) {
        let entry = &self.entries[line];
        (entry.block, &entry.spans)
    }

    /// The layout of a line that has been laid out.
    pub fn line_box(&self, line: usize) -> Option<&LineBox> {
        self.entries[line].laid_out.as_ref()
    }

    pub fn line_at(&self, offset: usize) -> usize {
        let next = self.starts.partition_point(|start| *start <= offset);
        next.saturating_sub(1)
    }

    pub fn line_at_y(&self, y: f32) -> usize {
        let tops = &self.tops[..self.entries.len()];
        tops.partition_point(|top| *top <= y).saturating_sub(1)
    }

    /// Lays out `lines` if they aren't already. Returns whether any height changed, in which case
    /// everything below has moved.
    pub fn lay_out(&mut self, lines: Range<usize>) -> bool {
        let mut moved = false;
        for entry in &mut self.entries[lines] {
            if entry.laid_out.is_none() {
                let shaper = &*self.shaper;
                let line = lay_out_line(&entry.text, entry.block, &entry.spans, self.width, shaper);
                moved |= line.height() != entry.height;
                entry.height = line.height();
                entry.laid_out = Some(line);
            }
        }
        if moved {
            self.restack();
        }
        moved
    }

    fn laid_out(&mut self, line: usize) -> &LineBox {
        self.lay_out(line..line + 1);
        match &self.entries[line].laid_out {
            Some(line) => line,
            None => unreachable!("lay_out fills in every line it is given"),
        }
    }

    /// The row a position is drawn on: its line, its row in the line, and its box.
    fn row_of(&mut self, position: Position) -> (usize, usize, Rect) {
        let line = self.line_at(position.offset);
        let offset = position.offset - self.starts[line];
        let laid_out = self.laid_out(line);
        let row = laid_out.row_at(offset, position.affinity);
        let height = laid_out.row_height;
        let x = laid_out.rows[row].x_at(offset);
        let rect = Rect {
            x: x.min(self.width + OVERHANG),
            y: self.tops[line] + height * row as f32,
            width: 0.0,
            height,
        };
        (line, row, rect)
    }

    /// The cursor's box, as tall as its row and with no width.
    pub fn cursor_rect(&mut self, position: Position) -> Rect {
        self.row_of(position).2
    }

    /// The text position closest to a point. Points above, below and beside the text count too.
    pub fn position_at(&mut self, x: f32, y: f32) -> Position {
        let mut line = self.line_at_y(y);
        self.lay_out(line..line + 1);
        // Laying the line out can show that it is shorter than we guessed.
        line = self.line_at_y(y);
        let top = self.tops[line];
        let laid_out = self.laid_out(line);
        let row = ((y - top) / laid_out.row_height).floor().max(0.0) as usize;
        let row = row.min(laid_out.rows.len() - 1);
        self.position_in_row(line, row, x)
    }

    fn position_in_row(&mut self, line: usize, row: usize, x: f32) -> Position {
        let start = self.starts[line];
        let rows = &self.laid_out(line).rows;
        let offset = rows[row].offset_at(x);
        let wraps_here = offset == rows[row].range.end && row + 1 < rows.len();
        Position {
            offset: start + offset,
            affinity: if wraps_here {
                Affinity::Upstream
            } else {
                Affinity::Downstream
            },
        }
    }

    /// The position one row up or down, as close as possible to `x`. `None` at the first or last
    /// row.
    pub fn vertical(&mut self, from: Position, down: bool, x: f32) -> Option<Position> {
        let (line, row, _) = self.row_of(from);
        let rows = self.laid_out(line).rows.len();
        let (line, row) = if down {
            if row + 1 < rows {
                (line, row + 1)
            } else if line + 1 < self.entries.len() {
                (line + 1, 0)
            } else {
                return None;
            }
        } else if row > 0 {
            (line, row - 1)
        } else {
            let above = line.checked_sub(1)?;
            (above, self.laid_out(above).rows.len() - 1)
        };
        Some(self.position_in_row(line, row, x))
    }

    /// Both ends of the row that a position is drawn on.
    pub fn row_ends(&mut self, position: Position) -> (Position, Position) {
        let (line, row, _) = self.row_of(position);
        let start = self.starts[line] + self.laid_out(line).rows[row].range.start;
        let end = self.position_in_row(line, row, f32::INFINITY);
        (start.into(), end)
    }

    /// One box for each row that `range` touches. A selected line break shows as a sliver after
    /// the end of its line.
    pub fn range_rects(&mut self, range: Range<usize>, show_breaks: bool) -> Vec<Rect> {
        let mut rects = Vec::new();
        if range.is_empty() {
            return rects;
        }
        let (first, last) = (self.line_at(range.start), self.line_at(range.end));
        self.lay_out(first..last + 1);
        for line in first..=last {
            let start = self.starts[line];
            let top = self.tops[line];
            let limit = self.width + OVERHANG;
            let Some(laid_out) = &self.entries[line].laid_out else {
                continue;
            };
            for (i, row) in laid_out.rows.iter().enumerate() {
                let from = range.start.max(start + row.range.start);
                let to = range.end.min(start + row.range.end);
                let ends_line = i + 1 == laid_out.rows.len();
                let line_end = start + row.range.end;
                let has_break =
                    show_breaks && ends_line && range.start <= line_end && range.end > line_end;
                if from > to || (from == to && !has_break) {
                    continue;
                }
                let x = row.x_at(from - start).min(limit);
                let end = row.x_at(to - start).min(limit);
                rects.push(Rect {
                    x,
                    y: top + laid_out.row_height * i as f32,
                    width: end - x + if has_break { 6.0 } else { 0.0 },
                    height: laid_out.row_height,
                });
            }
        }
        rects
    }
}

#[cfg(test)]
pub mod tests {
    use gpui::{FontId, GlyphId, ShapedGlyph, ShapedRun, point};

    use super::*;
    use crate::markdown::parse;

    /// Every character is half as wide as the text size, and italics are narrower.
    pub struct FakeShaper;

    impl Shaper for FakeShaper {
        fn shape(&self, text: &str, size: f32, runs: &[(usize, u8)]) -> LineLayout {
            assert!(!text.contains('\n'));
            let mut x = 0.0;
            let mut at = 0;
            let mut shaped = Vec::new();
            for (len, flags) in runs {
                let advance = if flags & style::ITALIC != 0 { 0.4 } else { 0.5 };
                let part = &text[at..at + len];
                let glyphs = part.grapheme_indices(true).map(|(i, _)| {
                    let glyph = ShapedGlyph {
                        id: GlyphId(1),
                        position: point(px(x), px(0.0)),
                        index: at + i,
                        is_emoji: false,
                    };
                    x += size * advance;
                    glyph
                });
                shaped.push(ShapedRun {
                    font_id: FontId(*flags as usize),
                    glyphs: glyphs.collect(),
                });
                at += len;
            }
            assert_eq!(at, text.len());
            LineLayout {
                font_size: px(size),
                width: px(x),
                ascent: px(size * 0.8),
                descent: px(size * 0.2),
                runs: shaped,
                len: text.len(),
            }
        }

        fn metrics(&self, size: f32, _: u8) -> (f32, f32) {
            (size * 0.8, size * 0.2)
        }
    }

    fn column(text: &str, width: f32) -> Column {
        let mut column = Column::new(Box::new(FakeShaper), width);
        column.update(text, &parse(text));
        column
    }

    fn rows(text: &str, width: f32) -> Vec<String> {
        let mut column = column(text, width);
        let mut out = Vec::new();
        for line in 0..column.len() {
            let text = column.line_text(line).to_owned();
            let rows = &column.laid_out(line).rows;
            out.extend(rows.iter().map(|row| text[row.range.clone()].to_owned()));
        }
        out
    }

    const MIXED: &str = "# Big heading that wraps\nBody text that is long enough to wrap as well\n\n\
                         ### Small\nLast `code` *line*";

    #[test]
    fn wraps_at_words_and_hangs_spaces() {
        // Body characters are 9 points wide, so ten fit.
        assert_eq!(rows("aaaa bbbb cccc", 90.0), ["aaaa bbbb ", "cccc"]);
        assert_eq!(rows("aaaa bbbbb     cc", 90.0), ["aaaa bbbbb     ", "cc"]);
        assert_eq!(rows("aaaaaaaaaaaaaaa b", 90.0), ["aaaaaaaaaa", "aaaaa b"]);
        assert_eq!(rows("well-known things", 90.0), ["well-known ", "things"]);
        assert_eq!(rows("", 90.0), [""]);
        assert_eq!(
            rows("これは日本語の文章です。", 90.0),
            ["これは日本語の文章で", "す。"]
        );
    }

    #[test]
    fn rows_cover_the_line_with_no_gaps() {
        let mut column = column(MIXED, 120.0);
        for line in 0..column.len() {
            let len = column.line_text(line).len();
            let laid_out = column.laid_out(line);
            let mut at = 0;
            for row in &laid_out.rows {
                assert_eq!(row.range.start, at);
                at = row.range.end;
                let shaped: usize = row.fragments.iter().map(|f| f.layout.len).sum();
                assert_eq!(shaped, row.range.len());
                assert!(
                    row.stops
                        .windows(2)
                        .all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1)
                );
            }
            assert_eq!(at, len);
        }
    }

    #[test]
    fn lines_stack_with_their_own_heights() {
        let mut column = column("# A\nb\n`c`\n```", 500.0);
        column.lay_out(0..4);
        let tops: Vec<f32> = (0..4).map(|i| column.line_top(i)).collect();
        let expected = [0.0, 44.2, 73.0, 101.8];
        assert!(
            tops.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.01),
            "{tops:?}"
        );
        assert!((column.height() - 125.8).abs() < 0.01);
    }

    /// The strongest check of layout and hit testing: clicking on any cursor gives it back.
    #[test]
    fn clicking_a_cursor_returns_its_position() {
        for width in [60.0, 120.0, 333.0, 5000.0] {
            let mut column = column(MIXED, width);
            column.lay_out(0..column.len());
            let ends: Vec<usize> = (0..=MIXED.len())
                .filter(|i| MIXED.is_char_boundary(*i))
                .collect();
            for offset in ends {
                let rect = column.cursor_rect(offset.into());
                let found = column.position_at(rect.x, rect.y + rect.height / 2.0);
                assert_eq!(found, offset.into(), "width {width}");
                assert_eq!(column.cursor_rect(found), rect);
            }
        }
    }

    #[test]
    fn a_wrap_point_has_a_cursor_on_both_rows() {
        let mut column = column("aaaa bbbb cccc", 90.0);
        let after = column.cursor_rect(10.into());
        assert_eq!((after.x, after.y.round()), (0.0, 29.0));
        let end = column.position_at(500.0, 5.0);
        assert_eq!(end.offset, 10);
        assert_eq!(end.affinity, Affinity::Upstream);
        let before = column.cursor_rect(end);
        assert_eq!((before.x, before.y), (90.0, 0.0));
        assert_eq!(column.row_ends(end), (0.into(), end));
        assert_eq!(column.row_ends(10.into()), (10.into(), 14.into()));
    }

    #[test]
    fn vertical_movement_keeps_x_and_visits_every_row() {
        let mut column = column(MIXED, 120.0);
        column.lay_out(0..column.len());
        let rows: usize = (0..column.len())
            .map(|i| column.laid_out(i).rows.len())
            .sum();
        let x = 55.0;
        let mut at = column.position_at(x, 1.0);
        let mut visited = vec![at];
        while let Some(next) = column.vertical(at, true, x) {
            let (from, to) = (column.cursor_rect(at), column.cursor_rect(next));
            assert!((to.y - from.bottom()).abs() < 0.01);
            // Never off by more than half of the widest character, unless the row is too short.
            let (_, end) = column.row_ends(next);
            let end_x = column.cursor_rect(end).x;
            assert!((to.x - x).abs() <= 8.6 || end_x < x, "{to:?}");
            at = next;
            visited.push(at);
        }
        assert_eq!(visited.len(), rows);
        while let Some(next) = column.vertical(at, false, x) {
            visited.pop();
            assert_eq!(Some(&next), visited.last());
            at = next;
        }
        assert_eq!(visited.len(), 1);
    }

    #[test]
    fn selection_boxes_meet_and_match_their_rows() {
        let mut column = column(MIXED, 120.0);
        let rects = column.range_rects(3..MIXED.len() - 2, true);
        for pair in rects.windows(2) {
            assert!((pair[0].bottom() - pair[1].y).abs() < 0.01);
        }
        let heights: Vec<f32> = rects.iter().map(|r| r.height).collect();
        assert!(heights.contains(&Block::Heading(1).row_height()));
        assert!(heights.contains(&Block::Body.row_height()));
        // The empty line's break still shows.
        assert!(rects.iter().any(|r| r.x == 0.0 && r.width == 6.0));
        assert_eq!(column.range_rects(4..4, true), []);
    }

    #[test]
    fn characters_in_a_ligature_share_its_width() {
        let stops = cursor_stops("affix", vec![(0, 0.0), (1, 10.0), (4, 40.0)], 50.0);
        let expected = [
            (0, 0.0),
            (1, 10.0),
            (2, 20.0),
            (3, 30.0),
            (4, 40.0),
            (5, 50.0),
        ];
        assert_eq!(stops, expected);
        // A combining mark with its own glyph is not a place to stop.
        let stops = cursor_stops("e\u{301}a", vec![(0, 0.0), (1, 5.0), (3, 9.0)], 18.0);
        assert_eq!(stops, [(0, 0.0), (3, 9.0), (4, 18.0)]);
    }

    #[test]
    fn an_edit_keeps_the_layout_of_other_lines() {
        let mut column = column(MIXED, 120.0);
        column.lay_out(0..column.len());
        let edited = MIXED.replacen("Body", "Some body", 1);
        column.update(&edited, &parse(&edited));
        let laid_out: Vec<bool> = (0..5).map(|i| column.is_laid_out(i)).collect();
        assert_eq!(laid_out, [true, false, true, true, true]);
        // Opening a code fence changes every line after it.
        let edited = MIXED.replacen("\n\n", "\n```\n", 1);
        column.update(&edited, &parse(&edited));
        let laid_out: Vec<bool> = (0..5).map(|i| column.is_laid_out(i)).collect();
        assert_eq!(laid_out, [true, false, false, false, false]);
    }
}
