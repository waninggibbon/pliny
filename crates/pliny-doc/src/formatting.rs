use std::{collections::BTreeSet, ops::Range};

use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    ContainerKind, ViewMode,
    inline::{Atom, AtomKind, Inline, Stop},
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
        let mut inline = Inline::new(&self.text, self.blocks.get(blocks.clone())?)?;
        inline.is_in_table |= self.table_above(blocks.start).is_some();
        Some(inline)
    }

    /// The end of a table right above a block. Text typed in the block becomes a row of it.
    fn table_above(&self, block: usize) -> Option<&Block> {
        let above = self.blocks.get(block.checked_sub(1)?)?;
        let mut containers = above.containers.iter();
        let is_in_table = containers.any(|container| container.kind == ContainerKind::Table);
        is_in_table.then_some(above)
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

    /// The source of the character before or after a place, as the writer sees it in hidden mode.
    ///
    /// Returns `None` in code and other blocks without formatting, and at the start of a block
    /// that has symbols there, such as a list item. At the edge of a table cell there is nothing
    /// to delete.
    pub fn character_beside(&self, offset: usize, is_before: bool) -> Option<Range<usize>> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        if !block.holds_formatting() {
            return None;
        }
        let inline = self.inline(&(index..index + 1))?;
        let (before, after) = inline.atoms.split_at_checked(inline.index_at(offset))?;
        let previous = index
            .checked_sub(1)
            .and_then(|index| self.blocks.get(index));
        let next = self.blocks.get(index + 1);
        let is_at_edge = if is_before {
            before.is_empty()
        } else {
            after.is_empty()
        };
        let beside = if is_before { previous } else { next };
        if is_at_edge && (is_cell(block) || beside.is_some_and(is_cell)) {
            return Some(offset..offset);
        }
        if is_before && before.is_empty() {
            let start = block.source.start;
            return (block.content.start == start)
                .then_some(previous.map_or(start, |block| block.source.end)..start);
        }
        if !is_before && after.is_empty() {
            let end = block.source.end;
            return Some(end..next.map_or(end, |block| block.source.start));
        }
        let shown =
            |atoms: &[Atom]| -> String { atoms.iter().map(|atom| atom.shown.as_str()).collect() };
        let mut left = if is_before {
            shown(before).graphemes(true).next_back()?.len()
        } else {
            shown(after).graphemes(true).next()?.len()
        };
        let mut atoms: Box<dyn Iterator<Item = &Atom>> = if is_before {
            Box::new(before.iter().rev())
        } else {
            Box::new(after.iter())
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
        let mut replacement = self.find_replacement(range, typed, mode, formats);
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
            let removed = self.text.get(range.clone()).unwrap_or("");
            let removes_only_spaces =
                matches!(typed, Typed::Nothing) && removed.chars().all(char::is_whitespace);
            return Replacement {
                formats: formats.filter(|_| range.is_empty() || removes_only_spaces),
                ..plain(range, typed)
            };
        }
        self.break_outside(&range, typed, mode, formats)
            .or_else(|| self.replace_formatted(&range, typed, mode, formats))
            .unwrap_or_else(|| self.replace_plainly(range, typed, mode, formats))
    }

    /// Puts a line break at the start or end of a block outside the block's own symbols, so that a
    /// heading, list item or table stays whole.
    fn break_outside(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        if !matches!(typed, Typed::LineBreak(_)) || mode == ViewMode::Faded {
            return None;
        }
        let index = self.block_at(range.start);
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
        if inline.atoms.is_empty() && !is_cell(block) {
            return None;
        }
        let place = inline.index_at(range.start);
        let is_first = place == 0 && block.source.start < block.content.start;
        let is_last = place == inline.atoms.len() && block.content.end < block.source.end;
        let before = is_first.then_some((block.source.start, index));
        let after = is_last.then_some((block.source.end, index + 1));
        let mut places = before.into_iter().chain(after);
        let place = places
            .find(|(place, blocks)| self.only_adds_blank(typed, *place, *blocks))?
            .0;
        Some(Replacement {
            formats: Some(formats.unwrap_or_else(|| self.formats_at(range.start, mode))),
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
        let range = match mode {
            ViewMode::Hidden => self.on_screen(range),
            ViewMode::Faded => range,
        };
        Replacement {
            formats: Some(formats),
            ..plain(range, typed)
        }
    }

    /// What replaces some text, now or in the next key press, is formatted like it. Spaces don't
    /// count, because markdown can't always say what formatting they have.
    fn formats_replaced(&self, range: &Range<usize>) -> Option<Formats> {
        let blocks = self.block_at(range.start)..self.block_at(range.end) + 1;
        let inline = self.inline(&blocks)?;
        let replaced = inline.index_at(range.start)..inline.index_at(range.end);
        let mut atoms = inline.atoms.get(replaced)?.iter();
        atoms.find(|atom| !atom.is_space()).map(|atom| atom.formats)
    }

    /// Moves a cursor out of the symbols around code, frontmatter and so on. The line under a
    /// table's headings has no other place to go.
    fn on_screen(&self, range: Range<usize>) -> Range<usize> {
        let index = self.block_at(range.start);
        let block = self.blocks.get(index);
        let is_table_rule = block.is_some_and(|block| block.kind == BlockKind::TableRule);
        let place = || {
            let block = self.blocks.get(index)?;
            let inline = self.inline(&(index..index + 1))?;
            let before = inline.index_at(range.start).checked_sub(1);
            Some(match before {
                Some(before) => inline.source_of(before)?.end,
                None => block.content.start,
            })
        };
        match place() {
            Some(place) if range.is_empty() && !is_table_rule => place..place,
            _ => range,
        }
    }

    /// The blocks that a range is in, or `None` if some of them don't hold formatting or can't be
    /// joined.
    fn region(&self, range: &Range<usize>) -> Option<Range<usize>> {
        let region = self.block_at(range.start)..self.block_at(range.end) + 1;
        let blocks = self.blocks.get(region.clone())?;
        let is_whole_section = *range == (0..self.text.len());
        let can_join = !is_whole_section && !blocks.iter().any(is_cell);
        let can_change =
            blocks.iter().all(Block::holds_formatting) && (blocks.len() == 1 || can_join);
        can_change.then_some(region)
    }

    /// Adds the blocks on either side of a region, which the text in it can join.
    fn with_blocks_beside(&self, region: &Range<usize>) -> Range<usize> {
        let can_join = |index: usize| {
            let block = self.blocks.get(index);
            block.is_some_and(|block| block.holds_formatting() && !is_cell(block))
        };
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
        let region = self.region(range)?;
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
        let removed = draft.index_at(range.start)..draft.index_at(range.end);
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
        if self.is_one_line(self.block_at(range.start)) {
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
        loop {
            let written = rewrite.write(&gaps, &escaped);
            let misread = match self.attempt(rewrite, &wanted, written, false) {
                Ok(attempt) => return Some((attempt, loss)),
                Err(misread) => misread,
            };
            let count = escaped.len();
            escaped.extend(misread);
            while escaped.len() == count {
                escaped.extend(wider.next()?.filter(can_escape));
            }
        }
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
                        !is_text && span.source.start == place.start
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
            let mut allowed = old.iter().chain(self.table_above(region.start));
            allowed.any(|old| starts_with_containers(old, new))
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
            .skip(self.block_at(range.start))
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
            if index == self.block_at(range.start) {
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
