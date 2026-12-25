use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    ViewMode,
    inline::{Atom, AtomKind, Inline, Placement, Written},
    markdown::{self, Block, BlockKind, Format, Formats, RunKind, Shown, Span},
};

/// Escaping one character can let another one pair up, so it can take a few rounds.
const MOST_ESCAPES: usize = 4;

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

/// A change that has been parsed but not made.
struct Attempt {
    wanted: Inline,
    written: Written,
    section: Section,
    /// Where the parser found each atom, if everything is as wanted. Of two equal characters
    /// side by side, it can take the other one as the symbol.
    found: Option<Vec<Range<usize>>>,
}

impl Attempt {
    fn edits(&self, draft: &str) -> Edits {
        self.wanted.edits(draft, &self.written)
    }

    fn is_right(&self) -> bool {
        self.found.is_some()
    }

    fn atom(&self, index: usize) -> Option<Range<usize>> {
        if let Some(found) = &self.found {
            return found.get(index).cloned();
        }
        self.written_atom(index)
    }

    fn written_atom(&self, index: usize) -> Option<Range<usize>> {
        let atom = self.written.atoms.get(index)?;
        let start = self.wanted.source.start;
        Some(start + atom.start..start + atom.end)
    }

    /// Plain characters that the parser would read as symbols.
    fn hidden_atoms(&self) -> Vec<usize> {
        let is_hidden = |(index, atom): &(usize, &Atom)| {
            let shows = |span: &Span| span.shown == Shown::Text && span.kind == RunKind::Prose;
            let Some(place) = self.atom(*index) else {
                return false;
            };
            // The parser reads a code's own characters as they are.
            atom.kind == AtomKind::Text
                && atom.text == atom.shown
                && !atom.is_space()
                && !atom.formats.contains(Format::Code)
                && !self.section.span_at(place.start).is_some_and(shows)
        };
        let atoms = self.wanted.atoms.iter().enumerate();
        atoms.filter(is_hidden).map(|(index, _)| index).collect()
    }

    /// Whether symbols that should format something are on screen instead.
    fn shows_symbols(&self) -> bool {
        self.written
            .symbols
            .iter()
            .cloned()
            .flatten()
            .any(|offset| {
                let offset = self.wanted.source.start + offset;
                self.section
                    .span_at(offset)
                    .is_some_and(|span| matches!(span.shown, Shown::Text | Shown::Replaced(_)))
            })
    }

    /// The same change with a backslash before each character that would be read as a symbol.
    ///
    /// If there are none, a character near the change can still keep the symbols beside it from
    /// working.
    fn escaped(&self, near: &Range<usize>) -> Option<Inline> {
        let mut wanted = self.wanted.clone();
        let mut has_changed = false;
        let mut escaped = self.hidden_atoms();
        if escaped.is_empty() {
            let is_like_symbol = |index: &usize| {
                let atom = self.wanted.atoms.get(*index);
                atom.is_some_and(|atom| {
                    atom.kind == AtomKind::Text
                        && !atom.formats.contains(Format::Code)
                        && matches!(atom.text.as_str(), "*" | "_" | "~" | "`")
                })
            };
            escaped = near.clone().filter(is_like_symbol).collect();
        }
        for index in escaped {
            for atom in wanted.atoms_mut(&(index..index + 1)) {
                if atom.text.len() == 1 && atom.text.bytes().all(|byte| byte.is_ascii_punctuation())
                {
                    atom.set_text(format!("\\{}", atom.text));
                    has_changed = true;
                }
            }
        }
        has_changed.then_some(wanted)
    }
}

impl Section {
    pub fn new(text: String) -> Self {
        let blocks = markdown::parse(&text);
        Self { text, blocks }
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

    fn is_inside_symbol(&self, offset: usize) -> bool {
        self.span_at(offset).is_some_and(|span| {
            let is_shown = matches!(span.shown, Shown::Text | Shown::Replaced(_));
            !is_shown && span.source.start < offset
        })
    }

    fn inline(&self, blocks: &Range<usize>) -> Option<Inline> {
        Inline::new(&self.text, self.blocks.get(blocks.clone())?)
    }

    /// What to type with at a place, going by the text around it.
    pub fn formats_at(&self, offset: usize, mode: ViewMode) -> Formats {
        let index = markdown::block_at(&self.blocks, offset);
        match self.inline(&(index..index + 1)) {
            Some(inline) => formats_at(&inline, offset, mode),
            None => Formats::default(),
        }
    }

    pub fn can_format_at(&self, offset: usize) -> bool {
        self.blocks
            .get(markdown::block_at(&self.blocks, offset))
            .is_some_and(Block::holds_formatting)
    }

    /// The source of the character before or after a place, as the writer sees it in hidden mode.
    ///
    /// Returns `None` in code and other blocks without formatting, and at the start of a block
    /// that has symbols there, such as a list item. At the edge of a table cell there is nothing
    /// to delete.
    pub fn character_beside(&self, offset: usize, is_before: bool) -> Option<Range<usize>> {
        let index = markdown::block_at(&self.blocks, offset);
        let block = self.blocks.get(index)?;
        if !block.holds_formatting() {
            return None;
        }
        let inline = self.inline(&(index..index + 1))?;
        let cursor = inline.index_at(offset);
        let (before, after) = inline.atoms.split_at_checked(cursor)?;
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
        let is_cell = |block: &Block| matches!(block.kind, BlockKind::TableCell { .. });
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
        let is_space = typed.text().chars().all(char::is_whitespace);
        // The symbols are on screen in faded mode, so the writer edits them like other text.
        let is_literal = mode == ViewMode::Faded
            && (!range.is_empty()
                || !matches!(typed, Typed::Text(_))
                || self.is_inside_symbol(range.start)
                || formats.is_none() && !is_space);
        if is_literal {
            let removed = self.text.get(range.clone()).unwrap_or("");
            let removes_only_spaces =
                matches!(typed, Typed::Nothing) && removed.chars().all(char::is_whitespace);
            return Replacement {
                formats: formats.filter(|_| range.is_empty() || removes_only_spaces),
                ..plain(range, typed)
            };
        }
        self.replace_formatted(&range, typed, mode, formats)
            .unwrap_or_else(|| self.replace_plainly(range, typed, mode, formats))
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
        let blocks = markdown::block_at(&self.blocks, range.start)
            ..markdown::block_at(&self.blocks, range.end) + 1;
        let inline = self.inline(&blocks)?;
        let replaced = inline.index_at(range.start)..inline.index_at(range.end);
        let mut atoms = inline.atoms.get(replaced)?.iter();
        atoms.find(|atom| !atom.is_space()).map(|atom| atom.formats)
    }

    /// Moves a cursor out of the symbols around code, frontmatter and so on. The line under a
    /// table's headings has no other place to go.
    fn on_screen(&self, range: Range<usize>) -> Range<usize> {
        let index = markdown::block_at(&self.blocks, range.start);
        let block = self.blocks.get(index);
        let is_table_rule = block.is_some_and(|block| block.kind == BlockKind::TableRule);
        let place = || {
            let block = self.blocks.get(index)?;
            let inline = self.inline(&(index..index + 1))?;
            let before = inline.index_at(range.start).checked_sub(1);
            Some(match before.and_then(|before| inline.atoms.get(before)) {
                Some(atom) => atom.source.as_ref()?.end,
                None => block.content.start,
            })
        };
        match place() {
            Some(place) if range.is_empty() && !is_table_rule => place..place,
            _ => range,
        }
    }

    fn replace_formatted(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let is_space = typed.text().chars().all(char::is_whitespace);
        let first = markdown::block_at(&self.blocks, range.start);
        let last = markdown::block_at(&self.blocks, range.end);
        let holds_formatting = |region: Range<usize>| {
            let blocks = self.blocks.get(region)?;
            Some(blocks.iter().all(Block::holds_formatting))
        };
        let mut region = first..last + 1;
        let was_blank = self.blocks.get(first)?.kind == BlockKind::Blank && first == last;
        // Text on a blank line can join the paragraph above or below it.
        if was_blank && matches!(typed, Typed::Text(_)) {
            if first > 0 && holds_formatting(first - 1..first)? {
                region.start -= 1;
            }
            if holds_formatting(region.end..region.end + 1) == Some(true) {
                region.end += 1;
            }
        }
        let is_whole_section = *range == (0..self.text.len()) && first != last;
        let is_cell = |block: &Block| matches!(block.kind, BlockKind::TableCell { .. });
        let joins_cells = first != last && self.blocks.get(first..last + 1)?.iter().any(is_cell);
        // Such as the line under a heading.
        let has_symbols_at_end = |block: &Block| block.content.end < block.source.end;
        let joins_symbols = self.blocks.get(first..last)?.iter().any(has_symbols_at_end);
        if !holds_formatting(region.clone())? || is_whole_section || joins_symbols || joins_cells {
            return None;
        }

        let mut wanted = self.inline(&region)?;
        let removed = wanted.index_at(range.start)..wanted.index_at(range.end);
        let formats = self
            .formats_replaced(range)
            .or(formats)
            .unwrap_or_else(|| formats_at(&wanted, range.start, mode));
        let surrounding = match mode {
            ViewMode::Hidden => wanted.nodes_for(removed.start, (!is_space).then_some(formats)),
            ViewMode::Faded => vec![wanted.nodes_around(range.start)],
        };
        let atoms: Vec<Atom> = match typed {
            Typed::Nothing => Vec::new(),
            Typed::Text(text) => text
                .chars()
                .map(|character| Atom::new(AtomKind::Text, character.into(), formats))
                .collect(),
            Typed::LineBreak(text) => vec![Atom::new(
                AtomKind::LineBreak,
                text.into(),
                formats.without(Format::Code),
            )],
        };
        let is_blank = |atoms: &[Atom]| atoms.iter().all(Atom::is_space);
        let removes_break = wanted
            .atoms
            .get(removed.clone())?
            .iter()
            .any(|atom| atom.kind != AtomKind::Text && atom.shown == "\n");
        let unchanged = wanted.clone();
        let mut near = removed.start..removed.start + atoms.len();
        let is_text = !is_blank(&atoms);
        if is_text {
            near.start = continue_through_spaces(&mut wanted, near.start, formats);
        }
        // A backslash hides itself and shows the symbol after it, which nobody types it for when
        // the symbol is already there.
        let is_syntax = |as_typed: &Attempt| {
            matches!(typed, Typed::Text(text) if text != "\\")
                && range.is_empty()
                && !as_typed.shows_symbols()
                && !as_typed.hidden_atoms().is_empty()
                && matches!(as_typed.edits(&self.text).as_slice(), [(_, text)] if text == typed.text())
        };
        let choices: Vec<Inline> = surrounding
            .iter()
            .map(|surrounding| {
                let mut wanted = wanted.clone();
                wanted.replace(removed.clone(), atoms.clone(), surrounding);
                wanted
            })
            .collect();
        let wanted = choices.first()?;
        let keeps_blocks = !matches!(typed, Typed::LineBreak(_))
            && !removes_break
            && !was_blank
            && !is_blank(&wanted.atoms);
        let as_typed = choices.iter().enumerate().find_map(|(index, choice)| {
            let attempt = self.attempt(&region, choice.clone(), keeps_blocks);
            (attempt.is_right() || index == 0 && is_syntax(&attempt)).then_some(attempt)
        });
        let as_typed = match as_typed {
            Some(as_typed) => as_typed,
            None => {
                let mut placed = wanted.clone();
                placed.place_symbols(&near, Placement::all().next()?)?;
                self.attempt(&region, placed, keeps_blocks)
            }
        };
        // Text that can't have the formats wanted takes those of a place where it leaves the text
        // around it alone.
        let with_other_formats = || {
            let places = unchanged.nodes_for(removed.start, None);
            places.iter().find_map(|nodes| {
                let mut wanted = unchanged.clone();
                let mut atoms = atoms.clone();
                for atom in &mut atoms {
                    atom.formats = unchanged.formats_in(nodes);
                }
                wanted.replace(removed.clone(), atoms, nodes);
                let attempt = self.attempt(&region, wanted, keeps_blocks);
                attempt.is_right().then_some(attempt)
            })
        };
        let is_syntax = is_syntax(&as_typed);
        if is_syntax && mode == ViewMode::Faded {
            return None;
        }
        if !as_typed.is_right() && !is_syntax {
            return self
                .find_near_miss(&region, wanted, &near, keeps_blocks, typed)
                .or_else(with_other_formats)
                .map(|attempt| attempt.into_replacement(&self.text, &near, mode, formats));
        }
        let cursor = as_typed.cursor(&near, mode);
        if mode == ViewMode::Hidden
            && is_syntax
            && let Some((edits, typed_cursor, substitution)) =
                self.substitution(&region, &as_typed, cursor)
        {
            // The symbols just typed end the formatting, so what comes next is outside it.
            let outside = as_typed.section.formats_at(cursor, ViewMode::Faded);
            return Some(Replacement {
                edits,
                cursor: typed_cursor,
                substitution: Some((substitution, cursor)),
                formats: Some(outside),
            });
        }
        Some(as_typed.into_replacement(&self.text, &near, mode, formats))
    }

    /// Tries every way to write the change, and then gives up some of the formatting next to it.
    fn find_near_miss(
        &self,
        region: &Range<usize>,
        wanted: &Inline,
        near: &Range<usize>,
        keeps_blocks: bool,
        typed: Typed<'_>,
    ) -> Option<Attempt> {
        if let Some(attempt) = self.find(region, wanted, near, keeps_blocks) {
            return Some(attempt);
        }
        if matches!(typed, Typed::LineBreak(_)) {
            let mut wanted = wanted.clone();
            wanted.split_at(near);
            let attempt = self.find(region, &wanted, near, keeps_blocks);
            if attempt.is_some() {
                return attempt;
            }
        }
        for (at_start, at_end) in [(false, true), (true, false), (true, true)] {
            let mut wanted = wanted.clone();
            wanted.drop_format_from_punctuation(near, at_start, at_end);
            let attempt = self.find(region, &wanted, near, keeps_blocks);
            if attempt.is_some() {
                return attempt;
            }
        }
        None
    }

    /// The first way to write a change that the parser reads as intended.
    fn find(
        &self,
        region: &Range<usize>,
        wanted: &Inline,
        near: &Range<usize>,
        keeps_blocks: bool,
    ) -> Option<Attempt> {
        let mut attempts: Vec<Attempt> = Vec::new();
        for placement in Placement::all() {
            let mut wanted = wanted.clone();
            if wanted.place_symbols(near, placement).is_none() {
                continue;
            }
            let attempt = self.attempt(region, wanted, keeps_blocks);
            if attempt.is_right() {
                return Some(attempt);
            }
            let is_new = attempts
                .iter()
                .all(|other| other.written.text != attempt.written.text);
            if is_new {
                attempts.push(attempt);
            }
        }
        attempts.into_iter().find_map(|mut attempt| {
            for _ in 0..MOST_ESCAPES {
                attempt = self.attempt(region, attempt.escaped(near)?, keeps_blocks);
                if attempt.is_right() {
                    return Some(attempt);
                }
            }
            None
        })
    }

    /// Writes a change to a copy, parses it, and compares what it shows with what it should.
    fn attempt(&self, region: &Range<usize>, wanted: Inline, keeps_blocks: bool) -> Attempt {
        let written = wanted.write();
        let part = |range: Range<usize>| self.text.get(range).unwrap_or("");
        let text = [
            part(0..wanted.source.start),
            &written.text,
            part(wanted.source.end..self.text.len()),
        ]
        .concat();
        let section = Self::new(text);
        let found = self.find_atoms(region, &wanted, &section, keeps_blocks);
        Attempt {
            wanted,
            written,
            section,
            found,
        }
    }

    /// Where each atom is after a change. Returns `None` if anything isn't as wanted.
    fn find_atoms(
        &self,
        region: &Range<usize>,
        wanted: &Inline,
        after: &Self,
        keeps_blocks: bool,
    ) -> Option<Vec<Range<usize>>> {
        let blocks_after = self.blocks.len().checked_sub(region.end)?;
        let end = after.blocks.len().checked_sub(blocks_after)?;
        let changed = after.blocks.get(region.start..end)?;
        let all_same = |old: &[Block], new: &[Block]| {
            old.iter().zip(new).all(|(old, new)| {
                is_same_kind(old, new)
                    && old.spans.len() == new.spans.len()
                    && old.spans.iter().zip(&new.spans).all(|(old, new)| {
                        old.source.len() == new.source.len()
                            && old.shown == new.shown
                            && old.kind == new.kind
                            && old.formats == new.formats
                    })
            })
        };
        if !all_same(
            self.blocks.get(..region.start)?,
            after.blocks.get(..region.start)?,
        ) || !all_same(self.blocks.get(region.end..)?, after.blocks.get(end..)?)
        {
            return None;
        }
        let old = self.blocks.get(region.clone())?;
        if keeps_blocks
            && !(old.len() == changed.len()
                && old
                    .iter()
                    .zip(changed)
                    .all(|(old, new)| is_same_kind(old, new)))
        {
            return None;
        }
        let actual = Inline::new(&after.text, changed)?;
        let is_same = |index: usize| {
            let (Some(wanted_atom), Some(atom)) =
                (wanted.atoms.get(index), actual.atoms.get(index))
            else {
                return false;
            };
            let is_literal = |atom: &Atom| atom.kind == AtomKind::Literal;
            let is_line_break = |atom: &Atom| atom.kind == AtomKind::LineBreak;
            let is_same_line_break = !is_line_break(wanted_atom)
                || !is_line_break(atom)
                || wanted_atom.text == atom.text;
            wanted_atom.shown == atom.shown
                && is_same_line_break
                && (wanted_atom.is_space()
                    || atom.formats == wanted_atom.formats
                        && is_literal(atom) == is_literal(wanted_atom)
                        && actual.link_of(index) == wanted.link_of(index))
        };
        if wanted.atoms.len() != actual.atoms.len() || !(0..wanted.atoms.len()).all(is_same) {
            return None;
        }
        actual.atoms.into_iter().map(|atom| atom.source).collect()
    }

    /// Splits typing that finishes some formatting into two changes. The first has the symbols as
    /// text, which is what undo goes back to, and the second turns them into formatting.
    fn substitution(
        &self,
        region: &Range<usize>,
        finished: &Attempt,
        cursor: usize,
    ) -> Option<(Edits, usize, Edits)> {
        let edits = finished.edits(&self.text);
        let [(place, typed)] = edits.as_slice() else {
            return None;
        };
        let after = &finished.section;
        let (old, new) = (
            self.blocks.get(region.clone())?,
            after.blocks.get(region.clone())?,
        );
        if !place.is_empty() || !old.iter().zip(new).all(|(old, new)| is_same_kind(old, new)) {
            return None;
        }
        let as_text = after
            .inline(region)?
            .with_symbols_as_text(&after.text, cursor)?;
        let is_symbol = |atom: &Atom| atom.source.is_none();
        let first = as_text.atoms.iter().position(is_symbol)?;
        let last = as_text.atoms.iter().rposition(is_symbol)?;
        // The first of the two stars that end `**word**` already makes `*word*` italic.
        let is_half_done = [first.checked_sub(1), last.checked_add(1)]
            .into_iter()
            .filter_map(|index| as_text.atoms.get(index?))
            .any(|atom| atom.text == *typed);
        if is_half_done {
            return None;
        }
        let mut attempt = after.attempt(region, as_text, true);
        for _ in 0..MOST_ESCAPES {
            if attempt.is_right() {
                break;
            }
            attempt = after.attempt(region, attempt.escaped(&(first..last + 1))?, true);
        }
        if !attempt.is_right() {
            return None;
        }

        let atoms = attempt.wanted.atoms.iter();
        let escapes: Vec<usize> = atoms
            .filter(|atom| is_symbol(atom) && atom.text != atom.shown)
            .map(|atom| atom.screen_start)
            .collect();
        let typed_range = place.start..place.start + typed.len();
        let escape = |offset: usize| (offset..offset, String::from("\\"));
        let before = escapes.iter().filter(|offset| **offset < typed_range.start);
        let later = escapes.iter().filter(|offset| **offset >= typed_range.end);
        let mut text = String::new();
        for (offset, character) in typed.char_indices() {
            if escapes.contains(&(place.start + offset)) {
                text.push('\\');
            }
            text.push(character);
        }
        let as_typed: Edits = before
            .map(|offset| escape(*offset))
            .chain([(place.clone(), text)])
            .chain(later.map(|offset| escape(offset - typed.len())))
            .collect();
        let unescape = escapes.iter().enumerate().map(|(count, offset)| {
            let start = offset + count;
            (start..start + 1, String::new())
        });
        let escapes_before = escapes.iter().filter(|offset| **offset < cursor).count();
        Some((as_typed, cursor + escapes_before, unescape.collect()))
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
            .skip(markdown::block_at(&self.blocks, range.start))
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
        for (index, inline, atoms) in self.formatted_blocks(range) {
            let block = self.blocks.get(index)?;
            let has_text = inline
                .atoms
                .get(atoms.clone())?
                .iter()
                .any(|atom| atom.counts_for(format));
            if !has_text {
                continue;
            }
            let mut wanted = inline;
            wanted.set_format(atoms.clone(), format, is_on);
            let attempt = self.find(&(index..index + 1), &wanted, &atoms, true)?;
            let (removed, added) = length(&edits);
            let moved = |offset: usize| (offset + added).saturating_sub(removed);
            if block.source.start <= range.start {
                start = moved(attempt.atom(atoms.start)?.start);
            }
            if range.end <= block.source.end {
                end = Some(moved(attempt.atom(atoms.end.checked_sub(1)?)?.end));
            }
            edits.extend(attempt.edits(&self.text));
        }
        let (removed, added) = length(&edits);
        let end = end.unwrap_or((range.end + added).saturating_sub(removed));
        Some((edits, start..end))
    }
}

impl Attempt {
    fn cursor(&self, typed: &Range<usize>, mode: ViewMode) -> usize {
        let atom = |last| match mode {
            ViewMode::Hidden => self.atom(last),
            ViewMode::Faded => self.written_atom(last),
        };
        typed
            .end
            .checked_sub(1)
            .and_then(atom)
            .map_or(self.wanted.source.start, |atom| atom.end)
    }

    fn into_replacement(
        self,
        draft: &str,
        typed: &Range<usize>,
        mode: ViewMode,
        formats: Formats,
    ) -> Replacement {
        Replacement {
            edits: self.edits(draft),
            cursor: self.cursor(typed, mode),
            substitution: None,
            formats: Some(formats),
        }
    }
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

fn formats_at(inline: &Inline, offset: usize, mode: ViewMode) -> Formats {
    if mode == ViewMode::Faded {
        return inline.formats_in(&inline.nodes_around(offset));
    }
    let index = inline.index_at(offset);
    let before = index.checked_sub(1);
    let is_in_code = before.is_some_and(|before| inline.is_in_same_code(before, index));
    let atom = inline.atoms.get(before.unwrap_or(index));
    let formats = atom.map_or(Formats::default(), |atom| atom.formats);
    if is_in_code {
        formats
    } else {
        formats.without(Format::Code)
    }
}

/// Spaces typed at the end of bold text are outside it until a letter follows them.
///
/// Returns the first atom that changed.
fn continue_through_spaces(wanted: &mut Inline, start: usize, formats: Formats) -> usize {
    let before = wanted.atoms.get(..start).unwrap_or(&[]);
    let spaces = before
        .iter()
        .rev()
        .take_while(|atom| atom.is_space() && atom.kind != AtomKind::BlockBreak)
        .count();
    let spaces = start - spaces..start;
    let last = spaces
        .start
        .checked_sub(1)
        .and_then(|last| before.get(last));
    let last_formats = last.map_or(Formats::default(), |last| last.formats);
    let mut changed = start;
    for format in [Format::Bold, Format::Italic, Format::Strikethrough] {
        if formats.contains(format) && last_formats.contains(format) {
            wanted.set_format(spaces.clone(), format, true);
            changed = spaces.start;
        }
    }
    changed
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
