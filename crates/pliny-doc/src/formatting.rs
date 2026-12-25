use std::{collections::BTreeSet, ops::Range};

use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    Container, ContainerKind, ViewMode,
    inline::{self, Atom, AtomKind, Inline, Stop},
    markdown::{self, Block, BlockKind, Format, Formats, RunKind, Shown, Span},
    symbols::{self, Loss},
};

/// Edits to one section. The ranges refer to the text before all of them.
pub(crate) type Edits = Vec<(Range<usize>, String)>;

/// What a key press puts in place of the selection.
#[derive(Clone, Copy)]
pub(crate) enum Typed<'a> {
    Nothing,
    Text(&'a str),
    LineBreak(&'a str),
}

impl<'a> Typed<'a> {
    fn text(self) -> &'a str {
        match self {
            Self::Nothing => "",
            Self::Text(text) | Self::LineBreak(text) => text,
        }
    }

    fn is_blank(self) -> bool {
        self.text().chars().all(char::is_whitespace)
    }
}

/// What a key press does to one section.
pub(crate) struct Replacement {
    pub edits: Edits,
    pub cursor: usize,
    /// Set if what was typed finishes some formatting. The edits above keep the symbols as text,
    /// and these turn them into formatting.
    pub substitution: Option<(Edits, usize)>,
    /// What to type next with, unless the text around the cursor decides.
    pub formats: Option<Formats>,
}

/// One section's text, parsed.
pub(crate) struct Section {
    text: String,
    blocks: Vec<Block>,
}

/// What some blocks should show.
#[derive(Clone)]
struct Rewrite {
    region: Range<usize>,
    draft: Inline,
    wanted: Inline,
    /// The atoms that changed.
    near: Range<usize>,
    /// Spaces before them that continue some formatting.
    spaces: Range<usize>,
    /// How many of them should be code but aren't.
    code_lost: u32,
    /// Whether code has to end and start again on either side of them.
    splits_code: bool,
    /// Whether the blocks have to stay as many and of the same kind.
    keeps_blocks: bool,
}

/// Markdown for some blocks. Ranges count from its start.
struct Written {
    text: String,
    /// Where each atom is, or `None` if this doesn't have it.
    atoms: Vec<Option<Range<usize>>>,
}

/// Markdown that shows what it should.
struct Attempt {
    written: Written,
    /// Where the parser finds each atom in the section. Of two equal characters side by side, it
    /// can take the other one as the symbol.
    atoms: Vec<Range<usize>>,
}

impl Section {
    pub fn new(text: String) -> Self {
        let blocks = markdown::parse(&text);
        Self { text, blocks }
    }

    fn inline(&self, blocks: &Range<usize>) -> Option<Inline> {
        Inline::new(&self.text, self.blocks.get(blocks.clone())?)
    }

    /// Whether a line break ends a block, as it does a table cell and a heading that starts with
    /// `#`.
    fn is_one_line(&self, block: usize) -> bool {
        self.blocks.get(block).is_some_and(|block| {
            let symbols = self.text.get(block.source.start..block.content.start);
            is_cell(block)
                || matches!(block.kind, BlockKind::Heading(_))
                    && symbols.is_some_and(|symbols| symbols.contains('#'))
        })
    }

    fn block_at(&self, offset: usize) -> usize {
        markdown::block_at(&self.blocks, offset)
    }

    /// Where two table cells meet, a cursor is in the first, but a selection starts in the second.
    fn blocks_in(&self, range: &Range<usize>) -> Range<usize> {
        let first = self.block_at(range.start);
        let next = self.blocks.get(first + 1);
        let is_next =
            !range.is_empty() && next.is_some_and(|next| next.source.start == range.start);
        first + usize::from(is_next)..self.block_at(range.end) + 1
    }

    /// What to type with at a place, going by the text around it.
    pub fn formats_at(&self, offset: usize, mode: ViewMode) -> Formats {
        let index = self.block_at(offset);
        let stop = self
            .inline(&(index..index + 1))
            .and_then(|inline| stop_at(&inline, offset, mode));
        stop.map_or(Formats::default(), |stop| stop.formats)
    }

    pub fn can_format_at(&self, offset: usize) -> bool {
        self.blocks
            .get(self.block_at(offset))
            .is_some_and(Block::holds_formatting)
    }

    /// Deletes the character before or after a place, as the writer sees it in hidden mode.
    ///
    /// Text joins only other text. Next to a table, a scene break, code and so on, this deletes
    /// blank lines for as long as the blocks beside them don't need one, and then nothing.
    ///
    /// Returns `None` at the start of a block that has symbols there, such as a list item.
    pub fn delete_beside(
        &self,
        offset: usize,
        is_before: bool,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let offset = self.on_screen(offset);
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let inline = self.inline(&(index..index + 1))?;
        let place = inline.index_at(offset);
        if let Some(range) = character_beside(&inline, place, is_before) {
            return Some(self.replace(range, Typed::Nothing, ViewMode::Hidden, formats));
        }
        let nothing = Replacement {
            formats,
            ..plain(offset..offset, Typed::Nothing)
        };
        if is_before && can_join(block) && inline.source.start > block.source.start {
            return None;
        }
        let first = if is_before {
            index.checked_sub(1)
        } else {
            Some(index)
        };
        let pair = first.and_then(|first| {
            let below = self.blocks.get(first + 1)?;
            Some((first, self.blocks.get(first)?, below))
        });
        let Some((first, above, below)) = pair else {
            return Some(nothing);
        };
        if can_join(above) && can_join(below) {
            let range = above.source.end..below.source.start;
            let (nothing_typed, mode) = (Typed::Nothing, ViewMode::Hidden);
            let joined = self.replace_formatted(&range, nothing_typed, mode, formats);
            let Some(joined) = joined else {
                return Some(nothing);
            };
            let formats = self.formats_after_deleting(&range, mode, formats, &joined);
            return Some(Replacement { formats, ..joined });
        }
        let is_blank = |block: &Block| block.kind == BlockKind::Blank;
        let blank = if is_cell(above) || is_cell(below) {
            None
        } else if is_blank(above) {
            Some(first)
        } else {
            is_blank(below).then_some(first + 1)
        };
        let removed = blank.and_then(|blank| Some((blank, self.without_line(blank)?)));
        let Some((blank, range)) = removed else {
            return Some(nothing);
        };
        let cursor = if blank != index {
            offset - if blank < index { range.len() } else { 0 }
        } else if is_before {
            above.content.end
        } else {
            range.start + (below.content.start - below.source.start)
        };
        Some(Replacement {
            cursor,
            ..plain(range, Typed::Nothing)
        })
    }

    /// The source of a block with one of the line breaks beside it, if every other block stays
    /// what it is without them.
    fn without_line(&self, index: usize) -> Option<Range<usize>> {
        let source = &self.blocks.get(index)?.source;
        let range = match self.blocks.get(index + 1) {
            Some(next) => source.start..next.source.start,
            None => self.blocks.get(index.checked_sub(1)?)?.source.end..source.end,
        };
        let after = Self::new(replaced(&self.text, &range, ""));
        let before = self.blocks.get(..index)?.iter();
        let rest = self.blocks.get(index + 1..)?.iter();
        let is_same = after.blocks.len() + 1 == self.blocks.len()
            && before.chain(rest).zip(&after.blocks).all(is_same_block);
        is_same.then_some(range)
    }

    /// Puts what was typed in place of a range, and keeps the formatting of everything else.
    ///
    /// There are no edits if the same text is already there.
    pub fn replace(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Replacement {
        let mut replacement = self.find_replacement(range.clone(), typed, mode, formats);
        if matches!(typed, Typed::Nothing) {
            replacement.formats = self.formats_after_deleting(&range, mode, formats, &replacement);
        }
        let is_change =
            |(range, text): &(Range<usize>, String)| self.text.get(range.clone()) != Some(text);
        replacement.edits.retain(is_change);
        replacement
    }

    fn find_replacement(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Replacement {
        // The symbols are on screen in faded mode, so the writer edits them like other text.
        let is_literal = mode == ViewMode::Faded
            && (!range.is_empty()
                || !matches!(typed, Typed::Text(_))
                || self.is_inside_symbol(range.start)
                || formats.is_none() && !typed.is_blank());
        if is_literal {
            return Replacement {
                formats: formats.filter(|_| range.is_empty()),
                ..plain(range, typed)
            };
        }
        if mode == ViewMode::Hidden {
            let range = self.on_screen(range.start)..self.on_screen(range.end);
            return self.replace_on_screen(range, typed, formats);
        }
        self.replace_formatted(&range, typed, mode, formats)
            .unwrap_or_else(|| self.replace_plainly(range, typed, mode, formats))
    }

    fn replace_on_screen(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Replacement {
        let blocks = self.blocks_in(&range);
        let touched = self.blocks.get(blocks).unwrap_or(&[]);
        let everything = self.on_screen(0)..self.on_screen(self.text.len());
        let is_everything = range == everything && self.blocks.len() > 1;
        let replacement = match touched {
            _ if is_everything => self.replace_everything(typed, formats),
            [block] if block.kind == BlockKind::SceneBreak && range.is_empty() => {
                self.replace_after_line(range.start, typed, formats)
            }
            [block] if !block.holds_formatting() && block.kind != BlockKind::SceneBreak => {
                return self.replace_source(range, typed);
            }
            blocks if blocks.iter().all(can_join) => self.replace_text(&range, typed, formats),
            [block] if is_cell(block) => self.replace_text(&range, typed, formats),
            _ => self.replace_blocks(&range, typed, formats),
        };
        replacement.unwrap_or_else(|| {
            let place = self.before_symbols(&range).map(|start| start..start);
            let range = place.unwrap_or(range);
            self.replace_plainly(range, typed, ViewMode::Hidden, formats)
        })
    }

    /// Where the text of a block starts, if a place looks like it's there.
    fn before_symbols(&self, range: &Range<usize>) -> Option<usize> {
        let index = self.blocks_in(range).start;
        let inline = self.inline(&(index..index + 1))?;
        let is_start = range.is_empty() && inline.index_at(range.start) == 0;
        is_start.then_some(inline.source.start)
    }

    fn replace_text(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let mode = ViewMode::Hidden;
        self.break_outside(range, typed, formats)
            .or_else(|| self.replace_in_cell(range, typed, formats))
            .or_else(|| self.replace_formatted(range, typed, mode, formats))
            .or_else(|| self.replace_with_space(range, typed, formats))
            .or_else(|| self.replace_apart(range, typed, formats))
            .or_else(|| self.replace_heading_text(range, typed, formats))
    }

    /// A table cell can't have a line break, so Enter there only deletes what's selected.
    fn replace_in_cell(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let block = self.blocks.get(self.blocks_in(range).start)?;
        if !is_cell(block) || !matches!(typed, Typed::LineBreak(_)) {
            return None;
        }
        Some(self.replace(range.clone(), Typed::Nothing, ViewMode::Hidden, formats))
    }

    /// The symbols of a table cell, a quote or an empty heading can lack the space that text needs.
    fn replace_with_space(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let index = self.blocks_in(range).start;
        let block = self.blocks.get(index)?;
        if !block.holds_formatting() || self.block_at(range.end) != index {
            return None;
        }
        let room = inline::room(&self.text, block);
        let is_space = |character: char| character.is_whitespace();
        let symbols = self.text.get(block.source.start..room.start)?;
        let lacks_before = !symbols.is_empty() && !symbols.ends_with(is_space);
        let after = self.text.get(room.end..)?;
        let lacks_after = is_cell(block) && !after.starts_with(is_space);
        [(true, false), (false, true), (true, true)]
            .into_iter()
            .filter(|(before, after)| (!before || lacks_before) && (!after || lacks_after))
            .find_map(|(before, after)| {
                let mut steps = Steps::new(self);
                if after {
                    steps.edit(room.end..room.end, " ");
                }
                if before {
                    steps.edit(room.start..room.start, " ");
                }
                let moved =
                    |offset: usize| offset.clamp(room.start, room.end) + usize::from(before);
                let moved = moved(range.start)..moved(range.end);
                let section = &steps.section;
                let replacement =
                    section.replace_formatted(&moved, typed, ViewMode::Hidden, formats)?;
                Some(steps.finish(replacement))
            })
    }

    /// Adds as few blank lines around the text as keep it from joining or changing what's beside
    /// it, such as a scene break.
    fn replace_apart(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let (first, last) = (self.blocks_in(range).start, self.block_at(range.end));
        if self.blocks.get(first).is_some_and(is_cell) {
            return None;
        }
        let start = self.blocks.get(first)?.source.start;
        let end = self.blocks.get(last)?.source.end;
        let line = |block: usize| {
            let block_start = self.blocks.get(block).map(|block| block.content.start);
            let prefix = self.line_prefix(block_start.unwrap_or(0));
            (self.line_ending_beside(block), prefix)
        };
        [(false, true), (true, false), (true, true)]
            .into_iter()
            .find_map(|(has_before, has_after)| {
                let mut steps = Steps::new(self);
                if has_after {
                    let (line_break, prefix) = line(last);
                    steps.edit(end..end, &[line_break, &prefix].concat());
                }
                let mut moved = range.clone();
                if has_before {
                    let (line_break, prefix) = line(first);
                    let added = [&prefix, line_break].concat();
                    steps.edit(start..start, &added);
                    moved = range.start + added.len()..range.end + added.len();
                }
                let section = &steps.section;
                let replacement =
                    section.replace_formatted(&moved, typed, ViewMode::Hidden, formats)?;
                Some(steps.finish(replacement))
            })
    }

    /// A line under a heading marks the text above it, and turns into something else if that ends in
    /// a blank line or joins another block. This puts `#` in front of the text instead.
    fn replace_heading_text(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let index = self.block_at(range.end);
        let block = self.blocks.get(index)?;
        let BlockKind::Heading(level) = block.kind else {
            return None;
        };
        if self.is_one_line(index) {
            return None;
        }
        let formats = self.formats_replaced(range).or(formats);
        let room = inline::room(&self.text, block);
        let mut steps = Steps::new(self);
        steps.edit(room.end..block.source.end, "");
        let mut selected = range.start.max(room.start)..range.end.min(room.end);
        if selected == room {
            // With `#`, the text can't have several lines.
            steps.edit(room.clone(), "");
            selected.end = selected.start;
        }
        let symbols = format!("{} ", "#".repeat(level.into()));
        steps.edit(room.start..room.start, &symbols);
        let is_kept = steps.section.blocks.len() == self.blocks.len()
            && steps.section.blocks.get(index)?.kind == block.kind;
        let is_only = self.blocks_in(range).start == index;
        let start = range.start + if is_only { symbols.len() } else { 0 };
        let moved = start..selected.end + symbols.len();
        let mode = ViewMode::Hidden;
        let section = &steps.section;
        let replacement = section
            .replace_formatted(&moved, typed, mode, formats)
            .filter(|_| is_kept)?;
        Some(steps.finish(replacement))
    }

    /// A selection of the whole section takes every symbol with it.
    fn replace_everything(
        &self,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let everything = 0..self.text.len();
        let formats = self.formats_replaced(&everything).or(formats);
        let mut replacement =
            Self::new(String::new()).replace(0..0, typed, ViewMode::Hidden, formats);
        let text: String = replacement.edits.drain(..).map(|(_, text)| text).collect();
        replacement.edits = vec![(everything, text)];
        Some(replacement)
    }

    /// Code, frontmatter and raw source change as they are.
    fn replace_source(&self, range: Range<usize>, typed: Typed<'_>) -> Replacement {
        let mut text = typed.text().to_string();
        let index = self.blocks_in(&range).start;
        let block = self.blocks.get(index);
        if matches!(typed, Typed::LineBreak(_)) {
            text.push_str(&self.line_prefix(range.start));
        }
        let cursor = range.start + text.len();
        let is_fenced = |block: &&Block| {
            matches!(block.kind, BlockKind::Code { .. } | BlockKind::Properties)
                && block.content.is_empty()
                && block.content.end < block.source.end
                && markdown::line_break(&self.text, block.content.end) == 0
        };
        // Without this, the first line of text would be part of the closing symbols.
        if !text.is_empty() && block.filter(is_fenced).is_some() {
            text.push_str(self.line_ending_beside(index));
        }
        Replacement {
            cursor,
            edits: vec![(range, text)],
            substitution: None,
            formats: None,
        }
    }

    /// What a new line in the same quotes and list items starts with.
    fn line_prefix(&self, offset: usize) -> String {
        let block = self.blocks.get(self.block_at(offset));
        if block.is_some_and(|block| block.kind == BlockKind::Properties) {
            return String::new();
        }
        let start = markdown::line_start(&self.text, offset);
        let lead = self.text.get(start..offset).unwrap_or("");
        let is_source =
            |block: &Block| !block.holds_formatting() && block.kind != BlockKind::SceneBreak;
        let is_prefix = |character: char| matches!(character, '>' | ' ' | '\t');
        let is_symbol = |place: usize| {
            self.span_at(place)
                .is_some_and(|span| span.shown == Shown::Symbol)
        };
        let prefix = lead
            .char_indices()
            .take_while(|(index, character)| {
                is_symbol(start + index) && !matches!(character, '`' | '~')
            })
            .map(|(_, character)| if is_prefix(character) { character } else { ' ' });
        let prefix: String = prefix.collect();
        if block.is_some_and(is_source) {
            return prefix;
        }
        // A blank line needs a quote's symbols, but no indentation.
        let quotes = prefix.trim_end_matches([' ', '\t']).len();
        let has_space = quotes > 0 && quotes < prefix.len();
        prefix
            .get(..quotes + usize::from(has_space))
            .unwrap_or("")
            .into()
    }

    /// The line break before or after a block.
    fn line_ending_beside(&self, block: usize) -> &str {
        let after = self.blocks.get(block).map(|block| block.source.end);
        let before = block
            .checked_sub(1)
            .and_then(|before| self.blocks.get(before));
        let places = after
            .into_iter()
            .chain(before.map(|before| before.source.end));
        let mut found = places.filter_map(|place| {
            let length = markdown::line_break(&self.text, place);
            self.text.get(place..place + length)
        });
        found.find(|found| !found.is_empty()).unwrap_or("\n")
    }

    /// Text typed at a scene break goes on a line of its own below it.
    fn replace_after_line(
        &self,
        offset: usize,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let index = self.block_at(offset);
        let end = self.blocks.get(index)?.source.end;
        if matches!(typed, Typed::Nothing) {
            return Some(plain(offset..offset, typed));
        }
        let line = [self.line_ending_beside(index), &self.line_prefix(end)].concat();
        let mut steps = Steps::new(self);
        steps.edit(end..end, &line);
        let cursor = end + line.len();
        if matches!(typed, Typed::LineBreak(_)) {
            return Some(Replacement {
                cursor,
                ..steps.finish(plain(cursor..cursor, Typed::Nothing))
            });
        }
        let next = self.blocks.get(index + 1);
        if next.is_some_and(|next| next.kind != BlockKind::Blank) {
            steps.edit(cursor..cursor, &line);
        }
        let replacement = steps
            .section
            .replace(cursor..cursor, typed, ViewMode::Hidden, formats);
        Some(steps.finish(replacement))
    }

    /// Replaces a selection of several blocks when text can't join all of them.
    ///
    /// The ones that are selected whole go away. The others keep their symbols, and lose only the
    /// text that's selected.
    fn replace_blocks(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let formats = self.formats_replaced(range).or(formats);
        let mode = ViewMode::Hidden;
        let is_deleted = matches!(typed, Typed::Nothing);
        let mut touched = self.blocks.get(self.blocks_in(range))?.iter();
        let first_shown =
            touched.find(|block| block.kind != BlockKind::Blank && range.start < block.content.end);
        let mut steps = Steps::new(self);
        let selected = steps.remove_whole_blocks(range.clone(), is_deleted)?;
        let mut selected = steps.remove_later_parts(selected, is_deleted)?;
        if let Some(end) = steps.section.end_above_text(&selected) {
            selected.end = end.max(selected.start);
        }
        if !is_deleted && !first_shown.is_some_and(can_join) {
            // What's typed looks like the first block, not like the rest of the selection.
            let rest = steps.section.replace(selected, Typed::Nothing, mode, None);
            selected = rest.cursor..rest.cursor;
            steps.apply(rest.edits);
        }
        let replacement = steps.section.replace(selected, typed, mode, formats);
        Some(steps.finish(replacement))
    }

    /// Where a selection has to end to leave a blank line, if it ends in one right above some text.
    fn end_above_text(&self, range: &Range<usize>) -> Option<usize> {
        let last = self.blocks_in(range).last()?;
        let is_blank = |block: &Block| block.kind == BlockKind::Blank;
        let is_above_text =
            is_blank(self.blocks.get(last)?) && !is_blank(self.blocks.get(last + 1)?);
        let above = self.blocks.get(last.checked_sub(1)?)?;
        is_above_text.then_some(above.source.end)
    }

    /// The last block in a selection that text can't join and that's selected whole.
    fn whole_block(&self, range: &Range<usize>) -> Option<usize> {
        self.blocks_in(range).rev().find_map(|index| {
            let source = self.whole_source(index, range)?;
            (!can_join(self.blocks.get(index)?) && !source.is_empty()).then_some(index)
        })
    }

    /// The source of a block, or of the table it's in, if a selection covers all of it.
    fn whole_source(&self, index: usize, range: &Range<usize>) -> Option<Range<usize>> {
        let block = self.blocks.get(index)?;
        let is_table = |container: &&Container| container.kind == ContainerKind::Table;
        let table = block.containers.iter().find(is_table);
        let is_same = |other: &&Block| match table {
            Some(table) => other.containers.contains(table),
            None => other.source == block.source,
        };
        let first = self.blocks.iter().find(is_same)?;
        let last = self.blocks.iter().rfind(is_same)?;
        let source = first.source.start..last.source.end;
        let content = if block.kind == BlockKind::SceneBreak {
            source.clone()
        } else {
            inline::room(&self.text, first).start..inline::room(&self.text, last).end
        };
        (range.start <= content.start && content.end <= range.end).then_some(source)
    }

    /// Puts a line break at the start or end of a block outside the block's own symbols, so that a
    /// heading, list item or table stays whole.
    fn break_outside(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        if !matches!(typed, Typed::LineBreak(_)) {
            return None;
        }
        let index = self.blocks_in(range).start;
        let block = self
            .blocks
            .get(index)
            .filter(|block| block.holds_formatting())?;
        let inline = self.inline(&(index..index + 1))?;
        if inline.index_at(range.start) != inline.index_at(range.end)
            || self.block_at(range.end) != index
        {
            return None;
        }
        let (above, below) = inline
            .atoms
            .split_at_checked(inline.index_at(range.start))?;
        let is_empty = |atoms: &[Atom]| atoms.iter().all(|atom| atom.is_hidden);
        let (is_first, is_last) = (is_empty(above), is_empty(below));
        if is_first && is_last && !is_cell(block) {
            return None;
        }
        let is_first = is_first && (is_cell(block) || block.source.start < inline.source.start);
        let is_last = is_last && (is_cell(block) || inline.source.end < block.source.end);
        let before = is_first.then_some((block.source.start, index));
        let after = is_last.then_some((block.source.end, index + 1));
        let mut places = before.into_iter().chain(after);
        let place = places
            .find(|(place, blocks)| self.only_adds_blank(typed, *place, *blocks))?
            .0;
        Some(Replacement {
            formats: Some(
                formats.unwrap_or_else(|| self.formats_at(range.start, ViewMode::Hidden)),
            ),
            ..plain(place..place, typed)
        })
    }

    /// Whether a line break between two blocks only adds an empty one there.
    fn only_adds_blank(&self, typed: Typed<'_>, place: usize, blocks_before: usize) -> bool {
        let part = |range: Range<usize>| self.text.get(range).unwrap_or("");
        let (before, after) = (part(0..place), part(place..self.text.len()));
        let after = Self::new([before, typed.text(), after].concat());
        let is_new = |block: &Block| block.kind == BlockKind::Blank;
        let mut rest = after.blocks.clone();
        blocks_before < rest.len()
            && is_new(&rest.remove(blocks_before))
            && rest.len() == self.blocks.len()
            && self.blocks.iter().zip(&rest).all(is_same_block)
    }

    fn is_inside_symbol(&self, offset: usize) -> bool {
        self.span_at(offset).is_some_and(|span| {
            let is_shown = matches!(span.shown, Shown::Text | Shown::Replaced(_));
            !is_shown && span.source.start < offset
        })
    }

    fn span_at(&self, offset: usize) -> Option<&Span> {
        let index = self
            .blocks
            .partition_point(|block| block.source.end <= offset);
        let spans = &self.blocks.get(index)?.spans;
        let index = spans.partition_point(|span| span.source.end <= offset);
        spans
            .get(index)
            .filter(|span| span.source.contains(&offset))
    }

    /// Changes only the range, whatever that does to the formatting.
    fn replace_plainly(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Replacement {
        let formats = self
            .formats_replaced(&range)
            .or(formats)
            .unwrap_or_else(|| self.formats_at(range.start, mode));
        Replacement {
            formats: Some(formats),
            ..plain(range, typed)
        }
    }

    /// What replaces some text, now or in the next key press, is formatted like it. Spaces don't
    /// count, because markdown can't always say what formatting they have.
    fn formats_replaced(&self, range: &Range<usize>) -> Option<Formats> {
        let blocks = self.blocks_in(range);
        let inline = self.inline(&blocks)?;
        let replaced = inline.index_at(range.start)..inline.index_at(range.end);
        let mut atoms = inline.atoms.get(replaced)?.iter();
        atoms.find(|atom| !atom.is_space()).map(|atom| atom.formats)
    }

    /// What to type with after some text is gone, unless the text around the cursor decides. If
    /// only spaces go, that's what was waiting before, but only next to text that has it.
    fn formats_after_deleting(
        &self,
        range: &Range<usize>,
        mode: ViewMode,
        formats: Option<Formats>,
        replacement: &Replacement,
    ) -> Option<Formats> {
        if range.is_empty() {
            return formats;
        }
        if let Some(replaced) = self.formats_replaced(range) {
            return (mode == ViewMode::Hidden).then_some(replaced);
        }
        let formats = formats?;
        let mut after = Steps::new(self);
        after.apply(replacement.edits.clone());
        let index = after.section.block_at(replacement.cursor);
        let inline = after.section.inline(&(index..index + 1))?;
        let last = inline.last_formats(inline.index_at(replacement.cursor));
        (last == Some(formats)).then_some(formats)
    }

    /// Moves a place out of the symbols around code, frontmatter and so on, and off the line under
    /// a table's headings, which doesn't show.
    fn on_screen(&self, offset: usize) -> usize {
        let index = self.block_at(offset);
        let place = || {
            let block = self.blocks.get(index)?;
            if block.kind == BlockKind::TableRule {
                let next = self.blocks.get(index + 1).map(|next| next.source.start);
                let above = self.blocks.get(index.checked_sub(1)?)?;
                return Some(next.unwrap_or(inline::room(&self.text, above).end));
            }
            if block.holds_formatting() || block.kind == BlockKind::SceneBreak {
                return None;
            }
            let inline = self.inline(&(index..index + 1))?;
            let index = inline.index_at(offset);
            let Some(before) = index
                .checked_sub(1)
                .and_then(|before| inline.atoms.get(before))
            else {
                return Some(block.content.start);
            };
            let end = before.source.as_ref()?.end;
            // Without a closing fence, code can go on in an empty line at its end.
            let gap = self.text.get(end..offset).unwrap_or("");
            let is_blank = |character: char| character.is_whitespace() || character == '>';
            if offset == block.source.end && gap.contains(['\n', '\r']) && gap.chars().all(is_blank)
            {
                return Some(offset);
            }
            // A line in a quote or a list item starts after their symbols.
            let line = gap.trim_start_matches([' ', '\t', '>']);
            Some(match inline.source_of(index) {
                Some(next) if before.shown == "\n" => next.start,
                None if before.shown == "\n" => end + gap.len() - line.len(),
                _ => end,
            })
        };
        place().unwrap_or(offset)
    }

    /// Adds the blocks on either side of a region, which the text in it can join.
    fn with_blocks_beside(&self, region: &Range<usize>) -> Range<usize> {
        let can_join = |index: usize| self.blocks.get(index).is_some_and(can_join);
        let before = region
            .start
            .checked_sub(1)
            .filter(|before| can_join(*before));
        let end = region.end + usize::from(can_join(region.end));
        before.unwrap_or(region.start)..end
    }

    fn replace_formatted(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let region = self.blocks_in(range);
        if !self
            .blocks
            .get(region.clone())?
            .iter()
            .all(Block::holds_formatting)
        {
            return None;
        }
        let draft = self.inline(&region)?;
        let around = stop_at(&draft, range.start, mode)?;
        let formats = self.formats_replaced(range).or(formats);
        let formats = formats.unwrap_or(around.formats);
        let replaced = draft.atoms.get(draft.index_at(range.start));
        let replaced = replaced.filter(|_| draft.index_at(range.end) > draft.index_at(range.start));
        let link = replaced.map_or(around.link, |atom| atom.link);
        let stop = Stop {
            offset: range.start,
            formats,
            link,
        };

        let wider = self.with_blocks_beside(&region);
        let regions = [
            Some(region.clone()),
            Some(wider).filter(|wider| *wider != region),
        ];
        let mut rewrites = Vec::new();
        for region in regions.into_iter().flatten() {
            rewrites.push(self.rewrite_with(region, range, typed, stop)?);
        }
        let mut found = None;
        for (rewrite, removed) in &rewrites {
            let places = match rewrite.draft.source_of(removed.start) {
                _ if mode == ViewMode::Faded => vec![Stop {
                    offset: range.start,
                    ..around
                }],
                Some(source) if !removed.is_empty() => vec![Stop {
                    offset: source.start,
                    ..stop
                }],
                _ => rewrite.draft.stops_before(removed.start).collect(),
            };
            let is_as_wanted = |place: &&Stop| place.formats == formats && place.link == link;
            let (first, rest): (Vec<&Stop>, Vec<&Stop>) = places.iter().partition(is_as_wanted);
            let attempts = first.iter().chain(&rest).map(|place| {
                let gaps = rewrite.gaps(&self.text, removed, place.offset);
                let written = rewrite.write(&gaps, &BTreeSet::new());
                let attempt = self.attempt(rewrite, &rewrite.wanted, written, true).ok()?;
                Some((rewrite.clone(), gaps, attempt))
            });
            found = found.or_else(|| attempts.flatten().next());
        }
        let place = |rewrite: &Rewrite, removed: &Range<usize>| {
            let mut stops = rewrite.draft.stops_before(removed.start);
            let place = stops.find(|place| place.formats == formats && place.link == link);
            place.map_or(range.start, |place| place.offset)
        };
        let write = |(rewrite, removed): &(Rewrite, Range<usize>)| {
            let gaps = rewrite.gaps(&self.text, removed, place(rewrite, removed));
            let (attempt, loss) = self.rewrite(rewrite, &gaps, false)?;
            Some((rewrite.clone(), gaps, attempt, loss))
        };
        let (rewrite, gaps, literal) = match found {
            Some(found) => found,
            None => {
                let mut written = rewrites.iter().find_map(write);
                for simpler in [
                    Rewrite::leave_spaces,
                    Rewrite::split_code,
                    Rewrite::leave_code,
                ] {
                    let has_loss = |(.., loss): &(_, _, _, Loss)| *loss != Loss::default();
                    if written.as_ref().is_none_or(has_loss) {
                        let simpler = rewrites.iter().filter_map(|(rewrite, removed)| {
                            Some((simpler(rewrite)?, removed.clone()))
                        });
                        let simpler: Vec<_> = simpler.collect();
                        let other = simpler.iter().find_map(write);
                        let all = written.into_iter().chain(other);
                        written = all.min_by_key(|(.., loss)| *loss);
                    }
                }
                let (rewrite, gaps, attempt, _) = written?;
                (rewrite, gaps, attempt)
            }
        };

        let substitution = match typed {
            Typed::Text(key) if mode == ViewMode::Hidden => self.finish(&rewrite, &gaps, key),
            _ => None,
        };
        let last = rewrite.near.end.checked_sub(1);
        let cursor = last.and_then(|last| literal.atoms.get(last).cloned());
        let substitution = substitution.map(|(finished, cursor)| {
            let edits = edits(&literal.written, &finished, rewrite.draft.source.start);
            (edits, cursor)
        });
        Some(Replacement {
            edits: rewrite.edits(&self.text, &literal.written)?,
            cursor: cursor.map_or(rewrite.draft.source.start, |atom| atom.end),
            substitution,
            formats: Some(formats),
        })
    }

    /// What a region should show once something is typed there, and which atoms that removes.
    fn rewrite_with(
        &self,
        region: Range<usize>,
        range: &Range<usize>,
        typed: Typed<'_>,
        stop: Stop,
    ) -> Option<(Rewrite, Range<usize>)> {
        let draft = self.inline(&region)?;
        let mut removed = draft.index_at(range.start)..draft.index_at(range.end);
        // Spaces that don't show go with the line break before them.
        let last = removed
            .clone()
            .last()
            .and_then(|last| draft.atoms.get(last));
        if last.is_some_and(Atom::is_break) {
            let rest = draft.atoms.iter().skip(removed.end);
            removed.end += rest.take_while(|atom| atom.is_hidden).count();
        }
        let new = |kind, text: String| Atom::new(kind, text, stop.formats, stop.link);
        let atoms: Vec<Atom> = match typed {
            Typed::Nothing => Vec::new(),
            Typed::Text(text) => text
                .chars()
                .map(|character| new(AtomKind::Text, character.into()))
                .collect(),
            Typed::LineBreak(text) => vec![new(AtomKind::LineBreak, text.into())],
        };
        let near = removed.start..removed.start + atoms.len();
        let mut wanted = draft.clone();
        wanted.replace(removed.clone(), atoms);
        if self.is_one_line(self.blocks_in(range).start) {
            wanted.end_block_at_line_break(near.start);
        }
        let spaces = if typed.is_blank() {
            near.start..near.start
        } else {
            wanted.continue_through_spaces(near.start, stop.formats)
        };
        let removes_break = draft.atoms.get(removed.clone())?.iter().any(Atom::is_break);
        let keeps_blocks = !matches!(typed, Typed::LineBreak(_))
            && !removes_break
            && !draft.is_on_blank_line(removed.start)
            && !wanted.is_on_blank_line(near.start);
        let rewrite = Rewrite {
            region,
            draft,
            wanted,
            near,
            spaces,
            code_lost: 0,
            splits_code: false,
            keeps_blocks,
        };
        Some((rewrite, removed))
    }

    /// The markdown as it was typed, if that makes the parser read what ends at the cursor as
    /// formatting, a link or something else that hides its symbols. Also returns the cursor.
    fn finish(&self, rewrite: &Rewrite, gaps: &[String], key: &str) -> Option<(Written, usize)> {
        let wanted = &rewrite.wanted;
        let last = rewrite.near.end.checked_sub(1)?;
        if !matches!(key.as_bytes(), [key] if key.is_ascii_punctuation())
            || wanted.atoms.get(last)?.is_code()
        {
            return None;
        }
        let mut bare = BTreeSet::new();
        if matches!(key, "*" | "_" | "~" | "`") {
            let is_key = |index: &usize| {
                let atom = wanted.atoms.get(*index);
                atom.is_some_and(|atom| atom.shown == key && !atom.is_code())
            };
            let run_before = |end: usize| (0..end).rev().take_while(is_key).count();
            let close = run_before(rewrite.near.end);
            let mut end = rewrite.near.end - close;
            while run_before(end) != close {
                end = end.checked_sub(run_before(end).max(1))?;
            }
            bare.extend(end - close..end);
            bare.extend(rewrite.near.end - close..rewrite.near.end);
        }
        let written = rewrite.write_with(gaps, |index, atom| {
            if bare.contains(&index) {
                atom.shown.clone()
            } else {
                atom.text.clone()
            }
        });
        let after = self.with_region(rewrite, &written);
        let blocks = self.changed_blocks(rewrite, &after, true)?;
        let actual = Inline::new(&after.text, after.blocks.get(blocks)?)?;
        let cursor = rewrite.in_section(written.atoms.get(last)?.as_ref()?)?.end;
        let start = after.construct_before(cursor)?;
        let is_first = |atom: &Option<Range<usize>>| {
            let place = atom.as_ref().and_then(|atom| rewrite.in_section(atom));
            place.is_some_and(|place| place.start == start)
        };
        let first = written.atoms.iter().position(is_first)?;
        let is_half_done = first
            .checked_sub(1)
            .and_then(|before| wanted.atoms.get(before))
            .is_some_and(|before| before.shown == key);
        let shorter = wanted.atoms.len().checked_sub(actual.atoms.len())?;
        let is_only_change = (0..first).all(|index| is_same_atom(wanted, index, &actual, index))
            && (rewrite.near.end..wanted.atoms.len()).all(|index| {
                let moved = index.checked_sub(shorter);
                moved.is_some_and(|moved| is_same_atom(wanted, index, &actual, moved))
            });
        let is_done = shorter > 0 && actual.index_at(cursor) + shorter == rewrite.near.end;
        (is_done && !is_half_done && is_only_change).then_some((written, cursor))
    }

    /// Where the formatting, link, image or character code that ends at a place starts.
    fn construct_before(&self, end: usize) -> Option<usize> {
        let block = self.blocks.get(self.block_at(end))?;
        let mut spans = block.spans.iter().rev();
        let last = spans.find(|span| span.source.end == end && !span.source.is_empty())?;
        match last.shown {
            Shown::Replaced(_) => Some(last.source.start),
            Shown::Close(node) => {
                let open = block
                    .spans
                    .iter()
                    .find(|span| span.shown == Shown::Open(node));
                Some(open?.source.start)
            }
            _ => None,
        }
    }

    /// Writes the formatted text around a change again, so that it shows what it should. If symbols
    /// further away get in the way, it writes everything in the region again.
    fn rewrite(
        &self,
        rewrite: &Rewrite,
        gaps: &[String],
        is_exact: bool,
    ) -> Option<(Attempt, Loss)> {
        let stretch = rewrite.wanted.formatted_stretch(&rewrite.near);
        let everything = 0..rewrite.wanted.atoms.len();
        let mut stretches = [stretch, everything].into_iter();
        stretches.find_map(|stretch| self.rewrite_stretch(rewrite, gaps, stretch, is_exact))
    }

    /// The parser has the last word. Where it reads some of the writer's own characters as
    /// symbols, they get a backslash.
    fn rewrite_stretch(
        &self,
        rewrite: &Rewrite,
        gaps: &[String],
        stretch: Range<usize>,
        is_exact: bool,
    ) -> Option<(Attempt, Loss)> {
        let placed = symbols::place(
            &rewrite.wanted,
            &stretch,
            &rewrite.near,
            is_exact,
            rewrite.splits_code,
        )?;
        let loss = Loss {
            typed: placed.loss.typed + rewrite.code_lost,
            ..placed.loss
        };
        let mut wanted = rewrite.wanted.clone();
        for (atom, formats) in wanted
            .atoms
            .iter_mut()
            .skip(stretch.start)
            .zip(placed.formats)
        {
            atom.formats = formats;
        }
        let gaps: Vec<String> = gaps
            .iter()
            .take(stretch.start)
            .cloned()
            .chain(placed.gaps)
            .chain(gaps.iter().skip(stretch.end + 1).cloned())
            .collect();
        let can_escape = |index: &usize| wanted.atoms.get(*index).is_some_and(can_escape);
        let everything = 0..wanted.atoms.len();
        let mut wider = [stretch, everything].into_iter();
        let mut escaped = BTreeSet::new();
        let attempt = |escaped: &BTreeSet<usize>| {
            self.attempt(rewrite, &wanted, rewrite.write(&gaps, escaped), false)
        };
        let mut found = loop {
            let misread = match attempt(&escaped) {
                Ok(found) => break found,
                Err(misread) => misread,
            };
            let count = escaped.len();
            escaped.extend(misread);
            while escaped.len() == count {
                escaped.extend(wider.next()?.filter(can_escape));
            }
        };
        // Which character the parser misread isn't always clear, so some of them may not need it.
        let shown = |index: &usize| match wanted.atoms.get(*index)?.shown.as_str() {
            "!" | "]" => Some("["),
            ">" => Some("<"),
            character => Some(character),
        };
        // The ones that work together, such as the stars around a word, may all need it.
        let group = |index: &usize| {
            let character = shown(index);
            let is_alone = character.is_none_or(|character| !"*_~`[<$|".contains(character));
            (character, is_alone.then_some(*index))
        };
        let groups: BTreeSet<_> = escaped.iter().map(group).collect();
        for removed in groups {
            let is_other = |index: &&usize| group(index) != removed;
            let fewer: BTreeSet<usize> = escaped.iter().filter(is_other).copied().collect();
            if let Ok(simpler) = attempt(&fewer) {
                (found, escaped) = (simpler, fewer);
            }
        }
        Some((found, loss))
    }

    fn with_region(&self, rewrite: &Rewrite, written: &Written) -> Self {
        let part = |range: Range<usize>| self.text.get(range).unwrap_or("");
        let source = &rewrite.draft.source;
        Self::new(
            [
                part(0..source.start),
                &written.text,
                part(source.end..self.text.len()),
            ]
            .concat(),
        )
    }

    /// Parses some markdown in place of a region, and compares what it shows with what it should.
    ///
    /// If they differ, it returns the atoms that the parser reads as the start of a symbol. Raw
    /// HTML and math look the same as text, but only what the writer typed can turn text into them.
    fn attempt(
        &self,
        rewrite: &Rewrite,
        wanted: &Inline,
        written: Written,
        can_become_literal: bool,
    ) -> Result<Attempt, Vec<usize>> {
        let after = self.with_region(rewrite, &written);
        let find_atoms = || {
            let blocks = self.changed_blocks(rewrite, &after, rewrite.keeps_blocks)?;
            let actual = Inline::new(&after.text, after.blocks.get(blocks)?)?;
            let is_same = wanted.atoms.len() == actual.atoms.len()
                && (0..wanted.atoms.len()).all(|index| {
                    let becomes_literal = || {
                        let is_literal = |inline: &Inline| -> Option<bool> {
                            Some(inline.atoms.get(index)?.literal.is_some())
                        };
                        is_literal(wanted) == Some(false) && is_literal(&actual) == Some(true)
                    };
                    is_same_atom(wanted, index, &actual, index)
                        && (can_become_literal || !becomes_literal())
                });
            let atoms = actual.atoms.into_iter().map(|atom| atom.source);
            is_same.then(|| atoms.collect::<Option<Vec<_>>>())?
        };
        if let Some(atoms) = find_atoms() {
            return Ok(Attempt { written, atoms });
        }
        let is_misread = |index: &usize| {
            let Some(atom) = wanted.atoms.get(*index) else {
                return false;
            };
            let place = written.atoms.get(*index).cloned().flatten();
            let place = place.and_then(|place| rewrite.in_section(&place));
            can_escape(atom)
                && place.is_none_or(|place| {
                    let span = after.span_at(place.start);
                    span.is_none_or(|span| {
                        let is_text = span.shown == Shown::Text && span.kind == RunKind::Prose;
                        // The line under a heading starts at the line break before it, and `1.` at
                        // the number.
                        let before = after.text.get(span.source.start..place.start);
                        let is_first = before.is_some_and(|before| {
                            let mut before = before.trim().bytes();
                            before.all(|byte| byte.is_ascii_digit())
                        });
                        let is_symbol = span.shown == Shown::Symbol && is_first;
                        !is_text && (span.source.start == place.start || is_symbol)
                    })
                })
        };
        Err((0..wanted.atoms.len()).filter(is_misread).collect())
    }

    /// Which blocks of the text after a change come from the region. Returns `None` if the change
    /// reached other blocks, or turned the region into something it shouldn't.
    fn changed_blocks(
        &self,
        rewrite: &Rewrite,
        after: &Self,
        keeps_blocks: bool,
    ) -> Option<Range<usize>> {
        let region = &rewrite.region;
        let blocks_after = self.blocks.len().checked_sub(region.end)?;
        let end = after.blocks.len().checked_sub(blocks_after)?;
        let changed = after.blocks.get(region.start..end)?;
        let old = self.blocks.get(region.clone())?;
        let can_have = |new: &Block| {
            is_cell(new) == old.iter().any(is_cell)
                && old.iter().any(|old| starts_with_containers(old, new))
        };
        if !changed
            .iter()
            .all(|new| new.holds_formatting() && can_have(new))
        {
            return None;
        }
        let before = self.blocks.get(..region.start)?.iter();
        let rest = self.blocks.get(region.end..)?.iter();
        let is_rest_same = before.zip(&after.blocks).all(is_same_block)
            && rest.zip(after.blocks.get(end..)?).all(is_same_block);
        let is_kept = old.len() == changed.len()
            && old
                .iter()
                .zip(changed)
                .all(|(old, new)| is_same_kind(old, new));
        (is_rest_same && (is_kept || !keeps_blocks)).then_some(region.start..end)
    }

    /// Whether every character in a range that can have a format has it. Returns `None` if none
    /// can.
    pub fn has_format(&self, range: &Range<usize>, format: Format) -> Option<bool> {
        let mut found = None;
        for (_, inline, atoms) in self.formatted_blocks(range) {
            for atom in inline.atoms.iter().skip(atoms.start).take(atoms.len()) {
                if atom.counts_for(format) {
                    found = Some(found.unwrap_or(true) && atom.formats.contains(format));
                }
            }
        }
        found
    }

    /// Each block in a range that can have formatting, and which of its atoms are in the range.
    fn formatted_blocks(
        &self,
        range: &Range<usize>,
    ) -> impl Iterator<Item = (usize, Inline, Range<usize>)> {
        self.blocks
            .iter()
            .enumerate()
            .skip(self.blocks_in(range).start)
            .take_while(|(_, block)| block.source.start < range.end)
            .filter(|(_, block)| block.holds_formatting())
            .filter_map(|(index, _)| {
                let inline = self.inline(&(index..index + 1))?;
                let atoms = inline.index_at(range.start)..inline.index_at(range.end);
                (!atoms.is_empty()).then_some((index, inline, atoms))
            })
    }

    /// Turns a format on or off for a range, and returns where the range is afterwards.
    ///
    /// Returns `None` if markdown can't say it.
    pub fn set_format(
        &self,
        range: &Range<usize>,
        format: Format,
        is_on: bool,
    ) -> Option<(Edits, Range<usize>)> {
        let mut edits: Edits = Vec::new();
        let mut start = range.start;
        let mut end = None;
        let length = |edits: &Edits| -> (usize, usize) {
            edits
                .iter()
                .fold((0, 0), |(removed, added), (range, text)| {
                    (removed + range.len(), added + text.len())
                })
        };
        for (index, draft, atoms) in self.formatted_blocks(range) {
            let selected = draft.atoms.get(atoms.clone())?;
            let is_wrong =
                |atom: &Atom| atom.counts_for(format) && atom.formats.contains(format) != is_on;
            if !selected.iter().any(is_wrong) {
                continue;
            }
            let mut wanted = draft.clone();
            wanted.set_format(&atoms, format, is_on);
            let rewrite = Rewrite {
                region: index..index + 1,
                draft,
                wanted,
                near: atoms.clone(),
                spaces: atoms.end..atoms.end,
                code_lost: 0,
                splits_code: false,
                keeps_blocks: true,
            };
            let gaps = rewrite.gaps(&self.text, &(0..0), 0);
            let (attempt, _) = self.rewrite(&rewrite, &gaps, true)?;
            let (removed, added) = length(&edits);
            let moved = |offset: usize| (offset + added).saturating_sub(removed);
            if index == self.blocks_in(range).start {
                start = moved(attempt.atoms.get(atoms.start)?.start);
            }
            if index == self.block_at(range.end) {
                end = Some(moved(attempt.atoms.get(atoms.end.checked_sub(1)?)?.end));
            }
            edits.extend(rewrite.edits(&self.text, &attempt.written)?);
        }
        let (removed, added) = length(&edits);
        let end = end.unwrap_or((range.end + added).saturating_sub(removed));
        Some((edits, start..end))
    }
}

impl Rewrite {
    /// The same without formatting on the spaces before the change.
    fn leave_spaces(&self) -> Option<Self> {
        if self.spaces.is_empty() {
            return None;
        }
        let mut simpler = self.clone();
        let spaces = simpler.wanted.atoms.iter_mut().skip(self.spaces.start);
        for atom in spaces.take(self.spaces.len()) {
            atom.formats = Formats::default();
        }
        Some(simpler)
    }

    /// The same with symbols on either side of new code, so that it can't start a list, a quote or
    /// another block. A backslash doesn't stop that in code.
    fn split_code(&self) -> Option<Self> {
        let mut near = self
            .wanted
            .atoms
            .iter()
            .skip(self.near.start)
            .take(self.near.len());
        near.any(Atom::is_code).then(|| Self {
            splits_code: true,
            ..self.clone()
        })
    }

    /// The same with the new atoms outside the code around them, where a backslash works.
    fn leave_code(&self) -> Option<Self> {
        let mut simpler = self.clone();
        let atoms = simpler.wanted.atoms.iter_mut().skip(self.near.start);
        for atom in atoms.take(self.near.len()).filter(|atom| atom.is_code()) {
            atom.formats = atom.formats.without(Format::Code);
            simpler.code_lost += 1;
        }
        (simpler.code_lost > 0).then_some(simpler)
    }

    /// What is before each wanted atom, and after the last, if nothing changes but the atoms.
    ///
    /// New atoms go at `place`. What was around the removed ones stays.
    fn gaps(&self, text: &str, removed: &Range<usize>, place: usize) -> Vec<String> {
        let source = &self.draft.source;
        let sources = self
            .draft
            .atoms
            .iter()
            .filter_map(|atom| atom.source.clone());
        let mut end = source.start;
        let mut gaps: Vec<Range<usize>> = Vec::new();
        for source in sources.chain(std::iter::once(source.end..source.end)) {
            gaps.push(end..source.start);
            end = source.end;
        }
        let part = |range: Range<usize>| text.get(range).unwrap_or("");
        let own = |gap: &Range<usize>| part(gap.clone()).to_string();
        let changed = gaps.get(removed.start..=removed.end).unwrap_or(&[]);
        let before = changed
            .iter()
            .map(|gap| part(gap.start..gap.end.min(place).max(gap.start)));
        let after = changed
            .iter()
            .map(|gap| part(gap.start.max(place).min(gap.end)..gap.end));
        let new = removed.end + self.wanted.atoms.len() - self.draft.atoms.len();
        let count = new.saturating_sub(removed.start);
        let mut around: Vec<String> = vec![String::new(); count + 1];
        if let Some(first) = around.first_mut() {
            first.extend(before);
        }
        if let Some(last) = around.last_mut() {
            last.extend(after);
        }
        let unchanged = |range: &[Range<usize>]| range.iter().map(own).collect::<Vec<_>>();
        [
            unchanged(gaps.get(..removed.start).unwrap_or(&[])),
            around,
            unchanged(gaps.get(removed.end + 1..).unwrap_or(&[])),
        ]
        .concat()
    }

    fn write(&self, gaps: &[String], escaped: &BTreeSet<usize>) -> Written {
        self.write_with(gaps, |index, atom| {
            if escaped.contains(&index) {
                format!("\\{}", atom.shown)
            } else {
                atom.text.clone()
            }
        })
    }

    fn write_with(&self, gaps: &[String], text_of: impl Fn(usize, &Atom) -> String) -> Written {
        let mut written = Written {
            text: String::new(),
            atoms: Vec::with_capacity(self.wanted.atoms.len()),
        };
        let mut atoms = self.wanted.atoms.iter().enumerate();
        for gap in gaps {
            written.text.push_str(gap);
            let Some((index, atom)) = atoms.next() else {
                break;
            };
            let start = written.text.len();
            if atom.is_code() && !self.wanted.ends_paragraph(index) {
                written
                    .text
                    .push_str(atom.code_text(self.wanted.is_in_table));
            } else {
                written.text.push_str(&text_of(index, atom));
            }
            written.atoms.push(Some(start..written.text.len()));
        }
        written
    }

    fn in_section(&self, range: &Range<usize>) -> Option<Range<usize>> {
        let start = self.draft.source.start;
        Some(start.checked_add(range.start)?..start.checked_add(range.end)?)
    }

    fn edits(&self, text: &str, written: &Written) -> Option<Edits> {
        let source = &self.draft.source;
        let in_region = |atom: &Atom| {
            let source = atom.source.as_ref()?;
            Some(
                source.start.checked_sub(self.draft.source.start)?
                    ..source.end.checked_sub(self.draft.source.start)?,
            )
        };
        let draft = Written {
            text: text.get(source.clone())?.into(),
            atoms: self.wanted.atoms.iter().map(in_region).collect(),
        };
        Some(edits(&draft, written, source.start))
    }
}

/// Small edits that turn some markdown into other markdown for the same atoms. `start` is where it
/// is in the section.
fn edits(old: &Written, new: &Written, start: usize) -> Edits {
    let mut edits = Vec::new();
    let mut old_end = 0;
    let mut new_end = 0;
    let atoms = old.atoms.iter().cloned().zip(new.atoms.iter().cloned());
    let unchanged = atoms.filter_map(|(before, after)| {
        let (before, after) = (before?, after?);
        (old.text.get(before.clone()) == new.text.get(after.clone())).then_some((before, after))
    });
    let end = (
        old.text.len()..old.text.len(),
        new.text.len()..new.text.len(),
    );
    for (before, after) in unchanged.chain([end]) {
        let removed = old.text.get(old_end..before.start).unwrap_or("");
        let added = new.text.get(new_end..after.start).unwrap_or("");
        if removed != added {
            edits.push(smallest_edit(start + old_end, removed, added));
        }
        old_end = before.end;
        new_end = after.end;
    }
    edits
}

fn smallest_edit(start: usize, before: &str, after: &str) -> (Range<usize>, String) {
    let prefix = shared_length(before.chars(), after.chars());
    let before = before.get(prefix..).unwrap_or("");
    let after = after.get(prefix..).unwrap_or("");
    let suffix = shared_length(before.chars().rev(), after.chars().rev());
    let removed = before.len() - suffix;
    let added = after.get(..after.len() - suffix).unwrap_or("");
    let start = start + prefix;
    (start..start + removed, added.into())
}

/// In bytes.
fn shared_length(first: impl Iterator<Item = char>, second: impl Iterator<Item = char>) -> usize {
    first
        .zip(second)
        .take_while(|(first, second)| first == second)
        .map(|(character, _)| character.len_utf8())
        .sum()
}

/// The source of the character before or after an atom, which can be several atoms, or `None` if
/// there is no other on screen.
fn character_beside(inline: &Inline, place: usize, is_before: bool) -> Option<Range<usize>> {
    let (before, after) = inline.atoms.split_at_checked(place)?;
    let is_shown = |atom: &&Atom| !atom.is_hidden;
    let shown = |atoms: &[Atom]| -> String {
        let atoms = atoms.iter().filter(is_shown);
        atoms.map(|atom| atom.shown.as_str()).collect()
    };
    let mut left = if is_before {
        shown(before).graphemes(true).next_back()?.len()
    } else {
        shown(after).graphemes(true).next()?.len()
    };
    let mut atoms: Box<dyn Iterator<Item = &Atom>> = if is_before {
        Box::new(before.iter().rev().filter(is_shown))
    } else {
        Box::new(after.iter().filter(is_shown))
    };
    let mut range: Option<Range<usize>> = None;
    while left > 0 {
        let atom = atoms.next()?;
        let source = atom.source.clone()?;
        left = left.saturating_sub(atom.shown.len());
        range = Some(range.map_or(source.clone(), |range| {
            range.start.min(source.start)..range.end.max(source.end)
        }));
    }
    range
}

fn replaced(text: &str, range: &Range<usize>, new: &str) -> String {
    let before = text.get(..range.start).unwrap_or("");
    let after = text.get(range.end..).unwrap_or("");
    [before, new, after].concat()
}

/// Several edits, each to the text as the ones before it leave it.
struct Steps {
    section: Section,
    /// All of them as edits to the text at the start.
    edits: Edits,
}

impl Steps {
    fn new(section: &Section) -> Self {
        Self {
            section: Section::new(section.text.clone()),
            edits: Vec::new(),
        }
    }

    fn edit(&mut self, range: Range<usize>, text: &str) {
        self.section = Section::new(replaced(&self.section.text, &range, text));
        self.edits = combined(std::mem::take(&mut self.edits), range, text);
    }

    /// Removes the blocks that text can't join and that are selected whole. Text beside them stays
    /// apart from what's left. Returns what's still selected.
    fn remove_whole_blocks(
        &mut self,
        mut selected: Range<usize>,
        is_deleted: bool,
    ) -> Option<Range<usize>> {
        while let Some(index) = self.section.whole_block(&selected) {
            let source = self.section.whole_source(index, &selected)?;
            let is_first = source.start <= selected.start;
            let is_text = |block: &&Block| block.kind != BlockKind::Blank;
            let mut blocks = self.section.blocks.iter();
            let above = blocks
                .clone()
                .rfind(|block| block.source.end < source.start);
            let below = blocks.find(|block| source.end < block.source.start);
            let has_above = is_first && !is_deleted && above.as_ref().is_some_and(is_text);
            let has_below = below.as_ref().is_some_and(is_text);
            let line_break = self.section.line_ending_beside(index);
            let line = line_break.repeat(usize::from(has_above) + usize::from(has_below));
            let place = source.start + if has_above { line_break.len() } else { 0 };
            if is_first {
                selected.start = place;
            }
            selected.end = if source.end < selected.end {
                selected.end + line.len() - source.len()
            } else {
                place
            };
            self.edit(source, &line);
        }
        Some(selected)
    }

    /// Removes the selected text of every block but the first, if text can't join all of them.
    /// Returns what's still selected.
    fn remove_later_parts(
        &mut self,
        mut selected: Range<usize>,
        is_deleted: bool,
    ) -> Option<Range<usize>> {
        let blocks = self.section.blocks_in(&selected);
        if self
            .section
            .blocks
            .get(blocks.clone())?
            .iter()
            .all(can_join)
        {
            return Some(selected);
        }
        let first = blocks.start;
        for index in blocks.rev() {
            let section = &self.section;
            let block = section.blocks.get(index)?;
            let is_whole = section.whole_source(index, &selected).is_some();
            let can_go = can_join(block) && is_whole && (is_deleted || index > first);
            let room = inline::room(&section.text, block);
            if let Some(line) = section.without_line(index).filter(|_| can_go) {
                selected.start = selected.start.min(line.start);
                selected.end = selected.end.max(line.end) - line.len();
                self.edit(line, "");
                if index == first {
                    selected.end = selected.start;
                }
                continue;
            }
            let part = selected.start.max(room.start)..selected.end.min(room.end);
            if index == first {
                let cursor = selected.start;
                selected = if part.start < part.end {
                    part
                } else {
                    cursor..cursor
                };
            } else if part.start < part.end {
                let rest = section.replace(part, Typed::Nothing, ViewMode::Hidden, None);
                self.apply(rest.edits);
            }
        }
        Some(selected)
    }

    /// The ranges refer to the text before all of these edits.
    fn apply(&mut self, edits: Edits) {
        for (range, text) in edits.into_iter().rev() {
            self.edit(range, &text);
        }
    }

    fn finish(mut self, last: Replacement) -> Replacement {
        self.apply(last.edits);
        Replacement {
            edits: self.edits,
            ..last
        }
    }
}

/// Adds an edit to others that come before it. Its range refers to the text after them.
fn combined(edits: Edits, range: Range<usize>, text: &str) -> Edits {
    let mut before = Vec::new();
    let mut after = Vec::new();
    // What the edits up to each end of the range added and removed.
    let (mut start, mut end) = ((0, 0), (0, 0));
    let mut merged = (None, None);
    let mut shift = (0, 0);
    for (old, new) in edits {
        let new_start = old.start + shift.0 - shift.1;
        let new_end = new_start + new.len();
        shift = (shift.0 + new.len(), shift.1 + old.len());
        if new_start > range.end {
            after.push((old, new));
            continue;
        }
        if new_end < range.start {
            before.push((old, new));
            (start, end) = (shift, shift);
            continue;
        }
        if new_start <= range.start {
            let kept = new.get(..range.start - new_start).unwrap_or("");
            merged.0 = merged.0.or(Some((old.start, kept.to_string())));
        }
        if range.end <= new_end {
            let kept = new.get(range.end - new_start..).unwrap_or("");
            merged.1 = Some((old.end, kept.to_string()));
        }
        end = shift;
    }
    let (from, prefix) = merged
        .0
        .unwrap_or_else(|| (range.start + start.1 - start.0, String::new()));
    let (to, suffix) = merged
        .1
        .unwrap_or_else(|| (range.end + end.1 - end.0, String::new()));
    before.push((from..to, [prefix.as_str(), text, suffix.as_str()].concat()));
    before.extend(after);
    before
}

fn plain(range: Range<usize>, typed: Typed<'_>) -> Replacement {
    let text = typed.text();
    Replacement {
        cursor: range.start + text.len(),
        edits: vec![(range, text.into())],
        substitution: None,
        formats: None,
    }
}

/// What typing continues at a place. Only faded mode shows which side of a symbol that is.
fn stop_at(inline: &Inline, offset: usize, mode: ViewMode) -> Option<Stop> {
    if mode == ViewMode::Faded {
        return inline.stop_at(offset);
    }
    let index = inline.index_at(offset);
    let link = |index: usize| inline.atoms.get(index).and_then(|atom| atom.link);
    let before = index.checked_sub(1).and_then(link);
    Some(Stop {
        offset,
        formats: inline.formats_before(index),
        link: before.filter(|_| before == link(index)),
    })
}

/// Whether two atoms look the same. Text and raw HTML do, and so do spaces with any formatting.
fn is_same_atom(
    wanted: &Inline,
    wanted_index: usize,
    actual: &Inline,
    actual_index: usize,
) -> bool {
    let (Some(wanted_atom), Some(atom)) = (
        wanted.atoms.get(wanted_index),
        actual.atoms.get(actual_index),
    ) else {
        return false;
    };
    let is_kind = |kind| (wanted_atom.kind == kind) == (atom.kind == kind);
    let is_same_break = wanted_atom.kind != AtomKind::LineBreak
        || atom.kind != AtomKind::LineBreak
        || wanted_atom.text == atom.text
        || wanted_atom.is_code();
    let link = |inline: &Inline, atom: &Atom| {
        let link = inline.links.get(atom.link?)?;
        let address = (!link.is_address).then(|| link.link.clone());
        Some((link.is_address, address))
    };
    wanted_atom.shown == atom.shown
        && is_kind(AtomKind::Object)
        && is_kind(AtomKind::Fixed)
        && is_same_break
        && (wanted_atom.is_space()
            || atom.formats == wanted_atom.formats
                && (wanted_atom.literal.is_none() || atom.literal.is_some())
                && link(wanted, wanted_atom) == link(actual, atom))
}

fn can_escape(atom: &Atom) -> bool {
    atom.kind == AtomKind::Text
        && atom.literal.is_none()
        && !atom.is_code()
        && atom.text == atom.shown
        && matches!(atom.text.as_bytes(), [character] if character.is_ascii_punctuation())
}

fn can_join(block: &Block) -> bool {
    block.holds_formatting() && !is_cell(block)
}

fn is_cell(block: &Block) -> bool {
    matches!(block.kind, BlockKind::TableCell { .. })
}

fn is_same_block((old, new): (&Block, &Block)) -> bool {
    is_same_kind(old, new)
        && old.spans.len() == new.spans.len()
        && old.spans.iter().zip(&new.spans).all(|(old, new)| {
            old.source.len() == new.source.len()
                && old.shown == new.shown
                && old.kind == new.kind
                && old.formats == new.formats
        })
}

/// Whether a block is in some of the same quotes, list items and so on as another, and no others.
fn starts_with_containers(old: &Block, new: &Block) -> bool {
    let old = old.containers.iter().map(|container| &container.kind);
    let new = new.containers.iter().map(|container| &container.kind);
    new.len() <= old.len() && old.zip(new).all(|(old, new)| old == new)
}

fn is_same_kind(old: &Block, new: &Block) -> bool {
    old.kind == new.kind
        && old.containers.len() == new.containers.len()
        && old
            .containers
            .iter()
            .zip(&new.containers)
            .all(|(old, new)| old.kind == new.kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_edits_do_the_same_as_each_in_turn() {
        let mut rng = fastrand::Rng::with_seed(1);
        for _ in 0..2000 {
            let start: String = (b'a'..=b'j').map(char::from).collect();
            let mut expected = start.clone();
            let mut edits = Edits::new();
            for new in ["", "1", "22", "", "3"] {
                let from = rng.usize(0..=expected.len());
                let range = from..rng.usize(from..=expected.len());
                expected = replaced(&expected, &range, new);
                edits = combined(edits, range, new);
            }
            let mut actual = start;
            for (range, new) in edits.iter().rev() {
                actual = replaced(&actual, range, new);
            }
            assert_eq!(actual, expected, "{edits:?}");
            let ends = edits.iter().map(|(range, _)| range.end);
            let starts = edits.iter().skip(1).map(|(range, _)| range.start);
            assert!(
                ends.zip(starts).all(|(end, start)| end <= start),
                "{edits:?}"
            );
        }
    }
}
