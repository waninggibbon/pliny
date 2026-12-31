use std::ops::Range;

use crate::{
    Container, ContainerKind, Format, ViewMode,
    blocks::{can_join, has_marker, is_cell, starts_in, table_in},
    formatting::{Edits, Section, Typed},
    inline::{Atom, AtomKind, Inline},
    markdown::{self, Block, BlockKind, Formats, Link, RunKind, Shown, Span},
    pasting::{LETTER, guard, is_only_symbols, without_columns},
};

const PARAGRAPH: &str = "\n\n";

/// A selection without the spaces and line breaks at its ends, and what those are.
struct Trimmed {
    range: Range<usize>,
    lead: String,
    trail: String,
}

/// The markdown of a selection, for the clipboard, from the part of it in each section.
pub(crate) fn copy_sections(parts: Vec<(Section, Range<usize>)>, mode: ViewMode) -> String {
    let last = parts.len().saturating_sub(1);
    let mut above: Option<Section> = None;
    let copied = parts.into_iter().enumerate().map(|(index, part)| {
        let (mut section, range) = part;
        section.is_selected_beyond = last > 0;
        let mut text = section.copy(range, mode);
        // Below other text a byte order mark is a letter, and hides the symbols after it.
        if index > 0
            && let Some(rest) = text.strip_prefix('\u{feff}')
        {
            text = rest.into();
        }
        if let Some(above) = &above {
            text = above.kept_apart(text);
        }
        if index < last && !markdown::is_blank(&text) {
            let own = Section::new(text.clone());
            text = own.with_closed_code().unwrap_or(text);
            above = Some(own);
        }
        text
    });
    let copied = copied.collect::<Vec<_>>().join(PARAGRAPH);
    // Nothing of an empty item or heading shows in hidden mode, and by itself it pastes as text.
    let symbols = copied.trim_matches('\n');
    if last > 0
        && mode == ViewMode::Hidden
        && !symbols.is_empty()
        && is_only_symbols(&Section::new(symbols.into()))
    {
        return PARAGRAPH.into();
    }
    copied
}

impl Section {
    /// The markdown of a range, for the clipboard. In one block it's only the text, and over more
    /// of them or more sections each has its symbols, the first only if the range has those too.
    ///
    /// Lines end in line feeds. Links that get their address from elsewhere get it here.
    pub fn copy(&self, range: Range<usize>, mode: ViewMode) -> String {
        let range = match mode {
            ViewMode::Hidden => {
                let shown = self.on_screen(range.start)..self.on_screen(range.end);
                self.with_whole_edges(range, shown)
            }
            ViewMode::Faded => range,
        };
        let (mut own, range) = self.with_addresses(range);
        own.is_selected_beyond = self.is_selected_beyond;
        let copied = own.copy_range(range, mode);
        let copied = if self.is_selected_beyond {
            markdown::with_line_feeds(&copied).into_owned()
        } else {
            copied
        };
        copied.replace("\r\n", "\n")
    }

    /// The formatting that all letters in a range have, or `None` if there are none.
    pub fn shared_formats(&self, range: &Range<usize>) -> Option<Formats> {
        let inlines = self
            .blocks_in(range)
            .filter_map(|index| self.inline(&(index..index + 1)).map(|inline| inline.atoms));
        let atoms = inlines.flatten();
        let atoms = atoms.filter(|atom| !atom.is_space() && is_in(atom, range));
        atoms.map(|atom| atom.formats).reduce(Formats::intersection)
    }

    fn copy_range(&self, range: Range<usize>, mode: ViewMode) -> String {
        let source = self.text.get(range.clone()).unwrap_or("");
        let trimmed = self.trimmed(&range);
        let trimmed = if self.is_selected_beyond {
            self.with_whole_blocks(&range, trimmed)
        } else {
            trimmed
        };
        let Some(trimmed) = trimmed else {
            let is_symbols = mode == ViewMode::Faded && !source.trim().is_empty();
            return if is_symbols {
                source.into()
            } else if self.blocks_in(&range).len() > 1 {
                PARAGRAPH.into()
            } else {
                self.shown_in(self.first_block(&range), &range)
            };
        };
        let is_one = self.first_block(&range) == self.block_at(range.end);
        if mode == ViewMode::Faded
            && [range.start, range.end]
                .iter()
                .any(|end| self.is_cut_at(*end))
        {
            return source.into();
        }
        let Trimmed { range, lead, trail } = trimmed;
        let first = self.first_block(&range);
        let copied =
            if is_one && !self.is_selected_beyond && !self.starts_in_symbols(first, &range, mode) {
                self.copy_text(first, &range)
            } else {
                self.copy_blocks(first..self.block_at(range.end) + 1, &range, mode)
            };
        [lead, copied, trail].concat()
    }

    /// Where two table cells meet, a selection starts in the second.
    fn first_block(&self, range: &Range<usize>) -> usize {
        let first = self.block_at(range.start);
        let next = self.blocks.get(first + 1);
        let is_next = next.is_some_and(|next| is_cell(next) && next.source.start == range.start);
        if is_next && !range.is_empty() {
            first + 1
        } else {
            first
        }
    }

    /// Whether a place is inside some symbols, or in markdown that shows as its source. A copy that
    /// starts or ends there in faded mode is what the writer sees selected.
    fn is_cut_at(&self, offset: usize) -> bool {
        let Some(block) = self.blocks.get(self.block_at(offset)) else {
            return false;
        };
        let is_edge = [block.source.start, block.source.end].contains(&offset);
        let is_inside = |span: &Span| {
            let is_text = span.shown == Shown::Text && span.kind != RunKind::Literal;
            !is_text && span.source.start < offset && offset < span.source.end
        };
        !is_edge && (!block.holds_formatting() || block.spans.iter().any(is_inside))
    }

    fn starts_in_symbols(&self, index: usize, range: &Range<usize>, mode: ViewMode) -> bool {
        let block = self.blocks.get(index);
        mode == ViewMode::Faded
            && block.is_some_and(|block| {
                let symbols = self.text.get(range.start..block.content.start);
                symbols.is_some_and(|symbols| !symbols.trim().is_empty())
            })
    }

    /// Returns `None` if there is nothing else in the range.
    fn trimmed(&self, range: &Range<usize>) -> Option<Trimmed> {
        let mut range = range.clone();
        let (mut lead, mut trail) = (String::new(), String::new());
        let atoms_in = |index: usize, range: &Range<usize>| -> Option<Vec<Atom>> {
            let atoms = self.inline(&(index..index + 1))?.atoms;
            Some(
                atoms
                    .into_iter()
                    .filter(|atom| is_in(atom, range))
                    .collect(),
            )
        };
        let holds_text = |block: &Block| block.kind != BlockKind::SceneBreak;
        let shown = |atoms: &[Atom]| atoms.iter().map(|atom| atom.shown.as_str()).collect();
        let (first, last) = (self.first_block(&range), self.block_at(range.end));
        let text = (first..=last).find_map(|index| {
            let block = self.blocks.get(index)?;
            if !holds_text(block) {
                return (range.start <= block.source.start).then_some((index, 0, Vec::new()));
            }
            let atoms = atoms_in(index, &range)?;
            let spaces = atoms.iter().take_while(|atom| atom.is_space()).count();
            (spaces < atoms.len()).then_some((index, spaces, atoms))
        });
        let (index, spaces, atoms) = text?;
        if index > first {
            range.start = self.blocks.get(index)?.source.start;
            lead = PARAGRAPH.into();
        } else if let Some(first) = atoms.get(spaces).filter(|_| spaces > 0) {
            range.start = first.screen_start;
            lead = shown(atoms.get(..spaces)?);
        }
        let text = (index..=last).rev().find_map(|index| {
            let block = self.blocks.get(index)?;
            if !holds_text(block) {
                return (block.source.end <= range.end).then_some((index, 0, Vec::new()));
            }
            let atoms = atoms_in(index, &range)?;
            let spaces = atoms.iter().rev().take_while(|atom| atom.is_space());
            let kept = atoms.len() - spaces.count();
            (kept > 0).then_some((index, kept, atoms))
        });
        let (index, kept, atoms) = text?;
        if index < last {
            range.end = self.blocks.get(index)?.source.end;
            trail = PARAGRAPH.into();
        } else if kept > 0 {
            range.end = atoms.get(kept.checked_sub(1)?)?.source.as_ref()?.end;
            trail = shown(atoms.get(kept..)?);
        }
        Some(Trimmed { range, lead, trail })
    }

    /// The same markdown with a closing fence, if it ends in code that has none.
    fn with_closed_code(&self) -> Option<String> {
        let last = self.last_shown()?;
        let block = self.blocks.get(last)?;
        let is_open = self.fence(block).is_some_and(|fence| fence.close.is_none());
        let (closed, _) = self.with_fences(last..last + 1, true).filter(|_| is_open)?;
        Some(closed.text.clone())
    }

    fn is_shown(&self, index: usize) -> bool {
        let block = self.blocks.get(index);
        block.is_some_and(|block| block.kind != BlockKind::Blank)
    }

    fn last_shown(&self) -> Option<usize> {
        (0..self.blocks.len()).rfind(|index| self.is_shown(*index))
    }

    /// Some markdown that goes below this without becoming part of it. Its indentation could put it
    /// in a list item or footnote above it, or make one piece of code of two.
    fn kept_apart(&self, below: String) -> String {
        let goes_on = || {
            let last = self.blocks.get(self.last_shown()?)?;
            let is_note = last.containers.first().is_some_and(has_marker);
            (is_note || self.is_indented_code(last)).then_some(())
        };
        if goes_on().is_none() {
            return below;
        }
        let own = Self::new(below);
        let first = own.next_shown(0);
        if let Some((fenced, _)) = own.with_fences(first..first + 1, false) {
            return fenced.text.clone();
        }
        // Each list or block keeps its lines as far apart as they are.
        let indentation = |block: &Block| {
            let start = block.containers.first().map(|outer| outer.source.start);
            let start = start.unwrap_or(block.source.start);
            markdown::column(&own.text, markdown::skip_spaces(&own.text, start))
        };
        let width = own.blocks.get(first).map_or(0, indentation);
        let mut place = 0;
        let lines = own.text.split_inclusive('\n').map(|line| {
            let block = own.blocks.get(own.block_at(place));
            let block = block.filter(|block| !own.is_indented_code(block));
            place += line.len();
            without_columns(line, block.map_or(0, indentation).min(width))
        });
        lines.collect()
    }

    /// A range on screen that keeps its place in the source at the edges of a block, if the selection
    /// goes on in another section. A block without text has nothing on screen to select.
    fn with_whole_edges(&self, range: Range<usize>, shown: Range<usize>) -> Range<usize> {
        if !self.is_selected_beyond {
            return shown;
        }
        let edge = |place: usize| self.blocks.get(self.block_at(place)).map(|own| &own.source);
        let is_start = edge(range.start).is_some_and(|source| source.start == range.start);
        let is_end = edge(range.end).is_some_and(|source| source.end <= range.end);
        let start = if is_start { range.start } else { shown.start };
        let end = if is_end { range.end } else { shown.end };
        start..end.max(start)
    }

    /// The same with all of the first and last block that the range has from its start or to its
    /// end, which can be without text.
    fn with_whole_blocks(&self, range: &Range<usize>, trimmed: Option<Trimmed>) -> Option<Trimmed> {
        let blocks = self.blocks_in(range);
        let edges = trimmed.as_ref().map(|trimmed| {
            let first = self.first_block(&trimmed.range);
            (first, self.block_at(trimmed.range.end))
        });
        let shown = |index: &usize| self.blocks.get(*index).filter(|_| self.is_shown(*index));
        let starts = |index: &usize| {
            shown(index).is_some_and(|block| {
                let is_first = edges.is_some_and(|(first, _)| first == *index);
                let ends = is_first || block.source.end <= range.end;
                let start = if can_join(block) {
                    block.source.start
                } else {
                    block.content.start
                };
                range.start <= start && range.start < block.source.end && ends
            })
        };
        let ends = |index: &usize| {
            shown(index).is_some_and(|block| {
                let is_last = edges.is_some_and(|(_, last)| last == *index);
                let is_from_start = range.start <= block.content.start;
                let starts = is_last || is_from_start && range.start < block.source.end;
                block.source.end <= range.end && starts
            })
        };
        let start = blocks.clone().find(starts);
        let start = start.filter(|index| edges.is_none_or(|(first, _)| *index <= first));
        let end = blocks.clone().rfind(ends);
        let end = end.filter(|index| edges.is_none_or(|(_, last)| last <= *index));
        let mut whole = trimmed.unwrap_or(Trimmed {
            range: range.clone(),
            lead: String::new(),
            trail: String::new(),
        });
        if edges.is_none() && (start.is_none() || end.is_none()) {
            return None;
        }
        // Code comes with its whole lines, and so with the spaces on them.
        let is_code = |index: Option<usize>| {
            let block = index.and_then(|index| self.blocks.get(index));
            block.is_some_and(|block| !can_join(block))
        };
        if !whole.lead.contains('\n') && is_code(edges.map(|(first, _)| first)) {
            whole.lead.clear();
        }
        if !whole.trail.contains('\n') && is_code(edges.map(|(_, last)| last)) {
            whole.trail.clear();
        }
        if markdown::column(&whole.lead, whole.lead.len()) > 3 {
            // Four spaces above other blocks would make code of the text.
            whole.lead = " ".into();
        }
        let gap = |is_apart: bool| String::from(if is_apart { PARAGRAPH } else { "" });
        if let Some(index) = start {
            whole.range.start = self.blocks.get(index)?.source.start;
            whole.lead = gap(blocks.start < index);
        }
        if let Some(index) = end {
            whole.range.end = self.blocks.get(index)?.source.end;
            whole.trail = gap(index + 1 < blocks.end);
        }
        Some(whole)
    }

    /// The text of one block in a range, as a paragraph.
    fn copy_text(&self, index: usize, range: &Range<usize>) -> String {
        let shown = self.shown_in(index, range);
        let Some(block) = self.blocks.get(index).filter(|own| own.holds_formatting()) else {
            return shown;
        };
        let start = range.start.max(block.content.start);
        let range = start..range.end.min(block.content.end).max(start);
        // Without the text before it, some raw HTML would start a block of its own.
        let ways = [Typed::Nothing, Typed::Text(LETTER)].into_iter();
        let mut ways = ways.filter_map(|before| self.cut_out(index, &range, before));
        let copied = ways.find(|text| self.reads_as(text, index, &range));
        copied.unwrap_or(shown)
    }

    /// The markdown of the text in one block in a range, after leaving out the rest of the block.
    /// `before` is in place of what's before the range meanwhile.
    fn cut_out(&self, index: usize, range: &Range<usize>, before: Typed<'_>) -> Option<String> {
        let block = self.blocks.get(index)?;
        let below = self.text.len() - block.source.end;
        let cut = |own: Self, range: Range<usize>, typed: Typed<'_>| {
            if range.is_empty() {
                return own;
            }
            let formats = Some(Formats::default());
            let deletion = own.replace(range, typed, ViewMode::Hidden, formats);
            own.with_edits(&deletion.edits)
        };
        let atoms_before = self.inline(&(index..index + 1))?.index_at(range.start);
        let own = Self::new(self.text.clone());
        let own = cut(own, range.end..block.content.end, Typed::Nothing);
        let block = own.blocks.get(index)?;
        let first = own.inline(&(index..index + 1))?;
        let first = first.atoms.get(atoms_before);
        let start = first.map_or(block.content.end, |atom| atom.screen_start);
        let has_text_before = block.content.start < start;
        let place = block.content.start..start;
        let own = cut(own, place, before);
        let block = own.block_at(own.text.len().checked_sub(below)?);
        let block = own.blocks.get(block)?;
        let text = as_text(own.text_alone(block)?);
        match before {
            Typed::Text(letter) if has_text_before => text.strip_prefix(letter).map(String::from),
            _ => Some(text),
        }
    }

    /// The text of a block without the symbols of what it's in.
    fn text_alone(&self, block: &Block) -> Option<String> {
        if is_cell(block) {
            let is_in = |span: &&Span| {
                block.content.start <= span.source.start && span.source.end <= block.content.end
            };
            // Outside a cell, the backslash before a pipe in code would show.
            let is_text =
                |span: &&Span| span.shown != Shown::Symbol || !span.formats.contains(Format::Code);
            let spans = block.spans.iter().filter(is_in).filter(is_text);
            return spans
                .map(|span| self.text.get(span.source.clone()))
                .collect();
        }
        let mut place = block.content.start;
        let mut lines = Vec::new();
        for line in self.text.get(block.content.clone())?.split_inclusive('\n') {
            let start = if lines.is_empty() {
                place
            } else {
                markdown::skip_line_prefix(&self.text, place, &block.containers)
            };
            place += line.len();
            lines.push(self.text.get(start..place)?);
        }
        Some(lines.concat())
    }

    /// Whether some markdown is a paragraph with the text, formatting, links and footnotes that one
    /// block has in a range.
    fn reads_as(&self, text: &str, index: usize, range: &Range<usize>) -> bool {
        let Some(own) = self.inline(&(index..index + 1)) else {
            return false;
        };
        let is_wanted = |atom: &&Atom| !atom.is_hidden && is_in(atom, range);
        let wanted: Vec<&Atom> = own.atoms.iter().filter(is_wanted).collect();
        let shown: String = wanted.iter().map(|atom| atom.shown.as_str()).collect();
        if shown == text && is_only_symbols(&Self::new(text.into())) {
            return true;
        }
        let guard = guard(text);
        // It has the same definitions as the draft.
        let alone = Self::new([guard, text, PARAGRAPH, &self.text].concat());
        let is_one = alone.blocks.first().is_some_and(|block| {
            block.kind == BlockKind::Paragraph
                && block.containers.is_empty()
                && block.source.end == guard.len() + text.len()
        });
        let Some(alone) = alone.inline(&(0..1)).filter(|_| is_one) else {
            return false;
        };
        let copied = alone.atoms.iter().skip(guard.len());
        let mut copied = copied.filter(|atom| !atom.is_hidden);
        let link = |inline: &Inline, atom: &Atom| {
            let link = atom.link.and_then(|link| inline.links.get(link));
            link.map(|link| link.link.clone())
        };
        // Half an address or HTML tag is text.
        let is_cut = |atom: &Atom| {
            let is_same = |other: &Atom| (other.literal, other.link) == (atom.literal, atom.link);
            let mut others = own.atoms.iter().filter(|other| !is_in(other, range));
            atom.literal.is_some() && others.any(is_same)
        };
        let is_same = |wanted: &&Atom| {
            let Some(copied) = copied.next() else {
                return false;
            };
            let has_look = || {
                copied.formats == wanted.formats
                    && (is_cut(wanted)
                        || copied.literal.is_some() == wanted.literal.is_some()
                            && link(&alone, copied) == link(&own, wanted))
            };
            copied.shown == wanted.shown
                && (copied.kind == AtomKind::Object) == (wanted.kind == AtomKind::Object)
                && (wanted.is_space() || has_look())
        };
        wanted.iter().all(is_same) && copied.next().is_none()
    }

    fn shown_in(&self, index: usize, range: &Range<usize>) -> String {
        let inline = self.inline(&(index..index + 1));
        let atoms = inline.map_or(Vec::new(), |inline| inline.atoms);
        let atoms = atoms
            .iter()
            .filter(|atom| !atom.is_hidden && is_in(atom, range));
        atoms.map(|atom| atom.shown.as_str()).collect()
    }

    fn copy_blocks(&self, blocks: Range<usize>, range: &Range<usize>, mode: ViewMode) -> String {
        let last = blocks.end.saturating_sub(1);
        let (Some(first), Some(end)) = (self.blocks.get(blocks.start), self.blocks.get(last))
        else {
            return String::new();
        };
        let tables = [first, end].map(|block| table_in(&block.containers));
        if let [Some(table), Some(other)] = tables
            && table.source == other.source
            && !self.is_whole(blocks.start, range)
        {
            return self.copy_cells(blocks, range);
        }
        let below = self.text.len() - end.source.end;
        let cut_end = can_join(end) && range.end < end.content.end;
        let own = if cut_end {
            let rest = range.end.max(end.content.start)..end.content.end;
            let deletion = self.replace(rest, Typed::Nothing, ViewMode::Hidden, None);
            self.with_edits(&deletion.edits)
        } else {
            Self::new(self.text.clone())
        };
        let Some(first) = own.blocks.get(blocks.start) else {
            return String::new();
        };
        let mut start = markdown::line_start(&own.text, first.source.start);
        let mut end = own.text.len().saturating_sub(below);
        if let Some(table) = tables.last().copied().flatten() {
            let last = self.text.get(table.source.clone()).unwrap_or("").trim_end();
            end = end.max(table.source.start + last.len());
        }
        let mut text = String::new();
        if can_join(first) && !own.has_symbols_after(blocks.start, range.start, mode) {
            text = own.copy_text(blocks.start, &(range.start..first.content.end));
            if blocks.len() == 1 {
                return text;
            }
            text.push_str(PARAGRAPH);
            let mut below = own.blocks.iter().skip(blocks.start + 1);
            let below = below.find(|block| block.kind != BlockKind::Blank);
            start = below.map_or(end, |below| below.source.start);
        }
        let mut copied = [text, own.lines_from(start..end)].concat();
        let is_break = Self::new(copied.clone());
        let is_break = is_break.blocks.first();
        if first.kind == BlockKind::SceneBreak
            && is_break.is_some_and(|first| first.kind == BlockKind::Properties)
        {
            let rest = copied.get(markdown::line_end(&copied, 0)..).unwrap_or("");
            copied = ["***", rest].concat();
        }
        copied
    }

    /// Whether all the symbols that start a block are after a place.
    fn has_symbols_after(&self, index: usize, place: usize, mode: ViewMode) -> bool {
        let Some(block) = self.blocks.get(index) else {
            return false;
        };
        if mode == ViewMode::Hidden {
            return self
                .shown_in(index, &(block.source.start..place))
                .is_empty();
        }
        let mut containers = block.containers.iter();
        let marker = containers.find(|own| starts_in(own, block));
        let start = marker.map_or_else(
            || markdown::skip_line_prefix(&self.text, block.source.start, &block.containers),
            |marker| marker.source.start,
        );
        place <= start
    }

    /// Whole lines, without the indentation of the list items that start above them.
    fn lines_from(&self, range: Range<usize>) -> String {
        let mut lines = String::new();
        let mut place = range.start;
        let text = self.text.get(range.clone()).unwrap_or("");
        for line in text.split_inclusive('\n') {
            let block = self.blocks.get(self.block_at(place));
            let containers = block.map_or(&[][..], |block| &block.containers);
            let is_above = |own: &Container| has_marker(own) && own.source.start < range.start;
            let depth = containers
                .iter()
                .rposition(is_above)
                .map_or(0, |own| own + 1);
            let outer = containers.get(..depth).unwrap_or(&[]);
            place += line.len();
            let Some(item) = outer.last() else {
                lines.push_str(line);
                continue;
            };
            let quotes = outer.iter().filter(|own| !has_marker(own)).count();
            let marks = markdown::after_quotes(line, quotes);
            let width = markdown::column(&self.text, item.source.start)
                + markdown::item_marker_width(&self.text, item.source.start);
            let indented = [&" ".repeat(marks), line.get(marks..).unwrap_or("")].concat();
            let own = without_columns(&indented, width);
            let own = ["> ".repeat(quotes), own].concat();
            lines.push_str(if markdown::is_blank(own.trim_start_matches(['>', ' '])) {
                own.trim_end_matches([' ', '\t'])
            } else {
                &own
            });
        }
        lines
    }

    /// Part of a table, as other apps want cells: a tab between two of them, and a line for each
    /// row.
    fn copy_cells(&self, blocks: Range<usize>, range: &Range<usize>) -> String {
        let mut copied = String::new();
        let mut above = None;
        for index in blocks {
            let kind = self.blocks.get(index).map(|block| &block.kind);
            let Some(BlockKind::TableCell { row, .. }) = kind else {
                continue;
            };
            if let Some(above) = above {
                copied.push(if above == row { '\t' } else { '\n' });
            }
            above = Some(row);
            copied.push_str(self.copy_text(index, range).trim());
        }
        copied
    }

    /// The same markdown with the address in each link that gets it from outside the range.
    fn with_addresses(&self, range: Range<usize>) -> (Self, Range<usize>) {
        let mut edits = Edits::new();
        for block in self
            .blocks
            .range(self.blocks_in(&range))
            .into_iter()
            .flatten()
        {
            for span in &block.spans {
                let Shown::Close(node) = span.shown else {
                    continue;
                };
                let link = block.nodes.get(node).and_then(|node| node.link);
                let link = link.and_then(|link| {
                    let reference = block.references.get(link)?.as_ref()?;
                    let definition = self.definition(reference.definition)?;
                    let is_inside = range.start <= definition.start && definition.end <= range.end;
                    block.links.get(link).filter(|_| !is_inside)
                });
                if let Some(link) = link {
                    edits.push((span.source.clone(), ["](", &address(link), ")"].concat()));
                }
            }
        }
        let place = |offset: usize| {
            let before = edits.iter().filter(|(range, _)| range.start < offset);
            before.fold(offset, |place, (range, text)| {
                if range.end <= offset {
                    place + text.len() - range.len()
                } else {
                    place - (offset - range.start)
                }
            })
        };
        let range = place(range.start)..place(range.end);
        (self.with_edits(&edits), range)
    }
}

/// Whether a selection has a character. The place after a line break can be anywhere in the symbols
/// that the next line starts with.
fn is_in(atom: &Atom, range: &Range<usize>) -> bool {
    atom.source.is_some() && range.start <= atom.screen_start && atom.screen_start < range.end
}

fn address(link: &Link) -> String {
    let is_plain = |character: char| {
        !matches!(character, '(' | ')' | '<' | '>' | '\\')
            && !character.is_whitespace()
            && !character.is_control()
    };
    let is_plain = !link.address.is_empty() && link.address.chars().all(is_plain);
    let mut address = if is_plain {
        link.address.clone()
    } else {
        let escaped = link.address.replace('\\', "\\\\");
        let escaped = escaped.replace('<', "\\<").replace('>', "\\>");
        ["<", &escaped, ">"].concat()
    };
    if !link.title.is_empty() {
        let title = link.title.replace('\\', "\\\\").replace('"', "\\\"");
        address.push_str(&[" \"", &title, "\""].concat());
    }
    address
}

/// Some text with a backslash wherever a line would otherwise start a block, as the text of a
/// heading or a list item can. Raw HTML stays as it is.
fn as_text(text: String) -> String {
    let guard = guard(&text);
    let mut text = [guard, &text].concat();
    for _ in 0..text.len() {
        let section = Section::new(text.clone());
        let is_text =
            |block: &Block| block.kind == BlockKind::Paragraph && block.containers.is_empty();
        let Some(block) = section.blocks.iter().find(|block| !is_text(block)) else {
            break;
        };
        if is_only_symbols(&section) {
            break;
        }
        let is_underlined = matches!(block.kind, BlockKind::Heading(_))
            && !text
                .get(block.source.clone())
                .unwrap_or("")
                .starts_with('#');
        let line = markdown::line_start(
            &text,
            if is_underlined {
                block.source.end
            } else {
                block.source.start
            },
        );
        let rest = text.get(line..).unwrap_or("");
        let is_note =
            |container: &Container| matches!(container.kind, ContainerKind::Footnote { .. });
        let symbol = if block.containers.iter().any(is_note) {
            rest.find("]:").map(|label_end| label_end + 1)
        } else {
            rest.find(|character: char| character.is_ascii_punctuation())
        };
        let Some(symbol) = symbol else {
            break;
        };
        let (Some(above), Some(below)) = (text.get(..line + symbol), rest.get(symbol..)) else {
            break;
        };
        if below.starts_with('\\') {
            break;
        }
        text = [above, "\\", below].concat();
    }
    let own = text.strip_prefix(guard).map(String::from);
    own.unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use crate::{
        BlockKind, Command, ContainerKind, Document, Outcome, Position, ScreenPosition, Selection,
        View, ViewMode, Viewpoint,
    };

    const POST: &str = "# Slow bread

It takes **two days** and a [warm kitchen](https://example.com/warm).

Bread is *patient*.

## What you need

- Flour
- Water, **warm**
  - Not hot
- Salt

1. Mix
2. Wait

> Bread waits.
>
> So do bakers.

The end.
";

    /// The start, the end and two places inside each block, and every place in a formatted one.
    fn places(view: &View) -> Vec<ScreenPosition> {
        let blocks = view.blocks().iter().enumerate();
        let places = blocks.flat_map(|(block, own)| {
            let length = own.text.len();
            let some = [0, 3.min(length), length.saturating_sub(2), length];
            let is_formatted = own.runs.len() > 3;
            let offsets = (0..=length).filter(move |offset| is_formatted || some.contains(offset));
            offsets.map(move |offset| ScreenPosition { block, offset })
        });
        places.collect()
    }

    /// The blocks that have text, with the formatting and the link of each letter.
    fn looks(document: &Document) -> Vec<impl PartialEq + use<>> {
        let view = View::new(document, 0, ViewMode::Hidden).unwrap();
        let blocks = view.blocks().iter();
        let blocks = blocks.filter(|block| block.kind != BlockKind::Blank);
        let looks = blocks.map(|block| {
            let kinds = block.containers.iter().map(|own| own.kind.clone());
            let letters = block.runs.iter().flat_map(|run| {
                let link = run.link.map(|link| block.links[link].address.clone());
                let letters = block.text[run.screen.clone()].chars();
                letters.map(move |letter| {
                    let look = (run.formats, link.clone());
                    (letter, (letter != ' ').then_some(look))
                })
            });
            let letters: Vec<_> = letters.collect();
            (block.kind.clone(), kinds.collect::<Vec<_>>(), letters)
        });
        looks.collect()
    }

    /// The text comes back from any two places. The look does too, unless the cut left a part of one
    /// kind of block in another.
    #[test]
    fn pasting_after_a_cut_leaves_the_draft_as_it_was() {
        let document = Document::new([POST]);
        let view = View::new(&document, 0, ViewMode::Hidden).unwrap();
        let letters = |document: &Document| -> String {
            let view = View::new(document, 0, ViewMode::Hidden).unwrap();
            let characters = view.blocks().iter().flat_map(|block| block.text.chars());
            characters.filter(|letter| letter.is_alphabetic()).collect()
        };
        let kind = |place: ScreenPosition| {
            let block = view.blocks().get(place.block).unwrap();
            let is_text = matches!(block.kind, BlockKind::Paragraph | BlockKind::Heading(_));
            let is_heading = matches!(block.kind, BlockKind::Heading(_));
            let depth = block.containers.len();
            (is_text && depth == 0, is_heading, depth)
        };
        let is_quote = |place: ScreenPosition| {
            let mut containers = view.blocks().get(place.block).unwrap().containers.iter();
            containers.any(|own| own.kind == ContainerKind::Quote)
        };
        let places = places(&view);
        let (looks_before, letters_before) = (looks(&document), letters(&document));
        for (index, first) in places.iter().enumerate() {
            for last in places.iter().skip(index + 1) {
                let [start, end] = [*first, *last].map(|place| Position {
                    section: 0,
                    offset: view.source_offset(place).unwrap(),
                });
                let selection = Selection {
                    anchor: start,
                    head: end,
                };
                let mut document = document.clone();
                let mut viewpoint = Viewpoint::new(&document, selection, ViewMode::Hidden);
                let copied = viewpoint.copy(&document).unwrap().unwrap();
                let cut = Command::Cut.run(&mut document, &mut viewpoint).unwrap();
                let paste = Command::Paste(copied.clone());
                let pasted = paste.run(&mut document, &mut viewpoint).unwrap();
                assert_eq!((cut, pasted), (Outcome::Done, Outcome::Done), "{copied:?}");
                let after = document.section_text(0).unwrap();
                let context = format!("{copied:?} gave\n{after}");
                assert_eq!(letters(&document), letters_before, "{context}");
                let (is_plain, is_heading, depth) = kind(*first);
                let (ends_plain, ends_in_heading, end_depth) = kind(*last);
                let is_same_kind = is_plain && ends_plain && !is_heading && !ends_in_heading;
                let own = view.blocks().get(last.block).unwrap();
                let below = view.blocks().get(last.block + 1);
                let goes_on = end_depth > 0
                    && below.is_some_and(|below| below.containers.starts_with(&own.containers));
                let is_whole = (is_plain
                    || first.offset == 0
                        && (depth <= end_depth || depth == 1 && !is_quote(*first)))
                    && last.offset == own.text.len()
                    && own.kind != BlockKind::Blank
                    && !goes_on;
                if first.block == last.block || is_same_kind || is_whole {
                    assert!(looks(&document) == looks_before, "{context}");
                }
            }
        }
    }
}
