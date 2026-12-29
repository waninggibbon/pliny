use std::{
    ops::Range,
    rc::Rc,
    sync::{Arc, LazyLock},
};

use gpui::{
    Bounds, Corners, Font, FontFeatures, FontWeight, LineLayout, Pixels, Point, SharedString, Size,
    StrikethroughStyle, TextRun, Window, fill, font, point, px, size,
};
use pliny_doc::Alignment;
use unicode_linebreak::linebreaks;
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    piece::{Leaf, Picture, Piece, PieceKind, Span, SpanStyle},
    tokens::Tokens,
};

/// How far a footnote's number is raised, as a part of the text's size.
const REFERENCE_RISE: f32 = 0.35;

/// How far a line through text is above the baseline, as a part of the text's size.
const STRIKETHROUGH_RISE: f32 = 0.28;

/// The cursor has no place inside letters that a font draws as one, such as "fi".
static LETTERS_APART: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("liga".into(), 0)])));

/// Lays out the pieces of a document that are on screen, or near it.
///
/// Each frame calls the methods after [`TextLayout::new`] in the order they're listed. A piece is
/// known by its slot, which counts from zero in the order the frame laid them out.
pub(crate) struct TextLayout {
    tokens: Rc<Tokens>,
    last_frame: Vec<LaidOut>,
    frame: Vec<LaidOut>,
    origins: Vec<Point<Pixels>>,
}

struct LaidOut {
    tokens: Rc<Tokens>,
    source: Rc<Piece>,
    width: Pixels,
    is_first: bool,
    geometry: Rc<Geometry>,
}

/// Where the text of one piece is, measured from the piece's top left corner.
///
/// Offsets count bytes from the start of a leaf's text. Nothing here says that later text is
/// further right.
pub(crate) struct Geometry {
    height: Pixels,
    rows: Vec<Row>,
    /// One for each row.
    drawn_rows: Vec<DrawnRow>,
    lines: Vec<Line>,
    grid: Vec<Bounds<Pixels>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub leaf: usize,
    /// If the text wraps, the next row starts where this one ends.
    pub range: Range<usize>,
    pub bounds: Bounds<Pixels>,
}

struct DrawnRow {
    line: usize,
    /// Where the line would start if all of it was on this row.
    line_x: Pixels,
    baseline: Pixels,
}

/// Text between two line breaks, before it's wrapped.
struct Line {
    segments: Vec<Segment>,
    /// The places a cursor can go, in order.
    stops: Vec<Stop>,
    breaks: Vec<Break>,
    /// Whether some of the text runs from right to left. The line's rows can't be cut out of it
    /// then, because each has its own order.
    is_reordered: bool,
}

struct Stop {
    offset: usize,
    /// From the line's start.
    x: Pixels,
    /// How wide the text before it is. It's `x` if the text runs from left to right.
    advance: Pixels,
}

/// A place where a row can end.
struct Break {
    offset: usize,
    /// Spaces between this and `offset` can hang over the edge.
    text_end: usize,
}

struct Segment {
    range: Range<usize>,
    x: Pixels,
    size: Pixels,
    rise: Pixels,
    content: SegmentContent,
}

enum SegmentContent {
    Text(Arc<LineLayout>, Vec<Span>),
    Picture(Picture, Size<Pixels>),
}

/// How to shape the text of one piece.
struct Shaper<'a> {
    tokens: &'a Tokens,
    window: &'a Window,
    /// The space for text and pictures.
    width: Pixels,
    family: SharedString,
    size: Pixels,
    line_height: Pixels,
    weight: FontWeight,
}

impl TextLayout {
    pub fn new(tokens: Rc<Tokens>) -> Self {
        Self {
            tokens,
            last_frame: Vec::new(),
            frame: Vec::new(),
            origins: Vec::new(),
        }
    }

    /// The next frame lays everything out again.
    pub fn set_tokens(&mut self, tokens: Rc<Tokens>) {
        self.tokens = tokens;
    }

    /// A frame can start again before it's painted.
    pub fn start_frame(&mut self) {
        self.last_frame = std::mem::take(&mut self.frame);
        self.origins.clear();
    }

    /// Returns the piece's height. The first piece of the draft has no space above it.
    pub fn lay_out(
        &mut self,
        piece: &Rc<Piece>,
        width: Pixels,
        is_first: bool,
        window: &Window,
    ) -> Pixels {
        let is_same = |old: &LaidOut| {
            Rc::ptr_eq(&old.tokens, &self.tokens)
                && old.width == width
                && old.is_first == is_first
                && old.source == *piece
        };
        let geometry = match self.last_frame.iter().find(|old| is_same(old)) {
            Some(old) => old.geometry.clone(),
            None => Rc::new(Geometry::new(piece, width, is_first, &self.tokens, window)),
        };
        let height = geometry.height;
        self.frame.push(LaidOut {
            tokens: self.tokens.clone(),
            source: piece.clone(),
            width,
            is_first,
            geometry,
        });
        self.origins.push(Point::default());
        height
    }

    pub fn prepaint(&mut self, slot: usize, origin: Point<Pixels>) {
        if let Some(place) = self.origins.get_mut(slot) {
            *place = origin;
        }
    }

    /// Where the piece's text is.
    pub fn geometry(&self, slot: usize) -> Option<&Geometry> {
        let laid_out = self.frame.get(slot)?;
        Some(&laid_out.geometry)
    }

    /// `inverted` holds stretches of leaves, by the index of the leaf, whose letters take the
    /// color of the page.
    pub fn paint(
        &self,
        slot: usize,
        inverted: &[(usize, Range<usize>)],
        window: &mut Window,
    ) -> gpui::Result<()> {
        match self.frame.get(slot).zip(self.origins.get(slot)) {
            Some((laid_out, origin)) => {
                let geometry = &laid_out.geometry;
                geometry.paint(*origin, &self.tokens, inverted, window)
            }
            None => Ok(()),
        }
    }
}

impl Geometry {
    fn new(piece: &Piece, width: Pixels, is_first: bool, tokens: &Tokens, window: &Window) -> Self {
        let shaper = Shaper {
            tokens,
            window,
            width,
            family: piece.kind.font_family(tokens),
            size: piece.kind.text_size(tokens),
            line_height: piece.kind.line_height(tokens),
            weight: piece.kind.weight(tokens),
        };
        let mut geometry = Self {
            height: px(0.),
            rows: Vec::new(),
            drawn_rows: Vec::new(),
            lines: Vec::new(),
            grid: Vec::new(),
        };
        if let PieceKind::Table { alignments } = &piece.kind {
            geometry.add_table(piece, alignments, &shaper);
        } else {
            let (above, below) = piece.kind.spaces(tokens);
            if !is_first {
                geometry.height = above;
            }
            for (index, leaf) in piece.leaves.iter().enumerate() {
                let lines = shaper.shape(leaf);
                let start = point(px(0.), geometry.height);
                let height = geometry.add_leaf((index, leaf), lines, start, width, &shaper);
                geometry.height += height;
            }
            geometry.height += below;
        }
        geometry
    }

    /// Wraps a leaf's lines and returns their height.
    fn add_leaf(
        &mut self,
        (index, leaf): (usize, &Leaf),
        lines: Vec<Line>,
        origin: Point<Pixels>,
        width: Pixels,
        shaper: &Shaper,
    ) -> Pixels {
        let mut place = origin;
        for line in lines {
            let rows = line.wrap(width);
            let last = rows.len().saturating_sub(1);
            if !line.is_reordered || last == 0 {
                place.y += self.add_line(index, line, rows, place, shaper);
                continue;
            }
            for (row, range) in rows.into_iter().enumerate() {
                let text = leaf.text.get(range.clone()).unwrap_or_default();
                // The space that a row wraps at can be drawn at its left, and would push it over.
                let text = if row == last { text } else { text.trim_end() };
                let line = Line::new(leaf, range.start, text, shaper);
                place.y += self.add_line(index, line, vec![range], place, shaper);
            }
        }
        place.y - origin.y
    }

    /// Adds rows that are parts of one line, and returns their height.
    fn add_line(
        &mut self,
        leaf: usize,
        line: Line,
        rows: Vec<Range<usize>>,
        origin: Point<Pixels>,
        shaper: &Shaper,
    ) -> Pixels {
        let below_baseline = shaper.below_baseline();
        let mut top = origin.y;
        for range in rows {
            let start = line.x_at(range.start);
            let height = line
                .picture_height(&range)
                .map_or(px(0.), |picture| picture + below_baseline)
                .max(shaper.line_height);
            self.rows.push(Row {
                leaf,
                bounds: Bounds::new(
                    point(origin.x, top),
                    size(line.x_at(range.end) - start, height),
                ),
                range,
            });
            self.drawn_rows.push(DrawnRow {
                line: self.lines.len(),
                line_x: origin.x - start,
                baseline: top + height - below_baseline,
            });
            top += height;
        }
        self.lines.push(line);
        top - origin.y
    }

    fn add_table(&mut self, piece: &Piece, alignments: &[Alignment], shaper: &Shaper) {
        let padding = shaper.tokens.cell_padding;
        let mut cells: Vec<(usize, &Leaf, Vec<Line>)> = Vec::new();
        let columns = piece.leaves.iter().map(|leaf| leaf.column + 1).max();
        let mut natural = vec![px(0.); columns.unwrap_or(0)];
        for (index, leaf) in piece.leaves.iter().enumerate() {
            let lines = shaper.shape(leaf);
            if let Some(column) = natural.get_mut(leaf.column) {
                *column = (*column).max(text_width(&lines) + padding * 2.);
            }
            cells.push((index, leaf, lines));
        }
        let widths = column_widths(&natural, shaper.width);
        let mut top = px(0.);
        let mut cells = cells.into_iter().peekable();
        while let Some(row) = cells.peek().map(|(_, leaf, _)| leaf.row) {
            let mut bottom = top + shaper.line_height + padding;
            let mut left = px(0.);
            let mut next_column = 0;
            while let Some((index, leaf, lines)) = cells.next_if(|(_, leaf, _)| leaf.row == row) {
                let skipped = widths.iter().take(leaf.column).skip(next_column);
                left += skipped.copied().sum::<Pixels>();
                next_column = leaf.column + 1;
                let column = widths.get(leaf.column).copied().unwrap_or_default();
                let inside = (column - padding * 2.).max(px(1.));
                let space = (inside - text_width(&lines)).max(px(0.));
                let shift = match alignments.get(leaf.column) {
                    Some(Alignment::Center) => space / 2.,
                    Some(Alignment::Right) => space,
                    _ => px(0.),
                };
                let origin = point(left + padding + shift, top + padding / 2.);
                let height = self.add_leaf((index, leaf), lines, origin, inside, shaper);
                bottom = bottom.max(top + height + padding);
                left += column;
            }
            let mut left = px(0.);
            for column in &widths {
                let cell = Bounds::new(point(left, top), size(*column, bottom - top));
                self.grid.push(cell);
                left += *column;
            }
            top = bottom;
        }
        self.height = top;
    }

    fn drawn_line(&self, row: usize) -> Option<(&Row, &DrawnRow, &Line)> {
        let drawn = self.drawn_rows.get(row)?;
        Some((self.rows.get(row)?, drawn, self.lines.get(drawn.line)?))
    }

    fn paint(
        &self,
        origin: Point<Pixels>,
        tokens: &Tokens,
        inverted: &[(usize, Range<usize>)],
        window: &mut Window,
    ) -> gpui::Result<()> {
        let width = tokens.line_width;
        for cell in &self.grid {
            let cell = *cell + origin;
            let across = size(cell.size.width + width, width);
            let down = size(width, cell.size.height);
            for edge in [
                Bounds::new(cell.origin, across),
                Bounds::new(cell.bottom_left(), across),
                Bounds::new(cell.origin, down),
                Bounds::new(cell.top_right(), down),
            ] {
                window.paint_quad(fill(edge, tokens.line));
            }
        }
        for (row, drawn) in self.rows.iter().zip(&self.drawn_rows) {
            if let Some(line) = self.lines.get(drawn.line) {
                let start = origin + point(drawn.line_x, drawn.baseline);
                let in_leaf = inverted.iter().filter(|(leaf, _)| *leaf == row.leaf);
                let in_leaf: Vec<Range<usize>> = in_leaf.map(|(_, range)| range.clone()).collect();
                line.paint(&row.range, start, tokens, &in_leaf, window)?;
            }
        }
        Ok(())
    }

    /// In reading order. Every leaf has at least one.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// `row` is an index into [`Geometry::rows`].
    pub fn cursor_x(&self, row: usize, offset: usize) -> Pixels {
        self.drawn_line(row)
            .map_or(px(0.), |(_, drawn, line)| drawn.line_x + line.x_at(offset))
    }

    /// The place in the row where a cursor is closest to `x`.
    pub fn offset_at(&self, row: usize, x: Pixels) -> usize {
        let Some((row, drawn, line)) = self.drawn_line(row) else {
            return 0;
        };
        let distance = |stop: &&Stop| (drawn.line_x + stop.x - x).abs();
        line.stops
            .iter()
            .filter(|stop| (row.range.start..=row.range.end).contains(&stop.offset))
            .min_by(|a, b| distance(a).cmp(&distance(b)))
            .map_or(row.range.start, |stop| stop.offset)
    }

    /// The left and right edges of each part of a range of the row's text.
    pub fn edges(&self, row: usize, range: Range<usize>) -> Vec<Range<Pixels>> {
        vec![self.cursor_x(row, range.start)..self.cursor_x(row, range.end)]
    }
}

/// Narrow columns keep their width, and the others share what's left.
fn column_widths(natural: &[Pixels], width: Pixels) -> Vec<Pixels> {
    let mut widths = natural.to_vec();
    let mut order: Vec<&mut Pixels> = widths.iter_mut().collect();
    order.sort();
    let mut left = width;
    let mut count = order.len();
    for column in order {
        *column = (*column).min(left / count as f32).floor();
        left -= *column;
        count -= 1;
    }
    widths
}

fn text_width(lines: &[Line]) -> Pixels {
    let widths = lines.iter().filter_map(|line| line.stops.last());
    widths.map(|stop| stop.x).fold(px(0.), Pixels::max).ceil()
}

impl Shaper<'_> {
    fn font(&self, span: &SpanStyle) -> Font {
        if span.is_reference {
            return Font {
                weight: FontWeight(self.tokens.reference_weight),
                ..font(self.tokens.reference_font.clone())
            };
        }
        let family = if span.is_code {
            &self.tokens.code_font
        } else {
            &self.family
        };
        let mut font = font(family.clone());
        font.features = LETTERS_APART.clone();
        font.weight = self.weight;
        if span.is_bold {
            font = font.bold();
        }
        if span.is_italic {
            font = font.italic();
        }
        font
    }

    /// The space in a row under the baseline.
    fn below_baseline(&self) -> Pixels {
        let text_system = self.window.text_system();
        let font = text_system.resolve_font(&self.font(&SpanStyle::default()));
        let ascent = text_system.ascent(font, self.size);
        let descent = text_system.descent(font, self.size).abs();
        (self.line_height - ascent - descent) / 2. + descent
    }

    fn span_size(&self, span: &SpanStyle) -> Pixels {
        let scaled = |size: Pixels| self.size * (size / self.tokens.text_size);
        if span.is_reference {
            scaled(self.tokens.reference_size)
        } else if span.is_code {
            scaled(self.tokens.code_size)
        } else {
            self.size
        }
    }

    fn shape(&self, leaf: &Leaf) -> Vec<Line> {
        let mut start = 0;
        let lines = leaf.text.split('\n').map(|text| {
            let line = Line::new(leaf, start, text, self);
            start += text.len() + 1;
            line
        });
        lines.collect()
    }

    fn shape_segment(&self, text: &str, size: Pixels, spans: &[Span]) -> Arc<LineLayout> {
        let runs: Vec<TextRun> = spans
            .iter()
            .map(|span| TextRun {
                len: span.range.len(),
                font: self.font(&span.style),
                // GPUI shapes runs of different colors apart, so the real color waits for
                // painting.
                color: self.tokens.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            })
            .collect();
        let text_system = self.window.text_system();
        text_system.layout_line(text, size, &runs, None)
    }
}

impl Line {
    fn new(leaf: &Leaf, start: usize, text: &str, shaper: &Shaper) -> Self {
        let end = start + text.len();
        let clip = |span: &Span| {
            let range = span.range.start.max(start)..span.range.end.min(end);
            (!range.is_empty()).then(|| Span {
                range,
                style: span.style.clone(),
            })
        };
        let mut spans = leaf.spans.iter().filter_map(clip).peekable();
        let mut line = Self {
            segments: Vec::new(),
            stops: vec![Stop {
                offset: start,
                x: px(0.),
                advance: px(0.),
            }],
            breaks: breaks(text, start),
            is_reordered: false,
        };
        let mut x = px(0.);
        while let Some(first) = spans.next() {
            let mut range = first.range.clone();
            let segment_width;
            let size = shaper.span_size(&first.style);
            let mut rise = px(0.);
            let content = if let Some(picture) = first.style.picture.clone() {
                let size = picture.size(shaper.width);
                segment_width = size.width;
                line.stops.push(Stop {
                    offset: range.end,
                    x: x + segment_width,
                    advance: x + segment_width,
                });
                SegmentContent::Picture(picture, size)
            } else {
                if first.style.is_reference {
                    rise = shaper.size * REFERENCE_RISE;
                }
                let is_reference = first.style.is_reference;
                let mut segment_spans = vec![first];
                let is_alike = |next: &Span| {
                    next.style.picture.is_none()
                        && next.style.is_reference == is_reference
                        && shaper.span_size(&next.style) == size
                };
                while let Some(next) = spans.next_if(is_alike) {
                    range.end = next.range.end;
                    segment_spans.push(next);
                }
                let text = leaf.text.get(range.clone()).unwrap_or_default();
                let layout = shaper.shape_segment(text, size, &segment_spans);
                segment_width = layout.width;
                line.add_stops(text, range.start, x, &layout);
                SegmentContent::Text(layout, segment_spans)
            };
            line.segments.push(Segment {
                range,
                x,
                size,
                rise,
                content,
            });
            x += segment_width;
        }
        line
    }

    fn add_stops(&mut self, text: &str, start: usize, x: Pixels, layout: &LineLayout) {
        let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
        let is_reordered = !glyphs.is_sorted_by_key(|glyph| glyph.index);
        self.is_reordered |= is_reordered;
        let mut widths = Vec::new();
        if is_reordered {
            let ends = glyphs.iter().skip(1).map(|next| next.position.x);
            let glyphs = glyphs.iter().zip(ends.chain([layout.width]));
            widths.extend(glyphs.map(|(glyph, end)| (glyph.index, end - glyph.position.x)));
            widths.sort_by_key(|(index, _)| *index);
        }
        let mut widths = widths.into_iter().peekable();
        let mut glyphs = glyphs.into_iter().peekable();
        let mut advance = x;
        for (offset, character) in text.grapheme_indices(true) {
            let end = offset + character.len();
            while glyphs.next_if(|glyph| glyph.index < end).is_some() {}
            let after = x + glyphs.peek().map_or(layout.width, |next| next.position.x);
            if is_reordered {
                while let Some((_, width)) = widths.next_if(|(index, _)| *index < end) {
                    advance += width;
                }
            } else {
                advance = after;
            }
            self.stops.push(Stop {
                offset: start + end,
                x: after,
                advance,
            });
        }
    }

    /// The line's rows, in order.
    fn wrap(&self, width: Pixels) -> Vec<Range<usize>> {
        let mut start = self.stops.first().map_or(0, |stop| stop.offset);
        let end = self.stops.last().map_or(0, |stop| stop.offset);
        let mut rows = Vec::new();
        let mut last_break = start;
        for next in &self.breaks {
            while self.advance_at(next.text_end) - self.advance_at(start) > width {
                let row_end = if last_break > start {
                    last_break
                } else {
                    self.last_stop_within(start, width)
                };
                if row_end >= next.text_end {
                    break;
                }
                rows.push(start..row_end);
                start = row_end;
            }
            last_break = next.offset;
        }
        rows.push(start..end);
        rows
    }

    /// Where to split a word that's wider than a row. It's always after `start`.
    fn last_stop_within(&self, start: usize, width: Pixels) -> usize {
        let limit = self.advance_at(start) + width;
        let after = self.stops.partition_point(|stop| stop.offset <= start);
        let stops = self.stops.get(after..).unwrap_or_default();
        let fitting = stops.iter().take_while(|stop| stop.advance <= limit).last();
        fitting
            .or(stops.first())
            .map_or(usize::MAX, |stop| stop.offset)
    }

    fn stop_at(&self, offset: usize) -> Option<&Stop> {
        let index = self.stops.partition_point(|stop| stop.offset < offset);
        self.stops.get(index).or(self.stops.last())
    }

    fn x_at(&self, offset: usize) -> Pixels {
        self.stop_at(offset).map_or(px(0.), |stop| stop.x)
    }

    fn advance_at(&self, offset: usize) -> Pixels {
        self.stop_at(offset).map_or(px(0.), |stop| stop.advance)
    }

    /// The height of the tallest picture in a row.
    fn picture_height(&self, row: &Range<usize>) -> Option<Pixels> {
        let in_row = |segment: &&Segment| row.contains(&segment.range.start);
        let heights = self.segments.iter().filter(in_row).filter_map(|segment| {
            if let SegmentContent::Picture(_, size) = &segment.content {
                Some(size.height)
            } else {
                None
            }
        });
        heights.reduce(Pixels::max)
    }

    /// Paints one row. `start` is on the baseline, where the whole line would start.
    fn paint(
        &self,
        row: &Range<usize>,
        start: Point<Pixels>,
        tokens: &Tokens,
        inverted: &[Range<usize>],
        window: &mut Window,
    ) -> gpui::Result<()> {
        let is_visible =
            |segment: &&Segment| segment.range.start < row.end && row.start < segment.range.end;
        for segment in self.segments.iter().filter(is_visible) {
            let origin = start + point(segment.x, -segment.rise);
            match &segment.content {
                SegmentContent::Picture(picture, size) => {
                    let bounds = Bounds::new(origin - point(px(0.), size.height), *size);
                    let image = picture.image.clone();
                    window.paint_image(bounds, bounds, Corners::default(), image, 0, false)?;
                }
                SegmentContent::Text(layout, spans) => {
                    let painting = Painting {
                        row,
                        origin,
                        tokens,
                        inverted,
                    };
                    segment.paint_glyphs(layout, spans, &painting, window)?;
                    self.paint_strikethrough(segment, spans, row, start, tokens, window);
                }
            }
        }
        Ok(())
    }

    fn paint_strikethrough(
        &self,
        segment: &Segment,
        spans: &[Span],
        row: &Range<usize>,
        start: Point<Pixels>,
        tokens: &Tokens,
        window: &mut Window,
    ) {
        for span in spans.iter().filter(|span| span.style.is_struck) {
            let left = self.x_at(span.range.start.max(row.start));
            let right = self.x_at(span.range.end.min(row.end));
            if left < right {
                let style = StrikethroughStyle {
                    thickness: tokens.line_width,
                    color: Some(span.style.color(tokens)),
                };
                let origin = start + point(left, -segment.size * STRIKETHROUGH_RISE);
                window.paint_strikethrough(origin, right - left, &style);
            }
        }
    }
}

/// Where and how to paint the glyphs of one row.
struct Painting<'a> {
    row: &'a Range<usize>,
    origin: Point<Pixels>,
    tokens: &'a Tokens,
    inverted: &'a [Range<usize>],
}

impl Segment {
    fn paint_glyphs(
        &self,
        layout: &LineLayout,
        spans: &[Span],
        painting: &Painting,
        window: &mut Window,
    ) -> gpui::Result<()> {
        let Painting {
            row,
            origin,
            tokens,
            inverted,
        } = *painting;
        for run in &layout.runs {
            for glyph in run.glyphs.iter() {
                let offset = self.range.start + glyph.index;
                if !row.contains(&offset) {
                    continue;
                }
                let place = origin + glyph.position;
                if glyph.is_emoji {
                    window.paint_emoji(place, run.font_id, glyph.id, self.size)?;
                    continue;
                }
                let index = spans.partition_point(|span| span.range.end <= offset);
                let style = spans.get(index).map(|span| &span.style);
                let is_inverted = inverted.iter().any(|range| range.contains(&offset));
                let color = if is_inverted {
                    tokens.inverted_text
                } else {
                    style.map_or(tokens.text, |style| style.color(tokens))
                };
                window.paint_glyph(place, run.font_id, glyph.id, self.size, color)?;
            }
        }
        Ok(())
    }
}

fn breaks(text: &str, start: usize) -> Vec<Break> {
    linebreaks(text)
        .map(|(offset, _)| Break {
            offset: start + offset,
            text_end: start
                + text
                    .get(..offset)
                    .map_or(offset, |text| text.trim_end().len()),
        })
        .collect()
}
