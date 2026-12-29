use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    ops::{Deref, Range},
    rc::Rc,
    sync::Arc,
};

use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    Change, Container, ContainerKind, Link, ViewMode,
    blocks::{
        Fence, Frame, Layout, Plan, Symbols, can_join, footnotes, has_marker, is_cell, is_cut,
        starts_in, table_in,
    },
    document::EmptyLine,
    inline::{self, Atom, AtomKind, Inline, InlineLink, Stop},
    markdown::{self, Block, BlockKind, Format, Formats, NodeKind, RunKind, Shown, Span},
    parsed::Parsed,
    pasting::Pasted,
    symbols::{self, Loss},
};

/// Edits to one section. The ranges refer to the text before all of them.
pub(crate) type Edits = Vec<(Range<usize>, String)>;

/// What a key press or a paste puts in place of the selection.
#[derive(Clone, Copy)]
pub(crate) enum Typed<'a> {
    Nothing,
    Text(&'a str),
    LineBreak(&'a str),
    Pasted(&'a Pasted),
}

impl<'a> Typed<'a> {
    pub fn text(self) -> &'a str {
        match self {
            Self::Nothing => "",
            Self::Text(text) | Self::LineBreak(text) => text,
            Self::Pasted(pasted) => &pasted.text,
        }
    }

    /// The same without the symbols of what's pasted.
    fn shown(self) -> String {
        match self {
            Self::Pasted(pasted) => pasted.shown(),
            _ => self.text().into(),
        }
    }

    fn is_text(self) -> bool {
        matches!(self, Self::Text(_) | Self::Pasted(_))
    }

    pub fn is_blank(self) -> bool {
        markdown::is_blank(self.text())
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

/// One section as a command reads it.
pub(crate) struct Section {
    parsed: Arc<Parsed>,
    /// Whether the selection goes on in another section.
    pub is_selected_beyond: bool,
    /// The empty line that the cursor is on.
    pub line: EmptyLine,
    /// What an edit has tried so far. Many ways to write one come to the same markdown.
    tried: RefCell<HashMap<Edits, Rc<Self>>>,
    placed: RefCell<symbols::Found>,
}

/// A way to write the blocks that an edit touches.
#[derive(Clone)]
struct Rewrite<'a> {
    plan: &'a Plan,
    frame: &'a Frame,
    /// The part of the section that it replaces.
    source: Range<usize>,
    /// What the blocks should show, with the frame's markdown.
    wanted: Inline,
    leeway: Leeway,
    /// Set once something shows the right text but needs more leeway.
    needs_leeway: &'a Cell<bool>,
}

/// A plan with the frames that could still work for it.
struct Way<'a> {
    plan: &'a Plan,
    formats: Formats,
    frames: Vec<Frame>,
}

/// The symbols that go in around a letter typed in faded mode, and what they take the place of.
struct InSource {
    lead: String,
    tail: String,
    place: Range<usize>,
}

/// How much the blocks that change can differ from the plan.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Leeway {
    None,
    /// A line that the edit leaves without text can still have symbols on it.
    Symbols,
    /// Any blocks will do.
    Blocks,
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
    blocks: Vec<(BlockKind, Vec<ContainerKind>)>,
}

/// Blocks as a plan says.
pub(crate) struct WrittenBlocks {
    pub edits: Edits,
    /// All of the section's text.
    pub text: String,
    /// Where the text of each piece starts.
    pub starts: Vec<usize>,
    /// Where each wanted atom is.
    pub atoms: Vec<Range<usize>>,
}

impl Deref for Section {
    type Target = Parsed;

    fn deref(&self) -> &Parsed {
        &self.parsed
    }
}

impl Section {
    pub fn parsed(&self) -> &Arc<Parsed> {
        &self.parsed
    }

    pub fn new(text: String) -> Self {
        Self::of(Parsed::new(text))
    }

    pub fn of(parsed: Arc<Parsed>) -> Self {
        Self {
            parsed,
            is_selected_beyond: false,
            line: EmptyLine::Blank,
            tried: RefCell::default(),
            placed: RefCell::default(),
        }
    }

    pub fn inline(&self, blocks: &Range<usize>) -> Option<Inline> {
        Inline::new(&self.text, self.blocks.range(blocks.clone())?)
    }

    /// Whether a line break ends a block, as it does a table cell and a heading that starts with
    /// `#`.
    pub fn is_one_line(&self, block: usize) -> bool {
        self.blocks.get(block).is_some_and(|block| {
            let symbols = self.text.get(block.source.start..block.content.start);
            is_cell(block)
                || matches!(block.kind, BlockKind::Heading(_))
                    && symbols.is_some_and(|symbols| symbols.contains('#'))
        })
    }

    /// Where two table cells meet, a cursor is in the first, but a selection starts in the second.
    pub fn blocks_in(&self, range: &Range<usize>) -> Range<usize> {
        self.block_at(range.start)..self.block_at(range.end) + 1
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

    /// The character before or after a place, as the writer sees it in hidden mode. There is none
    /// past the text of a block.
    pub fn character_beside(&self, offset: usize, is_before: bool) -> Option<Range<usize>> {
        let offset = self.on_screen(offset);
        let index = self.block_at(offset);
        let inline = self.inline(&(index..index + 1))?;
        character_beside(&inline, inline.index_at(offset), is_before)
    }

    /// Takes the text at a place out of the heading, list item, quote or footnote that it starts.
    /// Returns `None` if it starts none, and no edits if that can't be done.
    pub fn leave_block(&self, offset: usize, formats: Option<Formats>) -> Option<Replacement> {
        let offset = self.on_screen(offset);
        let index = self.block_at(offset);
        self.plan_to_leave(index)?;
        let mode = ViewMode::Hidden;
        let plan = |section: &Self, range: &Range<usize>| {
            section.plan_to_leave(section.block_at(range.start))
        };
        let around = formats.unwrap_or_else(|| self.formats_at(offset, mode));
        let place = offset..offset;
        let left = self.write_plan(plan, &place, Typed::Nothing, around);
        Some(Replacement {
            formats,
            ..left.unwrap_or_else(|| Replacement {
                edits: Edits::new(),
                ..plain(place, Typed::Nothing)
            })
        })
    }

    /// Deletes the line break before or after a place where there is no character, in hidden mode.
    ///
    /// Text joins only other text. Next to a table, a scene break, code and so on, this deletes
    /// blank lines for as long as the blocks beside them don't need one, and then nothing.
    pub fn delete_beside(
        &self,
        offset: usize,
        is_before: bool,
        formats: Option<Formats>,
    ) -> Replacement {
        let offset = self.on_screen(offset);
        let index = self.block_at(offset);
        let above = if is_before {
            index.checked_sub(1)
        } else {
            Some(index)
        };
        let deletion = above.and_then(|above| self.delete_line_break(above, is_before, formats));
        let deletion = deletion.map(|deletion| match self.line {
            EmptyLine::OfItem => self.without_line_between_items(deletion, is_before),
            _ => deletion,
        });
        deletion.unwrap_or(Replacement {
            formats,
            ..plain(offset..offset, Typed::Nothing)
        })
    }

    /// Deletes the line break after a block. If the cursor has only a blank line between it and some
    /// text, that joins them.
    fn delete_line_break(
        &self,
        index: usize,
        is_before: bool,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let (above, below) = (self.blocks.get(index)?, self.blocks.get(index + 1)?);
        let is_beside_blank = is_blank(above) || is_blank(below);
        if is_cell(above)
            || is_cell(below)
            || !(can_join(above) && can_join(below) || is_beside_blank)
        {
            return None;
        }
        let delete = |above: &Block, below: &Block| {
            let range = self.with_indent_below(above.source.end..below.source.start);
            let deletion = self.replace_formatted(&range, Typed::Nothing, formats)?;
            Some(self.finished(&range, Typed::Nothing, ViewMode::Hidden, formats, deletion))
        };
        let joined = self
            .text_past_blank_line(index, is_before)
            .and_then(|other| {
                if is_before {
                    delete(other, below)
                } else {
                    delete(above, other)
                }
            });
        if let Some(joined) = joined.filter(|joined| !joined.edits.is_empty()) {
            return Some(joined);
        }
        let is_text = can_join(above) && can_join(below);
        let deletion = delete(above, below).map(|mut deletion| {
            // If the blank line has to stay, so do the spaces on it.
            if !is_text && self.with_edits(&deletion.edits).blocks.len() >= self.blocks.len() {
                deletion.edits.clear();
            }
            deletion
        })?;
        if !deletion.edits.is_empty() {
            return Some(deletion);
        }
        if !is_before && !can_join(below) {
            return Some(Replacement {
                cursor: above.source.end,
                ..deletion
            });
        }
        (!is_before || can_join(above) && !is_blank(above)).then_some(deletion)
    }

    /// The text on the other side of the only blank line beside the cursor, for a cursor in text or on
    /// an empty paragraph. `index` is the block above the line break to delete.
    fn text_past_blank_line(&self, index: usize, is_before: bool) -> Option<&Block> {
        let (line, cursor, other, behind) = if is_before {
            (index, index + 1, index.checked_sub(1), Some(index + 2))
        } else {
            (index + 1, index, Some(index + 2), index.checked_sub(1))
        };
        let block = |index: Option<usize>| self.blocks.get(index?);
        let is_line = block(Some(line)).is_some_and(is_blank);
        let at_cursor = block(Some(cursor)).filter(|block| can_join(block))?;
        let is_paragraph = !is_blank(at_cursor) || block(behind).is_none_or(is_blank);
        block(other).filter(|other| is_line && is_paragraph && can_join(other) && !is_blank(other))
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
        let range = match mode {
            ViewMode::Hidden => self.with_indent_below(range),
            ViewMode::Faded => range,
        };
        let mut replacement = self.find_replacement(range.clone(), typed, mode, formats);
        if mode == ViewMode::Faded {
            replacement.edits.extend(self.joined_indent(&range, typed));
            if let Some(held) = self.with_held_line(&range, typed, &replacement) {
                replacement = held;
            }
        }
        if let Some(without_line) = self.without_held_line(&range, typed, &replacement) {
            replacement = without_line;
        }
        self.finished(&range, typed, mode, formats, replacement)
    }

    fn finished(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
        mut replacement: Replacement,
    ) -> Replacement {
        let is_change =
            |(range, text): &(Range<usize>, String)| self.text.get(range.clone()) != Some(text);
        replacement.edits.retain(is_change);
        if matches!(typed, Typed::Nothing) {
            replacement.formats = if replacement.edits.is_empty() {
                formats
            } else {
                self.formats_after_deleting(range, mode, formats, &replacement)
            };
        }
        replacement
    }

    fn find_replacement(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Replacement {
        if mode == ViewMode::Faded {
            let place = range.start;
            // A selection past the end of the line takes the line break, and what's typed is meant
            // to join the next line.
            let is_on_line = range.end <= markdown::line_end(&self.text, place);
            let mut replacement = self.replace_in_source(range, typed, formats);
            if !typed.is_blank()
                && is_on_line
                && self.is_right_above_rest_of_item(place)
                && self.takes_in_next_line(place, &replacement)
            {
                self.end_paragraph(place, &mut replacement);
            }
            return replacement;
        }
        // The marker of a list item that starts with code goes only if the selection has that too.
        let range = if self.is_everything(&range) {
            range
        } else {
            self.on_screen(range.start)..self.on_screen(range.end)
        };
        let Some((section, place)) = self.with_rest_as_text(&range) else {
            return self.replace_on_screen(range, typed, formats);
        };
        let replacement = section.replace_on_screen(place, typed, formats);
        let after = section.with_edits(&replacement.edits);
        Replacement {
            edits: vec![smallest_edit(0, &self.text, &after.text)],
            ..replacement
        }
    }

    /// The same first edit in an empty list item without the blank line that it had above it only
    /// until it had text.
    fn without_held_line(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        replacement: &Replacement,
    ) -> Option<Replacement> {
        if !typed.is_text()
            || typed.is_blank()
            || !range.is_empty()
            || replacement.substitution.is_some()
        {
            return None;
        }
        let index = self.block_at(range.start);
        let line = self.blocks.get(self.held_line(index)?)?.source.start;
        let gone = line..self.blocks.get(index)?.source.start;
        let after = self.with_edits(&replacement.edits);
        let without_line = after.with_edits(&vec![(gone.clone(), String::new())]);
        let cursor = replacement.cursor.checked_sub(gone.len())?;
        let block =
            |section: &Self, offset| section.blocks.get(section.block_at(offset)).map(shape);
        let is_same = without_line.blocks.len() + 1 == after.blocks.len()
            && block(&without_line, cursor) == block(&after, replacement.cursor);
        let mut edits = vec![(gone.clone(), String::new())];
        if replacement
            .edits
            .iter()
            .all(|(range, _)| gone.end <= range.start)
        {
            edits.extend(replacement.edits.iter().cloned());
        } else {
            edits = vec![smallest_edit(0, &self.text, &without_line.text)];
        }
        is_same.then_some(Replacement {
            edits,
            cursor,
            substitution: None,
            formats: replacement.formats,
        })
    }

    /// The same deletion with a blank line above a nested item that it leaves without text, if
    /// markdown would read its marker as more of the text right above.
    fn with_held_line(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        replacement: &Replacement,
    ) -> Option<Replacement> {
        let index = self.block_at(range.start);
        let above = self.blocks.get(index.checked_sub(1)?)?;
        let block = self.blocks.get(index)?;
        let is_nested = block.containers.starts_with(&above.containers)
            && above.containers.last().is_some_and(is_item);
        if !matches!(typed, Typed::Nothing)
            || range.start < block.content.start
            || !is_nested
            || is_blank(above)
            || !self.has_marker_at(index)
            || self.is_empty_marker(index)
        {
            return None;
        }
        let keeps_item = |section: &Self, cursor: usize| {
            let own = section.block_at(cursor);
            let block_after = section.blocks.get(own);
            section.is_empty_marker(own)
                && block_after.is_some_and(|own| own.containers.len() == block.containers.len())
        };
        let start = block.source.start;
        let line = [
            &self.blank_line(&above.containers),
            self.line_ending_beside(index),
        ]
        .concat();
        let cursor = replacement.cursor + line.len();
        let after = self.with_edits(&replacement.edits);
        let held = after.with_edits(&vec![(start..start, line.clone())]);
        let is_held = !keeps_item(&after, replacement.cursor) && keeps_item(&held, cursor);
        is_held.then(|| Replacement {
            edits: std::iter::once((start..start, line))
                .chain(replacement.edits.iter().cloned())
                .collect(),
            cursor,
            substitution: None,
            formats: replacement.formats,
        })
    }

    /// Whether an edit in an empty first line makes one block of that and the next line.
    fn takes_in_next_line(&self, offset: usize, replacement: &Replacement) -> bool {
        let after = self.with_edits(&replacement.edits);
        let below = |section: &Self, index: usize| -> Vec<_> {
            let blocks = section.blocks.iter().skip(index + 1);
            blocks.map(shape).collect()
        };
        below(self, self.block_at(offset)) != below(&after, after.block_at(replacement.cursor))
    }

    /// Whether a place is in an empty list item with other text of that on the next line.
    fn is_right_above_rest_of_item(&self, offset: usize) -> bool {
        let index = self.block_at(offset);
        let own = self.blocks.get(index);
        let below = self.blocks.get(index + 1);
        let below = below.filter(|below| below.kind != BlockKind::Blank);
        self.line == EmptyLine::Blank
            && own.is_some_and(|own| own.content.start <= offset)
            && below.is_some_and(|below| self.is_below_empty_marker(index, &below.containers))
    }

    /// Adds a blank line below the line that a place is on.
    fn end_paragraph(&self, offset: usize, replacement: &mut Replacement) {
        let index = self.block_at(offset);
        let containers = self.blocks.get(index).map(|block| &block.containers);
        let blank = containers.map_or(String::new(), |containers| self.blank_line(containers));
        let blank = [self.line_ending_beside(index), &blank].concat();
        let end = markdown::line_end(&self.text, offset);
        match replacement.edits.last_mut() {
            Some((range, text)) if range.end == end => text.push_str(&blank),
            _ => replacement.edits.push((end..end, blank)),
        }
    }

    /// Edits the source as the writer sees it in faded mode. Only the symbols of formatting that
    /// waits for a letter go in along with it, and a space at the end of some formatting goes after
    /// the symbols there.
    fn replace_in_source(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Replacement {
        let formats = formats.filter(|_| range.is_empty());
        let as_typed = Replacement {
            formats,
            ..plain(range.clone(), typed)
        };
        if !typed.is_text() || !range.is_empty() || self.is_inside_symbol(range.start) {
            return as_typed;
        }
        let place = range.start;
        if !typed.is_blank() {
            let ways = formats.map(|formats| (formats, self.ways_to_format(place, formats)));
            let formatted = ways.and_then(|(formats, ways)| {
                let mut ways = ways.iter();
                ways.find_map(|way| self.type_in_source(place, typed, way, Some(formats)))
            });
            let text = |typed: &Replacement| self.text_with(&typed.edits);
            let formatted = formatted.filter(|formatted| text(formatted) != text(&as_typed));
            return formatted.unwrap_or(as_typed);
        }
        let ends = self.ends_of_formats(place);
        if ends.is_empty() {
            return as_typed;
        }
        let ways = std::iter::once(place).chain(ends).map(|place| InSource {
            lead: String::new(),
            tail: String::new(),
            place: place..place,
        });
        let mut written = ways.filter_map(|way| self.type_in_source(place, typed, &way, None));
        match written.next() {
            Some(written) if written.cursor != as_typed.cursor => Replacement {
                formats: formats.or(Some(self.formats_at(place, ViewMode::Faded))),
                ..written
            },
            _ => as_typed,
        }
    }

    /// The ways to give a letter typed in faded mode some formatting, from the fewest symbols on.
    /// The first moves the symbols that end the same formatting before the spaces there.
    fn ways_to_format(&self, place: usize, formats: Formats) -> Vec<InSource> {
        let way = |offset: usize, around: Formats| {
            let (open, close) = symbols_for(formats.without_all(around));
            let (reopen, end) = symbols_for(around.without_all(formats));
            InSource {
                lead: end + &open,
                tail: close + &reopen,
                place: offset..offset,
            }
        };
        let index = self.block_at(place);
        let block = self.blocks.get(index);
        let inline = self.inline(&(index..index + 1));
        let Some((block, inline)) = block.zip(inline) else {
            return Vec::new();
        };
        if !block.holds_formatting() && block.kind != BlockKind::TableRule {
            return Vec::new();
        }
        let atom = inline.index_at(place);
        let is_symbols = |text: &str| text.chars().all(|symbol| "*_~`".contains(symbol));
        let stops = inline.stops_before(atom).filter(|stop| {
            let between = stop.offset.min(place)..stop.offset.max(place);
            block.source.start <= stop.offset && self.text.get(between).is_some_and(is_symbols)
        });
        let mut ways: Vec<InSource> = stops.map(|stop| way(stop.offset, stop.formats)).collect();
        if ways.is_empty() {
            ways.push(way(place, Formats::default()));
        }
        ways.sort_by_key(|way| way.lead.len());

        let before = inline.atoms.iter().take(atom).rev();
        let spaces = before.take_while(|atom| atom.is_space()).count();
        let mut stops = inline.stops_before(atom - spaces);
        let end = stops.find(|stop| stop.formats == formats && stop.offset < place);
        let moved = end.and_then(|end| {
            let symbols = self.text.get(end.offset..place)?.trim_end();
            let spaces = self.text.get(end.offset + symbols.len()..place)?;
            let can_move = !spaces.is_empty() && is_symbols(symbols);
            can_move.then(|| InSource {
                lead: spaces.into(),
                tail: symbols.into(),
                place: end.offset..place,
            })
        });
        ways.splice(..0, moved);
        ways
    }

    /// Types something in faded mode, unless that changes more than any letter at that place would,
    /// or doesn't give what's typed the wanted formatting.
    fn type_in_source(
        &self,
        place: usize,
        typed: Typed<'_>,
        way: &InSource,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let start = way.place.start + way.lead.len();
        let cursor = start + typed.text().len();
        let text = [&way.lead, typed.text(), &way.tail].concat();
        let edits = vec![(way.place.clone(), text)];
        let after = self.with_edits(&edits);
        // A letter can join the lines beside it, or make a paragraph of an empty one.
        let with_letter = self.with_edits(&vec![(place..place, "x".into())]);
        let changed = with_letter.block_at(place + 1);
        let mut pairs = with_letter.blocks.iter().zip(&after.blocks).enumerate();
        let is_same = with_letter.blocks.len() == after.blocks.len()
            && pairs.all(|(index, (old, new))| {
                is_same_block(old, new) || index == changed && is_same_kind(old, new)
            });

        let old = || {
            let source = &with_letter.blocks.get(changed)?.source;
            let mut blocks = self.blocks.iter();
            let first = blocks.position(|block| source.start <= block.source.start)?;
            let mut blocks = self.blocks.iter();
            let last = blocks.rposition(|block| block.source.end < source.end)?;
            self.inline(&(first..last + 1))
        };
        let new = after.inline(&(changed..changed + 1)).filter(|_| is_same)?;
        let typed_atoms = new.index_at(start)..new.index_at(cursor);
        let letters = |inline: &Inline, skipped: &Range<usize>| -> Vec<usize> {
            let atoms = inline.atoms.iter().enumerate();
            let letters =
                atoms.filter(|(index, atom)| !atom.is_space() && !skipped.contains(index));
            letters.map(|(index, _)| index).collect()
        };
        let others = letters(&new, &typed_atoms);
        let is_like = |inline: &Inline, skipped: Range<usize>| {
            let expected = letters(inline, &skipped);
            let mut pairs = expected.iter().zip(&others);
            expected.len() == others.len()
                && pairs.all(|(before, index)| is_same_atom(inline, *before, &new, *index))
        };
        let with_letter = with_letter.inline(&(changed..changed + 1))?;
        let letter = with_letter.index_at(place)..with_letter.index_at(place + 1);
        let is_rest_same =
            old().is_some_and(|old| is_like(&old, 0..0)) || is_like(&with_letter, letter);

        let typed_atoms = new.atoms.get(typed_atoms)?;
        let shown: String = typed_atoms.iter().map(|atom| atom.shown.as_str()).collect();
        let is_wanted = |atom: &Atom| {
            formats.is_none_or(|formats| match typed {
                Typed::Pasted(_) => atom.formats.union(formats) == atom.formats,
                _ => atom.formats == formats,
            })
        };
        let is_right = is_rest_same && shown == typed.shown() && typed_atoms.iter().all(is_wanted);
        is_right.then_some(Replacement {
            edits,
            cursor,
            substitution: None,
            formats: None,
        })
    }

    fn replace_on_screen(
        &self,
        range: Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Replacement {
        let mode = ViewMode::Hidden;
        let fenced = self.with_fences(self.blocks_in(&range), false);
        let with_fences = self.after_fencing(fenced, &range, |section, range| {
            Some(section.replace(range.clone(), typed, mode, formats))
        });
        if let Some(replacement) = with_fences {
            return replacement;
        }
        let blocks = self.blocks_in(&range);
        let first = self.blocks.get(blocks.start);
        let is_source =
            |block: &Block| !block.holds_formatting() && block.kind != BlockKind::SceneBreak;
        let is_row = |block: &Block| table_in(&block.containers).is_some();
        let is_enter = matches!(typed, Typed::LineBreak(_));
        let goes = self.is_selected_beyond && self.is_whole(blocks.start, &range);
        if blocks.len() == 1 && first.is_some_and(is_source) && !goes {
            // What's left of a row after its last cell can't have a line break either.
            let typed = if is_enter && first.is_some_and(is_row) {
                Typed::Nothing
            } else {
                typed
            };
            let is_raw = first.is_some_and(|first| first.kind == BlockKind::Source);
            let rest = match typed {
                Typed::Nothing if is_raw => self.backslash_after(&range),
                _ => "",
            };
            let replacement = self.replace_source(range.clone(), typed);
            let replacement = self.with_longer_fence(blocks.start, replacement);
            return if rest.is_empty() {
                replacement
            } else {
                Replacement {
                    edits: vec![(range, rest.into())],
                    ..replacement
                }
            };
        }
        if let Some(replacement) = self.replace_formatted(&range, typed, formats) {
            return replacement;
        }
        if is_enter && first.is_some_and(is_row) {
            return self.replace(range, Typed::Nothing, mode, formats);
        }
        let shown = typed.shown();
        let place = [typed.text().to_string(), escaped(&shown)]
            .into_iter()
            .find(|text| self.is_readable_after(&range, text, &shown));
        match place {
            Some(text) => self.replace_plainly(range, Typed::Text(&text), formats),
            None => {
                let in_steps = (blocks.len() > 1)
                    .then(|| self.replace_in_steps(&range, blocks, typed, formats))
                    .flatten();
                match in_steps {
                    Some(replacement) => replacement,
                    // No text goes in place of the selection, so it stays.
                    None if shown.is_empty() => Replacement {
                        edits: Edits::new(),
                        cursor: range.start,
                        substitution: None,
                        formats,
                    },
                    None => self.replace_plainly(range, typed, formats),
                }
            }
        }
    }

    /// Edits the same markdown with more fences, from [`Section::with_fences`].
    fn after_fencing(
        &self,
        fenced: Option<(Self, impl Fn(usize) -> usize)>,
        range: &Range<usize>,
        edit: impl Fn(&Self, &Range<usize>) -> Option<Replacement>,
    ) -> Option<Replacement> {
        let (fenced, place) = fenced?;
        let replacement = edit(&fenced, &(place(range.start)..place(range.end)))?;
        if replacement.edits.is_empty() {
            let is_before = replacement.cursor <= place(range.start);
            return Some(Replacement {
                cursor: if is_before { range.start } else { range.end },
                ..replacement
            });
        }
        let after = fenced.with_edits(&replacement.edits);
        Some(Replacement {
            edits: vec![smallest_edit(0, &self.text, &after.text)],
            ..replacement
        })
    }

    /// The same draft with what a selection of several blocks leaves of raw source as text, and
    /// where the selection is in it. The selected part of that source is gone. Lines of the source
    /// that aren't beside the selection stay as they are.
    fn with_rest_as_text(&self, range: &Range<usize>) -> Option<(Self, Range<usize>)> {
        let blocks = self.blocks_in(range);
        let touched = self.blocks.range(blocks.clone())?;
        let is_raw = |block: &&Block| touched.len() > 1 && block.kind == BlockKind::Source;
        let above = touched.clone().take_while(is_raw);
        let below = touched.clone().rev().take_while(is_raw);
        let head = above.clone().next().map(|first| {
            let start = first.source.start + self.prefix_length(first);
            markdown::skip_spaces(&self.text, start)..range.start
        });
        let head = head.filter(|head| !head.is_empty()).zip(above.last());
        let tail = below.clone().next().map(|last| {
            let line = markdown::line_end(&self.text, range.end);
            range.end..line.min(last.source.end).max(range.end)
        });
        let tail = tail.filter(|tail| !tail.is_empty()).zip(below.last());
        if head.is_none() && tail.is_none() {
            return None;
        }
        if let Some((section, place)) = self.without_cut_links(range) {
            return section.with_rest_as_text(&place);
        }
        let mut place = range.clone();
        let mut section = None;
        if let Some((tail, first)) = tail {
            place.end = first.content.start.max(range.start);
            let text = self.text.get(tail.clone())?;
            section = Some(self.with_text(place.end..tail.end, text)?.0);
        }
        if let Some((head, last)) = head {
            let end = last.source.end.min(place.end);
            // What's typed gets the formatting of the first letter that's selected. A letter in
            // place of the source has none.
            let text = [self.text.get(head.clone())?, "x"].concat();
            let before = section.as_ref().unwrap_or(self);
            let (after, start) = before.with_text(head.start..end, &text)?;
            place = start - 1..place.end - end + start;
            section = Some(after);
        }
        let section = section?;
        let is_apart = |section: &Self| self.is_rest_same(&blocks, section, |_| true);
        if is_apart(&section) {
            return Some((section, place));
        }
        let (first, last) = (
            self.blocks.get(blocks.start)?,
            self.blocks.get(blocks.end - 1)?,
        );
        let start = first.source.start;
        let end = section.text.len() - (self.text.len() - last.source.end);
        let ending = self.line_ending_beside(blocks.start);
        let above = format!("{}{ending}", self.blank_line(&first.containers));
        let below = format!("{ending}{}", self.blank_line(&last.containers));
        let (length, above) = (above.len(), (start..start, above));
        let below = (end..end, below);
        let ways = [
            (length, vec![above.clone()]),
            (0, vec![below.clone()]),
            (length, vec![above, below]),
        ];
        let ways = ways.into_iter();
        let mut ways = ways.map(|(length, edits)| (length, section.with_edits(&edits)));
        let found = ways.find(|(_, section)| is_apart(section));
        let (length, section) = found.unwrap_or((0, section));
        Some((section, place.start + length..place.end + length))
    }

    /// The same draft without the brackets of the links that a selection has only part of, if they
    /// refer to a definition that it has part of too. Also returns where the selection is in it.
    fn without_cut_links(&self, range: &Range<usize>) -> Option<(Self, Range<usize>)> {
        let blocks = self.blocks_in(range);
        let inline = self.inline(&blocks)?;
        let links = inline.links.iter().filter(|link| {
            let reference = link.reference.as_ref();
            let definition = reference.and_then(|reference| self.definition(reference.definition));
            let index = definition.map(|definition| self.block_at(definition.start));
            index.is_some_and(|index| blocks.contains(&index)) && is_cut(link, range)
        });
        let edits = links.flat_map(|link| {
            let source = &link.source;
            [
                (source.start..source.start + link.open.len(), String::new()),
                (source.end - link.close.len()..source.end, String::new()),
            ]
        });
        let edits: Edits = edits.collect();
        let place = |offset: usize| {
            let gone = edits.iter().map(|(gone, _)| {
                let end = offset.clamp(gone.start, gone.end);
                end - gone.start
            });
            offset - gone.sum::<usize>()
        };
        let place = place(range.start)..place(range.end);
        (!edits.is_empty()).then(|| (self.with_edits(&edits), place))
    }

    /// The same draft with some text in place of a range, and where that ends. The text gets the
    /// backslashes that it needs to show as it is, and there's none if no backslashes do that, as
    /// on a line that markdown leaves as source.
    fn with_text(&self, range: Range<usize>, text: &str) -> Option<(Self, usize)> {
        let shows = |section: &Self, end: usize| {
            let blocks = section.blocks_in(&(range.start..end));
            let mut touched = blocks.clone().filter_map(|index| section.blocks.get(index));
            let atoms = section.inline(&blocks).and_then(|inline| {
                let atoms = inline.index_at(range.start)..inline.index_at(end);
                inline.atoms.get(atoms).map(<[Atom]>::to_vec)
            });
            touched.all(Block::holds_formatting)
                && atoms.is_some_and(|atoms| {
                    let shown = atoms.iter().map(|atom| atom.shown.as_str());
                    shown.collect::<String>() == text
                        && atoms
                            .iter()
                            .all(|atom| atom.formats == Formats::default() && atom.link.is_none())
                })
        };
        let with = |text: &str| {
            let after = self.with_edits(&vec![(range.clone(), text.into())]);
            (after, range.start + text.len())
        };
        let escaped: String = text
            .chars()
            .map(|character| {
                let backslash = if character.is_ascii_punctuation() {
                    "\\"
                } else {
                    ""
                };
                format!("{backslash}{character}")
            })
            .collect();
        [text.to_string(), format!("\\{text}"), escaped]
            .iter()
            .map(|text| with(text))
            .find(|(section, end)| shows(section, *end))
    }

    /// Whether changing only a range leaves the other text as it is, without symbols that show or
    /// text that doesn't. `markdown` goes in its place, and should show as `shown`.
    fn is_readable_after(&self, range: &Range<usize>, markdown: &str, shown: &str) -> bool {
        let text = |section: &Self| {
            let inline = section.inline(&(0..section.blocks.len()))?;
            let atoms = inline.atoms.iter().map(|atom| atom.shown.clone());
            Some((atoms.collect::<Vec<_>>(), inline))
        };
        let after = self.with_edits(&vec![(range.clone(), markdown.into())]);
        let Some(((mut wanted, inline), (actual, _))) = text(self).zip(text(&after)) else {
            return false;
        };
        wanted.splice(
            inline.index_at(range.start)..inline.index_at(range.end),
            [shown.into()],
        );
        let is_text = |character: &char| !character.is_whitespace();
        let text = |atoms: Vec<String>| atoms.concat().chars().filter(is_text).collect::<String>();
        text(wanted) == text(actual)
    }

    /// What to write in place of some raw source, so that the rest still shows. What's left, such as
    /// `>`, can be a symbol by itself.
    fn backslash_after(&self, range: &Range<usize>) -> &'static str {
        let text_from = |section: &Self, offset: usize| -> Option<String> {
            let inline = section.inline(&(0..section.blocks.len()))?;
            let atoms = inline.atoms.get(inline.index_at(offset)..)?.iter();
            let shown = atoms.filter(|atom| !atom.shown.trim().is_empty());
            Some(shown.map(|atom| atom.shown.as_str()).collect())
        };
        let rest = text_from(self, range.end).unwrap_or_default();
        let after = |text: &str| {
            let after = self.with_edits(&vec![(range.clone(), text.into())]);
            text_from(&after, range.start).unwrap_or_default()
        };
        let ways = ["", "\\"].map(|text| (text, after(text)));
        let is_same = |(_, after): &&(&'static str, String)| *after == rest;
        // Symbols further on can turn into formatting.
        let starts_same =
            |(_, after): &&(&'static str, String)| after.chars().next() == rest.chars().next();
        let way = ways.iter().find(is_same);
        way.or_else(|| ways.iter().find(starts_same))
            .map_or("", |(text, _)| text)
    }

    /// Replaces a selection of several blocks in steps, for when that can't be done at once without
    /// symbols that show.
    ///
    /// The selected parts of code and raw source go first, because links elsewhere can depend on
    /// them. If there are none, the first and last block lose what's selected but don't join. What's
    /// between them goes too, or stays without its text if the last one can't do without it.
    ///
    /// A part that is all of the selection isn't a step, so it stays. If that leaves nothing smaller
    /// to replace, there's no replacement.
    fn replace_in_steps(
        &self,
        range: &Range<usize>,
        blocks: Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let part_of = |index: usize| {
            let block = self.blocks.get(index)?;
            if range.start <= block.content.start && block.source.end <= range.end {
                return Some(block.source.clone());
            }
            let room = inline::room(&self.text, block);
            let start = range.start.max(room.start);
            Some(start..range.end.min(room.end).max(start)).filter(|part| !part.is_empty())
        };
        let is_source = |index: &usize| {
            let block = self.blocks.get(*index);
            block.is_some_and(|block| {
                !block.holds_formatting() && block.kind != BlockKind::SceneBreak
            })
        };
        let source = blocks.clone().filter(is_source).filter_map(part_of);
        let source: Edits = source.map(|part| (part, String::new())).collect();
        let last = blocks.end - 1;
        let mut section;
        let mut rest = range.clone();
        if source.is_empty() {
            let delete = |section: &mut Self, index: usize| {
                if let Some(part) = part_of(index).filter(|part| part != range) {
                    let deletion = section.replace(part, Typed::Nothing, ViewMode::Hidden, formats);
                    *section = section.with_edits(&deletion.edits);
                }
            };
            section = Self::of(Arc::clone(&self.parsed));
            delete(&mut section, last);
            let ends = self.blocks.get(blocks.start).zip(self.blocks.get(last));
            let between = ends.map_or(0..0, |(first, last)| first.source.end..last.source.start);
            let ending = self.line_ending_beside(blocks.start);
            let whole = [ending.to_string(), ending.repeat(2)]
                .into_iter()
                .find(|line_break| section.is_readable_after(&between, line_break, ""));
            match whole.filter(|_| blocks.len() > 2) {
                Some(line_break) => section = section.with_edits(&vec![(between, line_break)]),
                None => (blocks.start + 1..last)
                    .rev()
                    .for_each(|index| delete(&mut section, index)),
            }
            rest = part_of(blocks.start).unwrap_or(range.start..range.start);
        } else {
            let first = source.first().map_or(rest.start, |(part, _)| part.start);
            rest.start = rest.start.min(first);
            rest.end -= source.iter().map(|(part, _)| part.len()).sum::<usize>();
            section = self.with_edits(&source);
        }
        if rest == *range && section.text == self.text {
            return None;
        }
        let replacement = section.replace(rest, typed, ViewMode::Hidden, formats);
        section = section.with_edits(&replacement.edits);
        Some(Replacement {
            edits: vec![smallest_edit(0, &self.text, &section.text)],
            ..replacement
        })
    }

    /// Code, frontmatter and raw source change as they are.
    pub fn replace_source(&self, mut range: Range<usize>, typed: Typed<'_>) -> Replacement {
        let mut text = typed.text().to_string();
        let index = self.blocks_in(&range).start;
        let block = self.blocks.get(index);
        match typed {
            Typed::LineBreak(_) => text.push_str(&self.line_prefix(range.start)),
            Typed::Pasted(pasted) => {
                let missing = self.missing_indentation(&range, typed);
                let lead = missing.and_then(|(line_end, missing)| {
                    let line_start = markdown::line_start(&self.text, line_end);
                    Some([self.text.get(line_start..line_end)?, &missing].concat())
                });
                let lead = lead.unwrap_or_else(|| self.line_prefix(range.start));
                text = pasted.in_source(&lead);
            }
            _ => {}
        }
        let is_info = |block: &Block| {
            let start = markdown::line_start(&self.text, block.content.start);
            let line = self.text.get(start..block.content.start).unwrap_or("");
            matches!(block.kind, BlockKind::Code { .. })
                && block.content.is_empty()
                && line.contains(['`', '~'])
        };
        // Otherwise the first line of text would be part of the opening symbols.
        if typed.is_text() && block.is_some_and(is_info) {
            let line_break = self.line_ending_beside(index);
            text = [line_break, &self.line_prefix(range.start), &text].concat();
        }
        let rest = self.text.get(range.end..).filter(|_| !range.is_empty());
        let after = if text.is_empty() {
            rest
        } else {
            Some(text.as_str())
        };
        let starts_with_space = after.is_some_and(|after| after.starts_with([' ', '\t']));
        if let Some((line_end, indentation)) = self.missing_indentation(&range, typed) {
            range = line_end..range.end.max(line_end);
            text = [indentation, text].concat();
        } else if starts_with_space && self.is_after_quote_marker(range.start) {
            // The first space after the marker is part of it.
            text = [" ", &text].concat();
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
            text.push_str(&self.line_prefix(range.start));
        }
        Replacement {
            cursor,
            edits: vec![(range, text)],
            substitution: None,
            formats: None,
        }
    }

    /// The same change with a longer fence around some code, if a line that it leaves in the code
    /// would close that.
    pub fn with_longer_fence(&self, index: usize, mut replacement: Replacement) -> Replacement {
        let block = self.blocks.get(index);
        let Some((block, fence)) = block.and_then(|block| Some((block, self.fence(block)?))) else {
            return replacement;
        };
        let Fence {
            start,
            mark,
            length,
            close,
        } = fence;
        let run_length = |text: &str| text.len() - text.trim_start_matches(mark).len();
        let after = self.with_edits(&replacement.edits);
        let below = self.text.len() - block.content.end;
        let end = after.text.len().saturating_sub(below);
        let code = after.text.get(block.content.start..end);
        let lines = code.unwrap_or("").split(['\n', '\r']);
        let closing = lines.filter_map(|line| {
            let line = line.trim_start_matches([' ', '\t', '>']);
            let length = run_length(line);
            line.get(length..)?.trim().is_empty().then_some(length)
        });
        let longest = closing.max().filter(|longest| *longest >= length);
        let is_closed = after.blocks.get(index).map(|block| block.content.end) != Some(end);
        if let Some(longest) = longest.filter(|_| is_closed) {
            let more = String::from(mark).repeat(longest + 1 - length);
            replacement.cursor += more.len();
            replacement.edits.insert(0, (start..start, more.clone()));
            replacement
                .edits
                .extend(close.map(|close| (close..close, more)));
        }
        replacement
    }

    fn is_after_quote_marker(&self, offset: usize) -> bool {
        let marker = offset.checked_sub(1).filter(|marker| {
            let character = self.text.get(*marker..offset);
            character == Some(">")
        });
        let span = marker.and_then(|marker| self.span_at(marker));
        span.is_some_and(|span| span.shown == Shown::Symbol)
    }

    /// Where an empty line of code ends, and what it needs there before what's typed or before the
    /// rest of the line that a range ends in, if it doesn't have the symbols and indentation that the
    /// code around it needs. The rest of a line keeps those of that line.
    fn missing_indentation(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
    ) -> Option<(usize, String)> {
        let block = self.blocks.get(self.block_at(range.start))?;
        let line_end = markdown::line_end(&self.text, range.start);
        let line = self
            .text
            .get(markdown::line_start(&self.text, range.start)..line_end)?;
        let is_empty = self.line_prefix(line_end).len() == line.len();
        if !matches!(block.kind, BlockKind::Code { .. }) || !is_empty {
            return None;
        }
        let end = range.end.max(line_end);
        let rest_end = markdown::line_end(&self.text, end);
        let has_rest = end < rest_end;
        if !has_rest && !typed.is_text() {
            return None;
        }
        let first = self.line_prefix(markdown::line_end(&self.text, block.source.start));
        let rest = has_rest.then(|| self.line_prefix(rest_end));
        let lead = rest.as_ref().unwrap_or(&first);
        let missing = lead.strip_prefix(line).map(String::from);
        let width = |text: &str| {
            let quotes = text.rfind('>').map_or(0, |mark| mark + 1);
            markdown::column(text, text.len()) - markdown::column(text, quotes)
        };
        // One line can have tabs where another has spaces. What the first line has is enough.
        let missing =
            missing.unwrap_or_else(|| " ".repeat(width(&first).saturating_sub(width(line))));
        (!missing.is_empty()).then_some((line_end, missing))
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
        let is_symbol = |place: usize| {
            self.span_at(place)
                .is_some_and(|span| span.shown == Shown::Symbol)
        };
        let is_lead = |(index, character): &(usize, char)| {
            is_symbol(start + index) && !matches!(character, '`' | '~')
        };
        let length = lead
            .char_indices()
            .take_while(is_lead)
            .map(|(_, character)| character.len_utf8());
        let lead = lead.get(..length.sum()).unwrap_or("");
        let prefix = block.map_or(String::new(), |block| blank_markers(lead, start, block));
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

    /// The line break before or after a block, or else the first one in the text.
    pub fn line_ending_beside(&self, block: usize) -> &str {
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
        let beside = found.find(|found| matches!(*found, "\n" | "\r\n"));
        beside.unwrap_or_else(|| {
            let first = self.text.split_inclusive('\n').next();
            let is_windows = first.is_some_and(|first| first.ends_with("\r\n"));
            if is_windows { "\r\n" } else { "\n" }
        })
    }

    pub fn is_inside_symbol(&self, offset: usize) -> bool {
        self.span_at(offset).is_some_and(|span| {
            let is_shown = matches!(span.shown, Shown::Text | Shown::Replaced(_));
            !is_shown && span.source.start < offset
        })
    }

    /// The places after each of the symbols that end bold, italic or struck text at a place.
    fn ends_of_formats(&self, offset: usize) -> Vec<usize> {
        let Some(block) = self.blocks.get(self.block_at(offset)) else {
            return Vec::new();
        };
        let spans = block.spans.iter();
        let spans = spans.skip_while(|span| span.source.start != offset);
        let closing = spans.take_while(|span| {
            let node = match span.shown {
                Shown::Close(node) => block.nodes.get(node),
                _ => None,
            };
            node.is_some_and(
                |node| matches!(node.kind, NodeKind::Format(format) if format != Format::Code),
            )
        });
        closing.map(|span| span.source.end).collect()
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
        formats: Option<Formats>,
    ) -> Replacement {
        let formats = self
            .formats_replaced(&range)
            .or(formats)
            .unwrap_or_else(|| self.formats_at(range.start, ViewMode::Hidden));
        Replacement {
            formats: Some(formats),
            ..plain(range, typed)
        }
    }

    /// What replaces some text, now or in the next key press, is formatted like it. Spaces don't
    /// count, because markdown can't always say what formatting they have.
    pub fn formats_replaced(&self, range: &Range<usize>) -> Option<Formats> {
        let blocks = self.blocks_in(range);
        let inline = self.inline(&blocks)?;
        let replaced = inline.index_at(range.start)..inline.index_at(range.end);
        let mut atoms = inline.atoms.get(replaced)?.iter();
        // A space can be written as a character code.
        let is_text = |atom: &&Atom| !atom.shown.trim().is_empty();
        atoms.find(is_text).map(|atom| atom.formats)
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
        let after = self.with_edits(&replacement.edits);
        let index = after.block_at(replacement.cursor);
        let inline = after.inline(&(index..index + 1))?;
        let last = inline.last_formats(inline.index_at(replacement.cursor));
        (last == Some(formats)).then_some(formats)
    }

    /// Moves a place out of the symbols around code, frontmatter and so on, and off the line under
    /// a table's headings, which doesn't show.
    pub fn on_screen(&self, offset: usize) -> usize {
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
            if before.shown != "\n" {
                return Some(end);
            }
            // A line in a quote or a list item starts after their symbols.
            let line = gap.trim_start_matches([' ', '\t', '>']);
            Some(end + gap.len() - line.len())
        };
        place().unwrap_or(offset)
    }

    /// Finds the plainest way to write the blocks around a change that leaves each of them what it
    /// should be, and the ones beside them what they were.
    fn replace_formatted(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let formats = self
            .formats_replaced(range)
            .or(formats)
            .unwrap_or_else(|| self.formats_at(range.start, ViewMode::Hidden));
        [true, false].into_iter().find_map(|is_short| {
            let plan = |section: &Self, range: &Range<usize>| {
                section.plan(range, typed, formats, is_short)
            };
            self.write_plan(plan, range, typed, formats)
        })
    }

    /// Finds the plainest markdown for a plan.
    ///
    /// If there is none, what's left of a cut address becomes text, and then code beside it that has
    /// only indentation gets fences. If that doesn't help, the text that changes loses its formatting
    /// and links. After that, the blocks that change can become others. No words are lost, no symbols
    /// show and no other blocks change, or this returns `None`.
    pub fn write_plan(
        &self,
        plan_for: impl Fn(&Self, &Range<usize>) -> Option<Plan>,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Formats,
    ) -> Option<Replacement> {
        let plan = &plan_for(self, range)?;
        let way = |plan, formats| Way {
            plan,
            formats,
            frames: self.frames(plan, typed),
        };
        let write = |way: &mut Way<'_>, leeway| self.write_way(way, leeway, range, typed);
        let mut as_planned = way(plan, formats);
        let exact = write(&mut as_planned, Leeway::None);
        if exact.is_some() {
            return exact;
        }
        let cut_addresses = plan.without_cut_addresses();
        let as_text = cut_addresses.as_ref();
        let as_text = as_text.and_then(|plan| write(&mut way(plan, formats), Leeway::None));
        if as_text.is_some() {
            return as_text;
        }
        let nearby = plan.region.start.saturating_sub(1)
            ..(self.next_shown(plan.region.end) + 1).min(self.blocks.len());
        let with_fences =
            self.after_fencing(self.with_fences(nearby, true), range, |section, range| {
                let plan = &plan_for(section, range)?;
                let mut way = Way {
                    plan,
                    formats,
                    frames: section.frames(plan, typed),
                };
                section.write_way(&mut way, Leeway::None, range, typed)
            });
        if with_fences.is_some() {
            return with_fences;
        }
        // A line break in a table's cell would only split the table, and what's beside a blank line
        // that goes has to stay as it is.
        let most = match typed {
            Typed::LineBreak(_) => Leeway::Symbols,
            Typed::Nothing if range.is_empty() => Leeway::Symbols,
            _ => Leeway::Blocks,
        };
        let without_formatting = plan.without_formatting();
        let plain = without_formatting.as_ref();
        let plain = plain.map(|plan| way(plan, Formats::default()));
        let mut ways: Vec<Way<'_>> = [as_planned].into_iter().chain(plain).collect();
        [Leeway::Symbols, Leeway::Blocks]
            .into_iter()
            .filter(|leeway| *leeway <= most)
            .find_map(|leeway| ways.iter_mut().find_map(|way| write(way, leeway)))
    }

    /// Tries the frames of a plan in order, and leaves out the ones that more leeway can't help.
    fn write_way(
        &self,
        way: &mut Way<'_>,
        leeway: Leeway,
        range: &Range<usize>,
        typed: Typed<'_>,
    ) -> Option<Replacement> {
        let mut index = 0;
        while let Some(frame) = way.frames.get(index) {
            let needs_leeway = Cell::new(false);
            let rewrite = self.rewrite_in(way.plan, frame, leeway, &needs_leeway);
            let found = self.write(&rewrite, range, typed, way.formats);
            if found.is_some() {
                return found;
            }
            if needs_leeway.get() {
                index += 1;
            } else {
                way.frames.remove(index);
            }
        }
        None
    }

    /// The empty line that an edit at a place leaves the cursor on. It's still part of the paragraph
    /// it was in if other lines of that are right above or below.
    pub fn line_after(&self, offset: usize, edit: &Replacement, is_line_break: bool) -> EmptyLine {
        let after = self.text_with(&edit.edits);
        let (before, rest) = after.split_at_checked(edit.cursor).unwrap_or_default();
        let line = rest.split(['\n', '\r']).next().unwrap_or_default();
        if before.ends_with(char::is_alphanumeric) || !markdown::is_blank(line) {
            return EmptyLine::Blank;
        }
        let after = Self::of(self.parsed.with_text(after));
        let line = after.block_at(edit.cursor);
        let is_marker = after.is_empty_marker(line);
        let is_empty = is_marker || after.blocks.get(line).is_some_and(is_blank);
        if is_empty && self.is_in_paragraph(offset, &after, line) {
            return EmptyLine::OfParagraph;
        }
        let above = line
            .checked_sub(1)
            .and_then(|above| after.blocks.get(above));
        let is_right_below = is_empty && !is_marker && above.is_some_and(|above| !is_blank(above));
        if is_right_below && (is_line_break || self.line == EmptyLine::RightBelow) {
            EmptyLine::RightBelow
        } else {
            EmptyLine::Blank
        }
    }

    /// Whether an empty line after an edit is beside other lines of the paragraph that the edit was
    /// in, and beside no other text.
    fn is_in_paragraph(&self, offset: usize, after: &Self, line: usize) -> bool {
        let own = self.block_at(offset);
        let Some(block) = self.blocks.get(own) else {
            return false;
        };
        let paragraph = if self.line == EmptyLine::OfParagraph {
            let (above, below) = self.text_beside(own);
            let start = above.unwrap_or(block).source.start;
            start..below.unwrap_or(block).source.end
        } else if block.kind == BlockKind::Paragraph {
            block.source.clone()
        } else {
            return false;
        };
        let (above, below) = after.text_beside(line);
        let length_below = |section: &Self, end: usize| section.text.len().saturating_sub(end);
        let is_start = |above: &Block| above.source.start == paragraph.start;
        let is_end = |below: &Block| {
            length_below(after, below.source.end) == length_below(self, paragraph.end)
        };
        (above.is_some() || below.is_some())
            && above.is_none_or(is_start)
            && below.is_none_or(is_end)
    }

    /// The text right above and below a line that would be one paragraph with text on that line.
    pub fn text_beside(&self, line: usize) -> (Option<&Block>, Option<&Block>) {
        let goes_on = |index: usize| {
            let block = self.blocks.get(index)?;
            let mut containers = block.containers.iter();
            let starts_other = containers.any(|container| starts_in(container, block));
            (!starts_other).then_some(block)
        };
        let is_paragraph = |block: &&Block| block.kind == BlockKind::Paragraph;
        let above = line.checked_sub(1).filter(|_| goes_on(line).is_some());
        let above = above.and_then(|above| self.blocks.get(above));
        (
            above.filter(is_paragraph),
            goes_on(line + 1).filter(is_paragraph),
        )
    }

    /// Whether a place is in a list item or footnote that has no text yet, or right below the
    /// marker of a list item, before the item's first text.
    fn is_empty_item(&self, offset: usize) -> bool {
        let index = self.block_at(offset);
        let is_below_marker = || {
            let block = self.blocks.get(index)?;
            let inline = self.inline(&(index..index + 1))?;
            let head = inline.atoms.get(..inline.index_at(offset))?;
            let is_start = head.iter().all(Atom::is_space);
            Some(is_start && self.is_below_empty_marker(index.checked_sub(1)?, &block.containers))
        };
        self.is_empty_marker(index) || is_below_marker().unwrap_or(false)
    }

    /// Whether there is any text in a range, not counting the line breaks between blocks.
    pub fn shows_text(&self, range: &Range<usize>, mode: ViewMode) -> bool {
        if mode == ViewMode::Faded {
            return !range.is_empty();
        }
        let inline = self.inline(&self.blocks_in(range));
        let shown = inline.and_then(|inline| {
            let atoms = inline.index_at(range.start)..inline.index_at(range.end);
            let mut atoms = inline.atoms.get(atoms)?.iter();
            Some(atoms.any(|atom| atom.kind != AtomKind::BlockBreak && !atom.is_hidden))
        });
        shown.unwrap_or(false)
    }

    pub fn is_in_table(&self, offset: usize) -> bool {
        let block = self.blocks.get(self.block_at(offset));
        block.is_some_and(|block| table_in(&block.containers).is_some())
    }

    /// Adds a line break, or starts a paragraph or list item.
    ///
    /// A list item without text can't have a line break, because markdown would end the item there,
    /// so that starts another one too.
    pub fn end_line(
        &self,
        offset: usize,
        line_ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
        is_line_break: bool,
    ) -> Replacement {
        let line_break = Typed::LineBreak(line_ending);
        if mode == ViewMode::Faded {
            return if is_line_break {
                self.replace(offset..offset, line_break, mode, formats)
            } else {
                self.end_line_in_source(offset, line_ending, formats)
            };
        }
        let place = self.on_screen(offset);
        let is_new_line = !is_line_break || self.is_empty_item(place);
        // Right after the spaces, a comment or tag would start raw HTML instead of an item.
        let started = [self.after_spaces_in_item(place), place]
            .into_iter()
            .filter(|_| is_new_line)
            .find_map(|start| self.start_line(start, line_ending, mode, formats));
        started.unwrap_or_else(|| self.replace(offset..offset, line_break, mode, formats))
    }

    /// Starts a paragraph or list item, if a place is in some text.
    fn start_line(
        &self,
        place: usize,
        line_ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let block = self.blocks.get(self.block_at(place))?;
        let is_text = can_join(block) || block.kind == BlockKind::SceneBreak;
        if !is_text && !self.is_after_fence(place) {
            return None;
        }
        let around = |mode| formats.unwrap_or_else(|| self.formats_at(place, mode));
        let plan =
            |section: &Self, range: &Range<usize>| section.plan_new_line(range.start, line_ending);
        let hidden = around(ViewMode::Hidden);
        let started = self.write_plan(plan, &(place..place), Typed::Nothing, hidden)?;
        // Past the closing symbols in faded mode, the next paragraph doesn't go on in them.
        let shared = hidden.intersection(around(mode));
        Some(Replacement {
            formats: Some(shared),
            ..started
        })
    }

    /// Adds a line, paragraph or list item in faded mode, and leaves the rest of the source as it
    /// is. The text before the cursor decides which, because the text after it starts a line.
    fn end_line_in_source(
        &self,
        offset: usize,
        line_ending: &str,
        formats: Option<Formats>,
    ) -> Replacement {
        if let Some(lead) = self.lead_below_row(offset) {
            let text = [line_ending, &lead].concat();
            return plain(offset..offset, Typed::Text(&text));
        }
        let line_break = Typed::LineBreak(line_ending);
        let before = self.text.get(..offset).unwrap_or("");
        let before = Self::of(self.parsed.with_text(before.into()));
        let is_source = |section: &Self| {
            let block = section.blocks.get(section.block_at(offset));
            block.is_some_and(|block| {
                !block.holds_formatting()
                    && !matches!(block.kind, BlockKind::SceneBreak | BlockKind::TableRule)
            })
        };
        let marks = self.marks_before_block(offset);
        if !before.is_after_fence(offset) && marks.is_none() {
            let is_only_in_source = self.is_only_in_source(offset);
            if is_source(self) && !is_only_in_source {
                let place = self.on_screen(offset);
                return self.replace_source(place..place, line_break);
            }
            if is_only_in_source && is_source(&before) {
                return before.replace_source(offset..offset, line_break);
            }
            if is_only_in_source || before.is_in_open_properties(offset) {
                return plain(offset..offset, line_break);
            }
        }
        if self.is_in_table(offset) {
            return self.end_line_in_table(offset, line_break);
        }
        let has_marker = self.is_before_marker(offset);
        let block = self.blocks.get(self.block_at(offset));
        // Hidden mode has no place for the cursor above some code, and takes the marker off an empty
        // item.
        let is_apart = |block: &Block| block.content.is_empty() || self.has_fence(block);
        let apart = block.zip(marks).filter(|(block, _)| is_apart(block));
        if let Some((block, marks)) = apart.filter(|_| !has_marker) {
            let start = block.source.start;
            // An item that starts on this line gets an empty one above.
            let mut containers = block.containers.iter();
            let own = containers.rfind(|own| is_item(own) && own.source.start < offset);
            let own = own.and_then(|own| own.source.start.checked_sub(start));
            let own = own.unwrap_or(marks.len());
            let (outer, marker) = marks.split_at_checked(own).unwrap_or((marks, ""));
            let text = [line_ending, &blank_markers(outer, start, block), marker].concat();
            return plain(offset..offset, Typed::Text(&text));
        }
        let offset = if has_marker {
            offset
        } else {
            self.after_spaces_in_item(offset)
        };
        let start = || self.start_line(offset, line_ending, ViewMode::Faded, formats);
        let started = (!has_marker).then(start).flatten();
        let started = started.filter(|started| self.keeps_source(offset, &started.edits));
        started.unwrap_or_else(|| self.insert_line(offset, line_ending, formats))
    }

    /// The marks of quotes and list items before a place, if it's right before the symbols of what's
    /// in them, such as a nested list or a heading.
    fn marks_before_block(&self, offset: usize) -> Option<&str> {
        let block = self.blocks.get(self.block_at(offset))?;
        let line_start = markdown::line_start(&self.text, offset);
        let marks = self.text.get(line_start..offset)?;
        let is_first = line_start == block.source.start && offset < block.content.start;
        let own = markdown::skip_spaces(&self.text, block.source.start + self.prefix_length(block));
        let is_start = offset == own
            || marks.chars().all(is_mark)
            || block
                .containers
                .iter()
                .any(|own| own.source.start == offset);
        let has_space = self.text.get(offset..)?.starts_with([' ', '\t']);
        let is_inside = !block.containers.is_empty() && !marks.is_empty();
        let has_symbols = !matches!(block.kind, BlockKind::Code { .. }) || self.has_fence(block);
        (is_first && is_start && is_inside && has_symbols && !has_space).then_some(marks)
    }

    /// Whether what's after a place has the marker for a new line itself.
    fn is_before_marker(&self, offset: usize) -> bool {
        let place = self.outside_symbols(offset);
        let block = self.blocks.get(self.block_at(place));
        let block = block.filter(|block| can_join(block));
        let containers = block.map_or(&[][..], |block| &block.containers);
        let end = markdown::line_end(&self.text, place);
        let rest = self.text.get(place..end).unwrap_or("");
        let line = self
            .text
            .get(markdown::line_start(&self.text, place)..place);
        let is_first = line.is_none_or(|line| line.chars().all(is_mark));
        let is_in_quote = || self.marks_before_block(place).is_none();
        let is_marked =
            brings_item(rest, containers) || brings_quote(rest, containers) && is_in_quote();
        let (_, open) = self.split_symbols(place, "");
        is_marked && !is_first && open.is_empty()
    }

    /// The place after the spaces that follow a place in the text of a list item. At the start of
    /// the next item they would move its text, and what's nested in it would no longer be in line.
    fn after_spaces_in_item(&self, offset: usize) -> usize {
        let index = self.block_at(offset);
        let block = self.blocks.get(index);
        if !block.is_some_and(|block| block.containers.last().is_some_and(is_item)) {
            return offset;
        }
        let after_spaces = || {
            let inline = self.inline(&(index..index + 1))?;
            let (before, after) = inline.atoms.split_at_checked(inline.index_at(offset))?;
            let beside = before.last()?;
            let can_stay = |atom: &&Atom| {
                // Alone, a space would be all the text of its link or inline code.
                let is_first = atom.is_code() && !beside.is_code()
                    || atom.link.is_some() && atom.link != beside.link;
                matches!(atom.text.as_str(), " " | "\t") && !is_first
            };
            let spaces = after.iter().take_while(can_stay).count();
            // A line break can be written with a backslash, which goes into the next item.
            let is_text = |next: &Atom| !next.is_break() || next.text.starts_with('\\');
            let is_between =
                !before.iter().all(Atom::is_space) && after.get(spaces).is_some_and(is_text);
            let last = after.get(..spaces)?.last().filter(|_| is_between)?;
            Some(last.source.as_ref()?.end)
        };
        after_spaces().unwrap_or(offset)
    }

    /// Starts a line above or below a table where hidden mode does, but doesn't write the row again.
    fn end_line_in_table(&self, offset: usize, line_break: Typed<'_>) -> Replacement {
        let hidden = self.replace(offset..offset, line_break, ViewMode::Hidden, None);
        let (range, added) = smallest_edit(0, &self.text, &self.text_with(&hidden.edits));
        let row = self.text.get(range.clone()).unwrap_or("");
        let parts = added.split_once(row).filter(|_| !row.trim().is_empty());
        let (above, below) = parts.unwrap_or_default();
        let has_line = |text: &str| text.contains(['\n', '\r']);
        if has_line(above) {
            let mut started = plain(range.start..range.start, Typed::Text(above));
            started.cursor = offset + above.len();
            started
        } else if has_line(below) {
            plain(range.end..range.end, Typed::Text(below))
        } else {
            hidden
        }
    }

    /// Whether some edits only add a line, the symbols that split formatting there, and blank lines
    /// or indentation below. Out of an empty line of a list or quote, its symbols can go.
    fn keeps_source(&self, offset: usize, edits: &Edits) -> bool {
        let text = |range: Range<usize>| self.text.get(range).unwrap_or("");
        let block = self.blocks.get(self.block_at(offset));
        let is_empty = block.is_some_and(|block| markdown::is_blank(text(block.content.clone())));
        let is_symbol = |character: char| {
            character.is_whitespace()
                || ">-*+.)[x]".contains(character)
                || character.is_ascii_digit()
        };
        // The marks of a quote's line can come out as changed when they only move.
        let has_marks = |gone: &str, added: &str| {
            let quotes = |text: &str| text.matches('>').count();
            gone.chars().all(is_mark) && quotes(gone) <= quotes(added)
        };
        let has_text_beside = |range: &Range<usize>| {
            let between = range.end.min(offset)..range.start.max(offset);
            let start = between.end - text(between.clone()).trim_start_matches(is_mark).len();
            let end = between.start + text(between).trim_end_matches(is_mark).len();
            start < end && self.shows_text(&(start..end), ViewMode::Hidden)
        };
        let is_kept = |(range, added): &(Range<usize>, String)| {
            let gone = text(range.clone());
            if is_empty {
                return gone.chars().all(is_symbol);
            }
            let line_start = markdown::line_start(&self.text, range.start);
            let is_edge = text(line_start..range.start).chars().all(is_mark)
                || text(range.start..self.text.len()).starts_with(['\n', '\r']);
            let is_below = offset < range.start && is_edge && added.chars().all(is_mark);
            has_marks(gone, added) && (!has_text_beside(range) || is_below)
        };
        // The check box of a task that moves down is an edit too.
        let (range, added) = smallest_edit(0, &self.text, &self.text_with(edits));
        let is_added = has_marks(text(range.clone()), &added) && !has_text_beside(&range);
        let is_kept = is_added || edits.iter().all(is_kept);
        let new_symbols = ["\\", "&#", "```", "~~~"];
        let mut added = edits.iter().map(|(_, added)| added);
        is_kept && !added.any(|added| new_symbols.iter().any(|symbols| added.contains(symbols)))
    }

    /// Starts a paragraph or list item from only the text before a place. What's after that can start
    /// with the marker of a list item or quote, and then doesn't get another.
    fn insert_line(
        &self,
        offset: usize,
        line_ending: &str,
        formats: Option<Formats>,
    ) -> Replacement {
        let around = |mode| formats.unwrap_or_else(|| self.formats_at(offset, mode));
        let formats = around(ViewMode::Hidden).intersection(around(ViewMode::Faded));
        let offset = self.outside_symbols(offset);
        let (close, open) = self.split_symbols(offset, "");
        let (above, below) = self.text.split_at_checked(offset).unwrap_or_default();
        let line = below.split(['\n', '\r']).next().unwrap_or("");
        let before = Self::of(self.parsed.with_text(above.into()));
        let added = || {
            let started = before.start_line(offset, line_ending, ViewMode::Faded, None);
            let started = started.filter(|started| before.keeps_source(offset, &started.edits))?;
            let after = before.text_with(&started.edits);
            let added = after
                .strip_prefix(above)
                .filter(|added| !added.is_empty())?;
            Some((
                String::from(added),
                before.blocks.last()?.containers.as_slice(),
            ))
        };
        let (mut text, containers) = added().unwrap_or_else(|| {
            let block = self.blocks.get(self.block_at(offset));
            let containers = block.map_or(&[][..], |block| &block.containers);
            let blank = self.blank_line(containers);
            let lead = self.indentation(containers);
            let line_breaks = if brings_item(line, containers) {
                line_ending.into()
            } else {
                [line_ending, &blank, line_ending].concat()
            };
            ([line_breaks, lead].concat(), containers)
        });

        if open.is_empty() {
            let line_start = markdown::line_start(&text, text.len());
            let line_breaks = text.get(..line_start).unwrap_or("");
            let lead = lead_before_marker(above, line, &text, containers);
            text = lead.map_or(text.clone(), |lead| [line_breaks, lead].concat());
        }

        let cursor = offset + close.len() + text.len();
        let line_end = offset + line.len();
        let next = line_end + markdown::line_break(&self.text, line_end);
        let next = self.blocks.get(self.block_at(next));
        let is_filled = next.is_some_and(|next| next.kind != BlockKind::Blank);
        let needs_blank = markdown::is_blank(line) && line_end < self.text.len() && is_filled;
        if needs_blank && !containers.last().is_some_and(is_item) {
            text.push_str(line_ending);
            text.push_str(&before.blank_line(containers));
        }
        // Markdown doesn't start or end formatting beside a space inside it.
        let end = above.trim_end_matches([' ', '\t']).len();
        let start = self.text.len() - below.trim_start_matches([' ', '\t']).len();
        let mut edits: Edits = Vec::new();
        let parts = [(end, close), (offset, text), (start, open)];
        for (place, text) in parts.into_iter().filter(|(_, text)| !text.is_empty()) {
            match edits.last_mut() {
                Some((range, last)) if range.end == place => last.push_str(&text),
                _ => edits.push((place..place, text)),
            }
        }
        Replacement {
            edits,
            cursor,
            substitution: None,
            formats: Some(formats),
        }
    }

    /// The place outside the symbols of formatting that have no text before or after a place.
    pub fn outside_symbols(&self, offset: usize) -> usize {
        let mut place = offset;
        let block = self.blocks.get(self.block_at(offset));
        let spans = block.map_or(&[][..], |block| &block.spans);
        let is_blank = |range| {
            self.text
                .get(range)
                .is_some_and(|text: &str| text.trim().is_empty())
        };
        for span in spans {
            if place <= span.source.start
                && is_blank(place..span.source.start)
                && matches!(span.shown, Shown::Close(_))
            {
                place = span.source.end;
            }
        }
        if place == offset {
            for span in spans.iter().rev() {
                if span.source.end <= place
                    && is_blank(span.source.end..place)
                    && matches!(span.shown, Shown::Open(_))
                {
                    place = span.source.start;
                }
            }
        }
        place
    }

    /// The symbols that end the formatting and links around a place, and the ones that start them
    /// again. `typed` is what goes right after those.
    pub fn split_symbols(&self, place: usize, typed: &str) -> (String, String) {
        let block = self.blocks.get(self.block_at(place));
        let spans = block.map_or(&[][..], |block| &block.spans);
        let (mut close, mut open) = (String::new(), String::new());
        for span in spans.iter().filter(|span| place <= span.source.start) {
            let Shown::Close(node) = span.shown else {
                continue;
            };
            let opening = spans.iter().find(|span| span.shown == Shown::Open(node));
            if let Some(opening) = opening.filter(|opening| opening.source.end <= place) {
                let symbols = |span: &Span| self.text.get(span.source.clone()).unwrap_or("");
                close.push_str(symbols(span));
                open = [symbols(opening), &open].concat();
            }
        }
        let rest = self
            .text
            .get(place..)
            .unwrap_or("")
            .trim_start_matches([' ', '\t']);
        let start = [&open, typed, rest].concat();
        // At the start of a line these would open a code block.
        if !open.is_empty() && (start.starts_with("```") || start.starts_with("~~~")) {
            return (String::new(), String::new());
        }
        (close, open)
    }

    /// Whether a place is inside some symbols, an image or a character code, on the line under a
    /// table's headings, or before the symbols that open some code or frontmatter. Hidden mode has
    /// no such place. More spaces after a marker's own aren't inside it.
    fn is_only_in_source(&self, offset: usize) -> bool {
        let block = self.blocks.get(self.block_at(offset));
        let is_apart = block.is_some_and(|block| {
            let is_before = offset == block.source.start && offset < block.content.start;
            block.kind == BlockKind::TableRule || is_before && self.has_fence(block)
        });
        let line_start = markdown::line_start(&self.text, offset);
        let line = self.text.get(line_start..offset).unwrap_or("");
        let is_after_marks = line.ends_with([' ', '\t']) && {
            let lead = block.map_or(String::new(), |block| self.indentation(&block.containers));
            let has_marker = line.contains(|character| !matches!(character, ' ' | '\t' | '>'));
            let width = |text: &str| markdown::column(text, text.len());
            has_marker || width(line) >= width(&lead)
        };
        let is_inside = |span: &Span| {
            let rest = self.text.get(offset..span.source.end).unwrap_or("");
            let is_past = is_after_marks && rest.chars().all(|rest| matches!(rest, ' ' | '\t'));
            span.shown != Shown::Text && span.source.start < offset && !is_past
        };
        is_apart || self.span_at(offset).is_some_and(is_inside)
    }

    /// Whether a place is in lines that a closing `---` would make frontmatter.
    fn is_in_open_properties(&self, offset: usize) -> bool {
        let first_end = markdown::line_end(&self.text, 0);
        let first = self.text.get(..first_end).unwrap_or("");
        let is_closed =
            self.blocks.first().map(|block| &block.kind) == Some(&BlockKind::Properties);
        let end = markdown::line_end(&self.text, offset);
        let below = self.text.get(first_end..end).unwrap_or("");
        let below = below.replace("\r\n", "\n");
        let mut lines = below.split(['\n', '\r']).skip(1);
        let is_below = first_end <= offset && lines.all(|line| !line.trim().is_empty());
        first.trim_end() == "---" && !is_closed && is_below
    }

    /// What a line below starts with, if a place is at the end of a row of a table or of a line that
    /// starts with a pipe, which can become one.
    fn lead_below_row(&self, offset: usize) -> Option<String> {
        let start = markdown::line_start(&self.text, offset);
        let block = self.blocks.get(self.block_at(start))?;
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let is_row = is_cell(block) || block.kind == BlockKind::TableRule;
        let starts_here = |container: &&Container| {
            container.kind != ContainerKind::Table && starts_in(container, block)
        };
        let last = block.containers.iter().rfind(starts_here);
        let row_start = match last.filter(|_| start == block.source.start) {
            Some(last) => markdown::skip_item_marker(&self.text, last.source.start, &last.kind),
            None => markdown::skip_line_prefix(&self.text, start, &block.containers),
        };
        let row = self.text.get(row_start..offset)?;
        let has_pipe = row.trim_start().starts_with('|');
        let is_row = is_row || has_pipe && can_join(block) && !is_heading;
        let is_end = offset == markdown::line_end(&self.text, offset);
        let lead = self.text.get(start..row_start)?;
        (is_row && is_end).then(|| blank_markers(lead, start, block))
    }

    /// Whether a place is after the symbols that close some code or frontmatter.
    pub fn is_after_fence(&self, offset: usize) -> bool {
        let block = self.blocks.get(self.block_at(offset));
        block.is_some_and(|block| {
            let is_end = offset == block.source.end && block.content.end < offset;
            let fence = || self.fence(block);
            let is_closed = block.kind == BlockKind::Properties
                || fence().is_some_and(|fence| fence.close.is_some());
            is_end && is_closed
        })
    }

    fn has_fence(&self, block: &Block) -> bool {
        block.kind == BlockKind::Properties || self.fence(block).is_some()
    }

    /// Makes a change that takes back a new line.
    pub fn take_back(change: &Change, place: usize, formats: Option<Formats>) -> Replacement {
        let edits = change.edits.iter();
        Replacement {
            edits: edits
                .map(|edit| (edit.range.clone(), edit.text.clone()))
                .collect(),
            cursor: place,
            substitution: None,
            formats,
        }
    }

    /// The ways to write the symbols around some text, from the plainest change on.
    fn frames(&self, plan: &Plan, typed: Typed<'_>) -> Vec<Frame> {
        let places = self.places_for_blanks(plan);
        let set_apart = self.places_set_apart(plan, &places);
        let mut blanks = subsets(places);
        blanks.sort_by_key(|blanks| {
            let is_missing = |place: &&usize| !blanks.contains(place);
            set_apart.iter().filter(is_missing).count()
        });
        // The line that a line break starts needs the symbols of the quotes and list items it's in.
        let first = if matches!(typed, Typed::LineBreak(_)) {
            [Symbols::Own, Symbols::Plain, Symbols::Left]
        } else {
            [Symbols::Left, Symbols::Own, Symbols::Plain]
        };
        let all = [&first[..], &[Symbols::Spaced, Symbols::Apart]].concat();
        let layout = Layout::new(plan);
        let mut frames = Vec::new();
        for codes in &subsets(self.places_for_codes(plan)) {
            for blanks in &blanks {
                for &symbols in &all {
                    if symbols == Symbols::Left && plan.is_short {
                        continue;
                    }
                    let frame = self.frame(&layout, symbols, codes, blanks);
                    if !frames.contains(&frame) {
                        frames.push(frame);
                    }
                }
            }
        }
        frames
    }

    fn rewrite_in<'a>(
        &self,
        plan: &'a Plan,
        frame: &'a Frame,
        leeway: Leeway,
        needs_leeway: &'a Cell<bool>,
    ) -> Rewrite<'a> {
        let mut wanted = plan.wanted.clone();
        for (index, text) in &frame.texts {
            if let Some(atom) = wanted.atoms.get_mut(*index) {
                atom.text.clone_from(text);
            }
        }
        let blocks = self.blocks.range(plan.region.clone());
        let mut blocks = blocks.into_iter().flatten();
        let first = blocks.next();
        let last = blocks.next_back().or(first);
        let start = first.map_or(0, |block| block.source.start);
        let end = last.map_or(start, |block| block.source.end);
        Rewrite {
            plan,
            frame,
            source: start..end,
            wanted,
            leeway,
            needs_leeway,
        }
    }

    fn write<'a>(
        &self,
        rewrite: &Rewrite<'a>,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Formats,
    ) -> Option<Replacement> {
        let (draft, removed) = (&rewrite.plan.draft, &rewrite.plan.removed);
        let link = rewrite.plan.link;
        let is_as_wanted = |place: &Stop| place.formats == formats && place.link == link;
        let at = |offset| Stop {
            offset,
            formats,
            link,
        };
        let places = match draft.source_of(removed.start) {
            Some(source) if !removed.is_empty() => vec![at(source.start)],
            _ => draft.stops_before(removed.start).collect(),
        };
        let (first, rest): (Vec<Stop>, Vec<Stop>) =
            places.into_iter().partition(|place| is_as_wanted(place));
        let mut attempts = first.iter().chain(&rest).filter_map(|place| {
            let gaps = rewrite.gaps(&self.text, removed, place.offset);
            let written = rewrite.write(&gaps, &BTreeSet::new());
            let attempt = self.attempt(rewrite, &rewrite.wanted, written, true).ok()?;
            Some((rewrite.clone(), gaps, attempt))
        });
        let mut without_spaces = None;
        let kept = attempts.find_map(|found| match self.lost_spaces(rewrite, &found.2) {
            0 => Some(found),
            lost => {
                without_spaces.get_or_insert((lost, found));
                None
            }
        });
        let (rewrite, gaps, literal) = match kept {
            Some(found) => found,
            None => {
                let mut stops = draft.stops_before(removed.start);
                let place = stops.find(is_as_wanted);
                let place = place.map_or(range.start, |place| place.offset);
                let write = |rewrite: Rewrite<'a>| {
                    let gaps = rewrite.gaps(&self.text, removed, place);
                    let (attempt, loss) = self.rewrite(&rewrite, &gaps, false)?;
                    Some((rewrite, gaps, attempt, loss))
                };
                let mut written = write(rewrite.clone());
                let loss = |(rewrite, _, attempt, loss): &(Rewrite<'_>, _, Attempt, Loss)| {
                    (*loss, self.lost_spaces(rewrite, attempt))
                };
                let nothing = (Loss::default(), 0);
                if written
                    .as_ref()
                    .is_none_or(|written| loss(written) != nothing)
                {
                    let other = rewrite.leave_spaces().and_then(write);
                    let all = written.into_iter().chain(other);
                    written = all.min_by_key(loss);
                }
                let best = written.as_ref().map(loss);
                let is_better = |lost| best.is_some_and(|best| best < (Loss::default(), lost));
                match without_spaces.filter(|(lost, _)| !is_better(*lost)) {
                    Some((_, found)) => found,
                    None => {
                        let (rewrite, gaps, attempt, _) = written?;
                        (rewrite, gaps, attempt)
                    }
                }
            }
        };

        let substitution = match typed {
            Typed::Text(key) => self.finish(&rewrite, &gaps, key, &literal),
            _ => None,
        };
        let last = rewrite.plan.typed.end.checked_sub(1);
        let is_break = |last: &usize| {
            let atom = rewrite.wanted.atoms.get(*last);
            atom.is_some_and(Atom::is_break)
        };
        // A list item can have more than one space after its marker, and the text is after those.
        let written = last.filter(is_break).and_then(|last| {
            let below = rewrite.wanted.atoms.get(last + 1..)?;
            let text = below.iter().position(|atom| !atom.is_hidden);
            let written = literal.written.atoms.get(last + text.unwrap_or(0))?;
            rewrite.in_section(written.as_ref()?)
        });
        let cursor = written.or_else(|| literal.atoms.get(last?).cloned());
        let substitution = substitution.map(|(finished, cursor)| {
            let edits = edits(&literal.written, &finished, rewrite.source.start);
            (edits, cursor)
        });
        let start = rewrite.source.start + rewrite.frame.lead.len();
        let edits = rewrite.edits(&self.text, &literal.written)?;
        Some(Replacement {
            edits,
            cursor: cursor.map_or(start, |atom| atom.end),
            substitution,
            formats: Some(formats),
        })
    }

    /// How many spaces in the middle of formatting or a link don't have it. The ones before new
    /// text that only get its formatting now can do without.
    fn lost_spaces(&self, rewrite: &Rewrite<'_>, attempt: &Attempt) -> usize {
        let plan = rewrite.plan;
        let wanted = &plan.wanted;
        let after = self.with_region(rewrite, &attempt.written);
        let is_lost = |(index, atom): &(usize, &Range<usize>)| {
            let formats = wanted.formats_inside(*index);
            let old = plan.draft.atoms.get(*index);
            let old = old.filter(|_| plan.spaces.contains(index));
            let formats = old.map_or(formats, |old| old.formats.intersection(formats));
            let link = wanted.link_inside(*index);
            (formats != Formats::default() || link.is_some())
                && after.span_at(atom.start).is_some_and(|span| {
                    formats.without_all(span.formats).count() > 0
                        || link.is_some() && span.link.is_none()
                })
        };
        attempt.atoms.iter().enumerate().filter(is_lost).count()
    }

    /// The markdown as it was typed, if that makes the parser read what ends at the cursor as
    /// formatting, a link or something else that hides its symbols. Also returns the cursor.
    fn finish(
        &self,
        rewrite: &Rewrite<'_>,
        gaps: &[String],
        key: &str,
        literal: &Attempt,
    ) -> Option<(Written, usize)> {
        let typed = &rewrite.plan.typed;
        let wanted = &rewrite.wanted;
        let last = typed.end.checked_sub(1)?;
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
            let close = run_before(typed.end);
            let mut end = typed.end - close;
            while run_before(end) != close {
                end = end.checked_sub(run_before(end).max(1))?;
            }
            bare.extend(end - close..end);
            bare.extend(typed.end - close..typed.end);
        }
        let written = rewrite.write_with(gaps, |index, atom| {
            if bare.contains(&index) {
                atom.shown.clone()
            } else {
                atom.text.clone()
            }
        });
        let after = self.with_region(rewrite, &written);
        let blocks = self.blocks_in_region(rewrite, &after, &written)?;
        if !blocks.iter().map(shape).eq(literal.blocks.iter().cloned()) {
            return None;
        }
        let actual = Inline::new(&after.text, &blocks)?;
        let cursor = rewrite.in_section(written.atoms.get(last)?.as_ref()?)?.end;
        let start = after.construct_before(cursor)?;
        let is_first = |atom: &Option<Range<usize>>| {
            let place = atom.as_ref().and_then(|atom| rewrite.in_section(atom));
            place.is_some_and(|place| place.start == start)
        };
        let first = written.atoms.iter().position(is_first)?;
        // `()` after a footnote reference would make a link of it.
        let mut taken = wanted.atoms.get(first..typed.start.max(first))?.iter();
        let takes_note = taken.any(|atom| {
            atom.kind == AtomKind::Object && inline::reference_label(&atom.text).is_some()
        });
        let is_half_done = first
            .checked_sub(1)
            .and_then(|before| wanted.atoms.get(before))
            .is_some_and(|before| before.shown == key);
        let shorter = wanted.atoms.len().checked_sub(actual.atoms.len())?;
        let is_only_change = (0..first).all(|index| is_same_atom(wanted, index, &actual, index))
            && (typed.end..wanted.atoms.len()).all(|index| {
                let moved = index.checked_sub(shorter);
                moved.is_some_and(|moved| is_same_atom(wanted, index, &actual, moved))
            });
        let end = actual.index_at(cursor);
        let is_done = shorter > 0 && end + shorter == typed.end;
        let mut finished = actual.atoms.get(first..end)?.iter();
        let has_code_break = finished.any(|atom| atom.is_break() && atom.is_code());
        (is_done && !is_half_done && !takes_note && is_only_change && !has_code_break)
            .then_some((written, cursor))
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
    /// further away get in the way, it writes all of the blocks that change again.
    fn rewrite(
        &self,
        rewrite: &Rewrite<'_>,
        gaps: &[String],
        is_exact: bool,
    ) -> Option<(Attempt, Loss)> {
        let stretch = rewrite.wanted.formatted_stretch(&rewrite.plan.added);
        let count = if rewrite.plan.only_moves() { 1 } else { 2 };
        let stretches = [stretch, rewrite.plan.changed_atoms()].into_iter();
        stretches
            .take(count)
            .find_map(|stretch| self.rewrite_stretch(rewrite, gaps, stretch, is_exact))
    }

    /// The parser has the last word. Where it reads some of the writer's own characters as
    /// symbols, they get a backslash.
    fn rewrite_stretch(
        &self,
        rewrite: &Rewrite<'_>,
        gaps: &[String],
        stretch: Range<usize>,
        is_exact: bool,
    ) -> Option<(Attempt, Loss)> {
        let placed = symbols::place(
            &rewrite.wanted,
            &stretch,
            &rewrite.plan.typed,
            is_exact,
            &mut self.placed.borrow_mut(),
        )?;
        let loss = placed.loss;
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
        let mut wider = [stretch, rewrite.plan.changed_atoms()].into_iter();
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

    pub fn with_edits(&self, edits: &Edits) -> Self {
        Self::of(self.parsed.with_text(self.text_with(edits)))
    }

    pub fn text_with(&self, edits: &Edits) -> String {
        let mut text = String::new();
        let mut end = 0;
        for (range, new) in edits {
            text.push_str(self.text.get(end..range.start).unwrap_or(""));
            text.push_str(new);
            end = range.end;
        }
        text.push_str(self.text.get(end..).unwrap_or(""));
        text
    }

    fn with_region(&self, rewrite: &Rewrite<'_>, written: &Written) -> Rc<Self> {
        let edits = vec![(rewrite.source.clone(), written.text.clone())];
        let mut tried = self.tried.borrow_mut();
        let section = tried
            .entry(edits)
            .or_insert_with_key(|edits| Rc::new(self.with_edits(edits)));
        Rc::clone(section)
    }

    /// Parses some markdown in place of a region, and compares what it shows with what it should.
    ///
    /// If they differ, it returns the atoms that the parser reads as the start of a symbol. Raw
    /// HTML and math look the same as text, but only what the writer typed can turn text into them.
    fn attempt(
        &self,
        rewrite: &Rewrite<'_>,
        wanted: &Inline,
        written: Written,
        can_become_literal: bool,
    ) -> Result<Attempt, Vec<usize>> {
        let after = self.with_region(rewrite, &written);
        let find_atoms = || {
            let blocks = self.blocks_in_region(rewrite, &after, &written)?;
            let actual = Inline::new(&after.text, &blocks)?;
            let mut actual = rewrite.without_padding(actual, &written);
            actual.match_indentation(wanted);
            let mut becomes_source = false;
            let shows_text = wanted.atoms.len() == actual.atoms.len()
                && (0..wanted.atoms.len()).all(|index| {
                    // Raw HTML that starts a block shows as it is.
                    let is_source = || {
                        let atoms = wanted.atoms.get(index).zip(actual.atoms.get(index));
                        atoms.is_some_and(|(wanted, actual)| {
                            actual.kind == AtomKind::Fixed && wanted.shown == actual.shown
                        })
                    };
                    let becomes_literal = || {
                        let is_literal = |inline: &Inline| -> Option<bool> {
                            Some(inline.atoms.get(index)?.literal.is_some())
                        };
                        is_literal(wanted) == Some(false) && is_literal(&actual) == Some(true)
                    };
                    let is_same = is_same_atom(wanted, index, &actual, index);
                    let is_raw = wanted.atoms.get(index);
                    let is_raw = is_raw.is_some_and(|atom| atom.literal.is_some());
                    becomes_source |= !is_same && !is_raw;
                    (is_same || is_source()) && (can_become_literal || !becomes_literal())
                });
            let is_same = shows_text
                && (rewrite.leeway > Leeway::None || !self.joins_moved_list(rewrite.plan, &after))
                && (rewrite.leeway == Leeway::Blocks
                    && !turns_into_code(rewrite.plan, &actual, &blocks)
                    || !becomes_source && self.has_pieces(rewrite, &actual, &after, &blocks));
            if shows_text && !is_same {
                rewrite.needs_leeway.set(true);
            }
            let atoms = actual.atoms.into_iter().map(|atom| atom.source);
            let atoms = is_same.then(|| atoms.collect::<Option<Vec<_>>>())??;
            Some((atoms, blocks.iter().map(shape).collect()))
        };
        if let Some((atoms, blocks)) = find_atoms() {
            return Ok(Attempt {
                written,
                atoms,
                blocks,
            });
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

    /// The blocks that some markdown makes of a region, without the blank lines that the frame adds.
    /// Returns `None` if any other block changes.
    fn blocks_in_region(
        &self,
        rewrite: &Rewrite<'_>,
        after: &Self,
        written: &Written,
    ) -> Option<Vec<Block>> {
        let region = &rewrite.plan.region;
        let plan = rewrite.plan;
        let starts_below =
            |container: &Container| self.starts_in_piece(plan, plan.pieces.len(), container);
        if !self.is_rest_same(region, after, starts_below) {
            return None;
        }
        let blocks_after = self.blocks.len().checked_sub(region.end)?;
        let end = after.blocks.len().checked_sub(blocks_after)?;
        let changed = after.blocks.range(region.start..end)?;
        let frame = rewrite.frame;
        let atoms = frame.blank_breaks.iter();
        let breaks = atoms.filter_map(|index| written.atoms.get(*index)?.clone());
        let length = written.text.len();
        let before = frame.has_blank_before.then_some(0..frame.lead.len());
        let after = frame
            .has_blank_after
            .then_some(length - frame.trail.len()..length);
        let symbols = breaks.chain(before).chain(after);
        let symbols: Vec<Range<usize>> = symbols
            .filter_map(|symbols| rewrite.in_section(&symbols))
            .collect();
        let is_added = |block: &Block| {
            block.kind == BlockKind::Blank
                && symbols.iter().any(|symbols| {
                    symbols.start <= block.source.start && block.source.end <= symbols.end
                })
        };
        let blocks: Vec<Block> = changed
            .clone()
            .filter(|block| !is_added(block))
            .cloned()
            .collect();
        (blocks.len() + symbols.len() == changed.len()).then_some(blocks)
    }

    /// Whether the blocks outside a region are the same in other markdown. The first one below has
    /// to start the list items it's in if `starts_below` says so. Quotes beside each other look
    /// like one, so they can become one, and the other way around.
    fn is_rest_same(
        &self,
        region: &Range<usize>,
        after: &Self,
        starts_below: impl Fn(&Container) -> bool,
    ) -> bool {
        let same = || {
            let blocks_after = self.blocks.len().checked_sub(region.end)?;
            let end = after.blocks.len().checked_sub(blocks_after)?;
            let (above, below) = self.blocks.shared_with(&after.blocks);
            let above = above.min(region.start);
            let below = below.min(blocks_after);
            let old = self.blocks.range(above..region.start)?;
            let mut unshared_above = old.zip(after.blocks.range(above..)?);
            let old = self.blocks.range(region.end..self.blocks.len() - below)?;
            let new = after.blocks.range(end..after.blocks.len() - below)?;
            let mut unshared_below = old.zip(new);
            let next = self.next_shown(region.end);
            let below = self
                .blocks
                .get(next)
                .map_or(&[][..], |block| &block.containers);
            let place = end + next - region.end;
            let containers = after.blocks.get(place);
            let containers = containers.map_or(&[][..], |block| &block.containers);
            let mut pairs = below.iter().zip(containers);
            // Which spaces of a blank line are indentation depends on the list item it's in.
            let is_same_line = |old: &Block, new: &Block| {
                is_blank(old) && is_blank(new) && old.source.len() == new.source.len()
            };
            let is_same = |(old, new)| {
                is_same_block(old, new)
                    || self.loses_note(old, after, new)
                    || self.loses_link(old, after, new)
                    || is_same_line(old, new) && is_same_kind(old, new)
            };
            Some(
                region.start <= end
                    && unshared_above.all(is_same)
                    && unshared_below.all(is_same)
                    && pairs.all(|(old, new)| {
                        !has_marker(old) || starts_below(old) == after.starts_at(place, new)
                    }),
            )
        };
        same().unwrap_or(false)
    }

    /// Whether a block that an edit didn't touch differs only in a reference to a footnote that's
    /// gone, which is text now.
    fn loses_note(&self, old: &Block, after: &Self, new: &Block) -> bool {
        let labels = old.spans.iter().filter_map(|span| {
            let source = self.text.get(span.source.clone())?;
            inline::reference_label(source).filter(|_| span.kind == RunKind::FootnoteReference)
        });
        let mut labels = labels.peekable();
        labels.peek().is_some() && is_same_kind(old, new) && {
            let kept = footnotes(after.blocks.iter().map(|block| &block.containers));
            labels.any(|label| !kept.contains(&label))
        }
    }

    /// Whether a block that an edit didn't touch differs only in a link whose definition is gone,
    /// which is text now.
    fn loses_link(&self, old: &Block, after: &Self, new: &Block) -> bool {
        let mut references = old.references.iter().flatten().peekable();
        references.peek().is_some()
            && is_same_kind(old, new)
            && self.text.get(old.source.clone()) == after.text.get(new.source.clone())
            && references.any(|reference| !after.defines(&reference.label))
    }

    /// The first block from some place on that isn't a blank line.
    pub fn next_shown(&self, index: usize) -> usize {
        let rest = self.blocks.iter().skip(index);
        index + rest.take_while(|block| is_blank(block)).count()
    }

    /// Whether some blocks are what a plan says.
    fn has_pieces(
        &self,
        rewrite: &Rewrite<'_>,
        actual: &Inline,
        after: &Self,
        blocks: &[Block],
    ) -> bool {
        let plan = rewrite.plan;
        let breaks = plan.wanted.atoms.iter().zip(&actual.atoms);
        let breaks = breaks.filter(|(wanted, _)| wanted.kind == AtomKind::BlockBreak);
        let joined: Vec<bool> = breaks
            .map(|(_, line_break)| line_break.kind != AtomKind::BlockBreak)
            .collect();
        let is_joined = |index: usize| joined.get(index).copied().unwrap_or(false);
        let mut blocks = blocks.iter();
        let mut current = blocks.next();
        let is_right = plan.pieces.iter().enumerate().all(|(index, piece)| {
            let is_joined_above = index.checked_sub(1).is_some_and(is_joined);
            if index > 0 && !is_joined_above {
                current = blocks.next();
            }
            // A line with nothing but symbols on it is still part of its block.
            let is_line = piece.is_blank()
                && is_joined(index)
                && (piece.is_old_line || rewrite.leeway >= Leeway::Symbols);
            current.is_some_and(|block| {
                is_line || self.is_piece(plan, index, is_joined_above, after, block)
            })
        });
        is_right && blocks.next().is_none()
    }

    /// `is_joined` says whether the piece is in the same block as the one above.
    fn is_piece(
        &self,
        plan: &Plan,
        index: usize,
        is_joined: bool,
        after: &Self,
        block: &Block,
    ) -> bool {
        let Some(piece) = plan.pieces.get(index) else {
            return false;
        };
        if is_joined && !piece.can_join {
            return false;
        }
        if piece.kind == BlockKind::Blank {
            let is_shown = |container: &&Container| {
                matches!(
                    container.kind,
                    ContainerKind::Quote | ContainerKind::Footnote { .. }
                )
            };
            let depth = |containers: &[Container]| containers.iter().filter(is_shown).count();
            let (most, actual) = (depth(&piece.containers), depth(&block.containers));
            // A blank line can be in a footnote without the indentation that text needs there.
            let is_footnote =
                |container: &Container| matches!(container.kind, ContainerKind::Footnote { .. });
            let line = after.text.get(block.source.clone()).unwrap_or("");
            let has_room = !piece.is_new
                || !piece.containers.iter().any(is_footnote)
                || line.ends_with([' ', '\t']);
            let is_in_place = !piece.is_new && !piece.is_moved
                || actual == most && has_room
                || piece.can_leave && actual < most;
            return is_joined || is_blank(block) && is_in_place;
        }
        // A paragraph with only raw HTML is a block of that in markdown, and shows the same.
        let mut atoms = plan.atoms_of(index);
        let becomes_raw = piece.kind == BlockKind::Paragraph
            && block.kind == BlockKind::Source
            && atoms.all(|(_, atom)| atom.literal.is_some());
        if !is_kind(&piece.kind, &block.kind) && !becomes_raw {
            return false;
        }
        let place = after
            .blocks
            .partition_point(|before| before.source.start < block.source.start);
        let starts = |container: &Container| after.starts_at(place, container);
        // Markdown counts the items below the first one of a list itself.
        let above = after
            .blocks
            .iter()
            .take(place)
            .rfind(|above| !is_blank(above));
        let is_counted = |depth: usize, container: &Container| {
            let above = above.and_then(|above| above.containers.get(depth));
            above.is_some_and(|above| match (&above.kind, &container.kind) {
                (
                    ContainerKind::Item {
                        number: Some(above),
                        ..
                    },
                    ContainerKind::Item {
                        number: Some(number),
                        ..
                    },
                ) => above + 1 == *number,
                _ => false,
            })
        };
        let has_same_number = piece.is_changed && !piece.is_new;
        let is_part_of = |containers: &[Container]| {
            let mut pairs = containers.iter().zip(&block.containers).enumerate();
            containers.len() >= block.containers.len()
                && pairs.all(|(depth, (first, second))| {
                    let has_same_number = has_same_number
                        && !is_counted(depth, second)
                        && plan.sets_number(self, first);
                    is_container(&first.kind, &second.kind, has_same_number)
                })
        };
        if piece.is_new {
            let mut containers = block.containers.iter();
            let has_marker = containers.any(|container| has_marker(container) && starts(container));
            let mut beside = self.containers_beside(plan, index);
            return is_joined || !has_marker && beside.any(is_part_of);
        }
        let mut pairs = piece.containers.iter().zip(&block.containers);
        let starts_piece = |container: &Container| self.starts_in_piece(plan, index, container);
        let mut containers = piece.containers.iter();
        if is_joined && containers.any(|container| has_marker(container) && starts_piece(container))
        {
            return false;
        }
        is_part_of(&piece.containers)
            && (piece.can_leave || piece.containers.len() == block.containers.len())
            && (is_joined
                || pairs.all(|(wanted, container)| {
                    !has_marker(wanted) || starts_piece(wanted) == starts(container)
                }))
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

    /// Makes some blocks what a plan says. `gaps` has the symbols before each wanted atom, and after
    /// the last.
    pub fn write_blocks(&self, plan: &Plan, gaps: &[String]) -> Option<WrittenBlocks> {
        let layout = Layout::new(plan);
        [Symbols::Plain, Symbols::Apart]
            .into_iter()
            .find_map(|symbols| {
                let frame = self.frame(&layout, symbols, &[], &[]);
                let needs_leeway = Cell::new(false);
                let rewrite = self.rewrite_in(plan, &frame, Leeway::None, &needs_leeway);
                let written = rewrite.write(gaps, &BTreeSet::new());
                let attempt = match self.attempt(&rewrite, &rewrite.wanted, written, false) {
                    Ok(attempt) => attempt,
                    Err(_) => self.rewrite(&rewrite, gaps, true)?.0,
                };
                let written = attempt.written;
                let edits = rewrite.edits(&self.text, &written)?;
                let atoms = written.atoms.iter().flatten();
                let atoms = atoms.map(|atom| rewrite.in_section(atom));
                let atoms: Vec<Range<usize>> = atoms.collect::<Option<_>>()?;
                let breaks = plan.wanted.atoms.iter().zip(&atoms);
                let breaks = breaks.filter(|(atom, _)| atom.kind == AtomKind::BlockBreak);
                let first = rewrite.source.start + frame.lead.len();
                let starts = [first]
                    .into_iter()
                    .chain(breaks.map(|(_, place)| place.end));
                Some(WrittenBlocks {
                    edits,
                    text: self.with_region(&rewrite, &written).text.clone(),
                    starts: starts.collect(),
                    atoms,
                })
            })
    }

    /// The block and the atoms of the link that a cursor is in or touches, with its address.
    pub fn link_at(&self, offset: usize) -> Option<(usize, Range<usize>, Link)> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        if !block.holds_formatting() {
            return None;
        }
        let inline = self.inline(&(index..index + 1))?;
        let at = inline.index_at(offset);
        let before = at
            .checked_sub(1)
            .and_then(|before| inline.atoms.get(before));
        let after = inline.atoms.get(at);
        let link = [before, after]
            .into_iter()
            .flatten()
            .find_map(|atom| atom.link)?;
        let found = inline.links.get(link)?;
        if found.is_address {
            return None;
        }
        let is_in = |atom: &Atom| atom.link == Some(link);
        let start = inline.atoms.iter().position(is_in)?;
        let end = inline.atoms.iter().rposition(is_in)? + 1;
        Some((index, start..end, found.link.clone()))
    }

    /// Where the link that an offset is inside ends, with its symbols.
    pub fn link_end_around(&self, offset: usize) -> Option<usize> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        if !block.holds_formatting() {
            return None;
        }
        let inline = self.inline(&(index..index + 1))?;
        let mut links = inline.links.iter().map(|link| &link.source);
        let around = links.find(|source| source.start < offset && offset < source.end)?;
        Some(around.end)
    }

    /// The address of the first link in a range, or of the one a cursor touches.
    pub fn first_link(&self, range: &Range<usize>) -> Option<Link> {
        if range.is_empty() {
            return self.link_at(range.start).map(|(_, _, link)| link);
        }
        self.formatted_blocks(range).find_map(|(_, inline, atoms)| {
            let mut selected = inline.atoms.get(atoms)?.iter();
            let link = selected.find_map(|atom| atom.link)?;
            let link = inline.links.get(link)?;
            (!link.is_address).then(|| link.link.clone())
        })
    }

    /// Makes the selected text a link to an address, or takes the links off it without one. Spaces
    /// at either end stay outside. Also returns where the text is afterwards.
    ///
    /// Returns `None` if markdown can't say it for a block that has to change. The edits are empty if
    /// no block has to.
    pub fn set_link(
        &self,
        range: &Range<usize>,
        address: Option<&str>,
    ) -> Option<(Edits, Range<usize>)> {
        let mut edits: Edits = Vec::new();
        let mut start = range.start;
        let mut end = None;
        let blocks: Vec<_> = self.formatted_blocks(range).collect();
        let first = self.blocks_in(range).start;
        let last = self.block_at(range.end);
        for (index, draft, atoms) in blocks {
            let Linked::Changed(block_edits, written) =
                self.link_atoms(index, &draft, atoms, address)?
            else {
                continue;
            };
            let removed: usize = edits.iter().map(|(range, _)| range.len()).sum();
            let added: usize = edits.iter().map(|(_, text)| text.len()).sum();
            let moved = |offset: usize| (offset + added).saturating_sub(removed);
            if index == first {
                start = moved(written.start);
            }
            if index == last {
                end = Some(moved(written.end));
            }
            edits.extend(block_edits);
        }
        let removed: usize = edits.iter().map(|(range, _)| range.len()).sum();
        let added: usize = edits.iter().map(|(_, text)| text.len()).sum();
        let end = end.unwrap_or((range.end + added).saturating_sub(removed));
        Some((edits, start..end))
    }

    /// Gives some atoms of a block a link, or takes theirs off.
    ///
    /// Returns `None` if markdown can't say it.
    pub fn link_atoms(
        &self,
        index: usize,
        draft: &Inline,
        atoms: Range<usize>,
        address: Option<&str>,
    ) -> Option<Linked> {
        let selected = draft.atoms.get(atoms.clone())?;
        let Some(first) = selected.iter().position(|atom| !atom.is_space()) else {
            return Some(Linked::Unchanged);
        };
        let last = selected.iter().rposition(|atom| !atom.is_space())?;
        let atoms = atoms.start + first..atoms.start + last + 1;
        let selected = draft.atoms.get(atoms.clone())?;
        let mut wanted = draft.clone();
        let link = match address {
            Some(address) => {
                if selected.iter().any(|atom| atom.literal.is_some()) {
                    return None;
                }
                let mut own = selected.iter().filter_map(|atom| atom.link);
                let own = own.find_map(|own| draft.links.get(own).filter(|own| !own.is_address));
                let title = own.map_or("", |own| own.link.title.as_str());
                wanted.links.push(InlineLink::to(address, title)?);
                Some(wanted.links.len() - 1)
            }
            None => None,
        };
        let is_same = selected.iter().all(|atom| {
            let own = atom.link.and_then(|own| draft.links.get(own));
            match (own, address) {
                (Some(own), Some(address)) => !own.is_address && own.link.address == address,
                (own, None) => own.is_none_or(|own| own.is_address),
                (None, Some(_)) => false,
            }
        });
        if is_same {
            return Some(Linked::Unchanged);
        }
        for atom in wanted.atoms.get_mut(atoms.clone())? {
            let is_address = atom
                .link
                .and_then(|own| draft.links.get(own))
                .is_some_and(|own| own.is_address);
            if !is_address {
                atom.link = link;
            }
        }
        let plan = self.plan_to_format(index..index + 1, wanted, atoms.clone())?;
        let frame = self.frame(&Layout::new(&plan), Symbols::Left, &[], &[]);
        let needs_leeway = Cell::new(false);
        let rewrite = self.rewrite_in(&plan, &frame, Leeway::None, &needs_leeway);
        let gaps = rewrite.gaps(&self.text, &(0..0), 0);
        let (attempt, _) = self.rewrite(&rewrite, &gaps, true)?;
        let start = attempt.atoms.get(atoms.start)?.start;
        let end = attempt.atoms.get(atoms.end.checked_sub(1)?)?.end;
        let edits = rewrite.edits(&self.text, &attempt.written)?;
        Some(Linked::Changed(edits, start..end))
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
            let mut wanted = draft.clone();
            wanted.set_format(&atoms, format, is_on);
            let selected = draft.atoms.iter().enumerate().skip(atoms.start);
            let is_wrong = |(index, atom): (usize, &Atom)| {
                atom.formats.contains(format) != is_on
                    && (atom.counts_for(format) || wanted.formats_inside(index).contains(format))
            };
            if !selected.take(atoms.len()).any(is_wrong) {
                continue;
            }
            let plan = self.plan_to_format(index..index + 1, wanted, atoms.clone())?;
            let frame = self.frame(&Layout::new(&plan), Symbols::Left, &[], &[]);
            let needs_leeway = Cell::new(false);
            let rewrite = self.rewrite_in(&plan, &frame, Leeway::None, &needs_leeway);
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

/// What giving some text of a block a link, or taking its links off, comes to.
pub enum Linked {
    /// The text has that link or none already, or all of it is spaces.
    Unchanged,
    /// The edits, and where the text is after them, before the edits of other blocks.
    Changed(Edits, Range<usize>),
}

impl Rewrite<'_> {
    /// Leaves out the spaces that the frame has on a blank line.
    fn without_padding(&self, mut inline: Inline, written: &Written) -> Inline {
        let breaks = self.wanted.atoms.iter().zip(&written.atoms);
        let breaks = breaks.filter(|(atom, _)| atom.kind == AtomKind::BlockBreak);
        let leads = breaks.map(|(_, line_break)| line_break.clone());
        let leads = [Some(0..self.frame.lead.len())].into_iter().chain(leads);
        let pieces = self.plan.pieces.iter().zip(leads);
        let padded = pieces.filter(|(piece, _)| piece.is_blank());
        let padded = padded.filter_map(|(_, lead)| self.in_section(&lead?));
        let padded: Vec<Range<usize>> = padded.collect();
        inline.atoms.retain(|atom| {
            let is_in = |lead: &Range<usize>| {
                let source = atom.source.as_ref();
                source.is_some_and(|source| lead.start <= source.start && source.end <= lead.end)
            };
            !atom.is_hidden || !padded.iter().any(is_in)
        });
        inline
    }

    /// The same without formatting on the spaces before the change.
    fn leave_spaces(&self) -> Option<Self> {
        if self.plan.spaces.is_empty() {
            return None;
        }
        let mut simpler = self.clone();
        let spaces = simpler.wanted.atoms.iter_mut().skip(self.plan.spaces.start);
        for atom in spaces.take(self.plan.spaces.len()) {
            atom.formats = Formats::default();
        }
        Some(simpler)
    }

    /// What is before each wanted atom, and after the last, if nothing changes but the atoms.
    ///
    /// New atoms go at `place`. What was around the removed ones stays.
    fn gaps(&self, text: &str, removed: &Range<usize>, place: usize) -> Vec<String> {
        let draft = &self.plan.draft;
        let gaps = draft.gaps();
        let part = |range: Range<usize>| text.get(range).unwrap_or("");
        let own = |gap: &Range<usize>| part(gap.clone()).to_string();
        let changed = gaps.get(removed.start..=removed.end).unwrap_or(&[]);
        let before = changed
            .iter()
            .map(|gap| part(gap.start..gap.end.min(place).max(gap.start)));
        let after = changed
            .iter()
            .map(|gap| part(gap.start.max(place).min(gap.end)..gap.end));
        let new = removed.end + self.wanted.atoms.len() - draft.atoms.len();
        let count = new.saturating_sub(removed.start);
        let mut around: Vec<String> = vec![String::new(); count + 1];
        if let Some(first) = around.first_mut() {
            first.extend(before);
        }
        let start = self.plan.typed.start.saturating_sub(removed.start);
        for (gap, own) in around.iter_mut().skip(start).zip(self.plan.gaps()) {
            gap.push_str(own);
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
            text: self.frame.lead.clone(),
            atoms: Vec::with_capacity(self.wanted.atoms.len()),
        };
        let mut atoms = self.wanted.atoms.iter().enumerate();
        for gap in gaps {
            written.text.push_str(gap);
            let Some((index, atom)) = atoms.next() else {
                break;
            };
            let start = written.text.len();
            if atom.is_code() {
                written
                    .text
                    .push_str(atom.code_text(self.wanted.is_in_table));
            } else {
                written.text.push_str(&text_of(index, atom));
            }
            written.atoms.push(Some(start..written.text.len()));
        }
        written.text.push_str(&self.frame.trail);
        written
    }

    fn in_section(&self, range: &Range<usize>) -> Option<Range<usize>> {
        let start = self.source.start;
        Some(start.checked_add(range.start)?..start.checked_add(range.end)?)
    }

    fn edits(&self, text: &str, written: &Written) -> Option<Edits> {
        let start = self.source.start;
        let in_region = |atom: &Atom| {
            let source = atom.source.as_ref()?;
            Some(source.start.checked_sub(start)?..source.end.checked_sub(start)?)
        };
        let draft = Written {
            text: text.get(self.source.clone())?.into(),
            atoms: self.wanted.atoms.iter().map(in_region).collect(),
        };
        Some(edits(&draft, written, start))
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

pub(crate) fn smallest_edit(start: usize, before: &str, after: &str) -> (Range<usize>, String) {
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

/// What a new line starts with if the text that comes after it has the marker of a quote or list item
/// itself, given what it would start with otherwise.
fn lead_before_marker<'a>(
    above: &'a str,
    below: &str,
    added: &'a str,
    containers: &[Container],
) -> Option<&'a str> {
    if brings_quote(below, containers) {
        let lead = added.get(markdown::line_start(added, added.len())..)?;
        let quotes = containers.iter();
        let quotes = quotes.filter(|own| own.kind == ContainerKind::Quote);
        return lead.get(..markdown::after_quotes(lead, quotes.count()).checked_sub(1)?);
    }
    if !brings_item(below, containers) {
        return None;
    }
    // It stays in line with the text before the cursor, and can have its own indentation already.
    let own = above.get(markdown::line_start(above, above.len())..)?;
    let marks = own.len() - own.trim_start_matches(is_mark).len();
    let spaces = below.len() - below.trim_start().len();
    let quotes = own.get(..marks)?.trim_end_matches([' ', '\t']).len();
    own.get(..marks.saturating_sub(spaces).max(quotes))
}

fn is_item(container: &Container) -> bool {
    matches!(container.kind, ContainerKind::Item { .. })
}

fn is_quote(container: &Container) -> bool {
    container.kind == ContainerKind::Quote
}

/// Whether some text for a new line in a list item starts with the marker of another one, however far
/// that's indented.
fn brings_item(line: &str, containers: &[Container]) -> bool {
    containers.last().is_some_and(is_item) && starts_with(line.trim_start(), is_item)
}

/// Whether some text for a new line in a quote starts with a quote's mark.
fn brings_quote(line: &str, containers: &[Container]) -> bool {
    containers.iter().any(is_quote) && starts_with(line, is_quote)
}

fn starts_with(line: &str, is_wanted: fn(&Container) -> bool) -> bool {
    let section = Section::new(line.into());
    let first = section.blocks.first();
    let first = first.and_then(|first| first.containers.first());
    first.is_some_and(is_wanted)
}

/// Whether a character can only be part of a quote's mark or of indentation at the start of a line.
fn is_mark(character: char) -> bool {
    character.is_whitespace() || character == '>'
}

/// The symbols before the text of a line, with spaces for the ones that only one line of a list item
/// or footnote has.
fn blank_markers(lead: &str, line_start: usize, block: &Block) -> String {
    let mut containers = block.containers.iter().rev();
    let label = containers.find(|container| container.kind != ContainerKind::Table);
    let label = label.filter(|container| {
        matches!(container.kind, ContainerKind::Footnote { .. })
            && line_start <= container.source.start
    });
    // Below a footnote's label, the parser wants four spaces, whatever the label.
    let width = label.map_or(usize::MAX, |label| label.source.start - line_start + 4);
    let is_kept = |character: char| matches!(character, '>' | ' ' | '\t');
    let blanked = lead
        .chars()
        .map(|character| if is_kept(character) { character } else { ' ' });
    blanked.take(width).collect()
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
pub(crate) fn stop_at(inline: &Inline, offset: usize, mode: ViewMode) -> Option<Stop> {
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

/// Whether text became part of the code beside it, or code of its own although nothing was typed.
fn turns_into_code(plan: &Plan, actual: &Inline, blocks: &[Block]) -> bool {
    let is_code = |kind: &BlockKind| matches!(kind, BlockKind::Code { .. });
    let breaks = plan.wanted.atoms.iter().zip(&actual.atoms);
    let breaks = breaks.filter(|(wanted, _)| wanted.kind == AtomKind::BlockBreak);
    let pairs = plan.pieces.iter().zip(plan.pieces.iter().skip(1));
    let mut joins = pairs.zip(breaks);
    let count = blocks.iter().filter(|block| is_code(&block.kind)).count();
    let wanted = plan.pieces.iter().filter(|piece| is_code(&piece.kind));
    plan.typed.is_empty() && count > wanted.count()
        || joins.any(|((above, below), (_, line_break))| {
            line_break.kind != AtomKind::BlockBreak
                && is_code(&above.kind) != is_code(&below.kind)
                && !above.is_blank()
                && !below.is_blank()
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
    // The line below shows the same with any indentation.
    let [wanted_break, line_break] =
        [wanted_atom, atom].map(|atom| atom.text.trim_end_matches([' ', '\t']));
    let is_same_break = atom.kind != AtomKind::LineBreak
        || wanted_atom.is_code() == atom.is_code()
            && (wanted_atom.kind != AtomKind::LineBreak || wanted_break == line_break);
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

/// Some text as markdown that can't be a symbol or make a block, unless it starts with a tab.
fn escaped(text: &str) -> String {
    let characters = text.chars().map(|character| match character {
        ' ' => "&#32;".into(),
        _ if character.is_ascii_punctuation() => format!("\\{character}"),
        _ => character.to_string(),
    });
    characters.collect()
}

/// Every choice of some places, with the smallest first.
fn subsets(places: Vec<usize>) -> Vec<Vec<usize>> {
    let mut subsets: Vec<Vec<usize>> = vec![Vec::new()];
    for place in places.into_iter().rev() {
        let more = subsets.iter();
        let more = more.map(|subset| [&[place], subset.as_slice()].concat());
        let more: Vec<_> = more.collect();
        subsets.extend(more);
    }
    subsets.sort_by_key(Vec::len);
    subsets
}

fn is_blank(block: &Block) -> bool {
    block.kind == BlockKind::Blank
}

/// Whether a block that an edit didn't touch is still the same.
fn is_same_block(old: &Block, new: &Block) -> bool {
    is_same_kind(old, new)
        && old.spans.len() == new.spans.len()
        && old.spans.iter().zip(&new.spans).all(|(old, new)| {
            old.source.len() == new.source.len()
                && old.shown == new.shown
                && old.kind == new.kind
                && old.formats == new.formats
        })
}

/// The symbols that start some formatting, and the ones that end it.
fn symbols_for(formats: Formats) -> (String, String) {
    let symbols = [
        (Format::Strikethrough, "~~"),
        (Format::Bold, "**"),
        (Format::Italic, "*"),
        (Format::Code, "`"),
    ];
    let symbols = symbols.into_iter();
    let symbols = symbols.filter(|(format, _)| formats.contains(*format));
    let symbols = symbols.map(|(_, symbols)| symbols);
    (symbols.clone().collect(), symbols.rev().collect())
}

/// Whether two blocks are of the same kind, in the same quotes and list items.
fn is_same_kind(old: &Block, new: &Block) -> bool {
    // Whether a blank line is in a list item depends on what's below it, and doesn't show.
    let shown = |block: &Block| {
        let containers = block.containers.iter();
        let shown = containers.filter(|container| !is_blank(block) || !has_marker(container));
        shown
            .map(|container| container.kind.clone())
            .collect::<Vec<_>>()
    };
    let (containers, others) = (shown(old), shown(new));
    let mut same_containers = containers.iter().zip(&others);
    is_kind(&old.kind, &new.kind)
        && containers.len() == others.len()
        && same_containers.all(|(first, second)| is_container(first, second, false))
}

fn shape(block: &Block) -> (BlockKind, Vec<ContainerKind>) {
    let containers = block.containers.iter();
    let containers = containers.map(|container| container.kind.clone());
    (block.kind.clone(), containers.collect())
}

/// Whether two blocks are of the same kind. The number of a table's row depends on the ones above
/// it.
fn is_kind(first: &BlockKind, second: &BlockKind) -> bool {
    match (first, second) {
        (BlockKind::TableCell { column, .. }, BlockKind::TableCell { column: other, .. }) => {
            column == other
        }
        _ => first == second,
    }
}

/// Whether two containers are of the same kind. The number of a list item can depend on the ones
/// above it.
fn is_container(first: &ContainerKind, second: &ContainerKind, has_same_number: bool) -> bool {
    match (first, second) {
        (
            ContainerKind::Item { number, done },
            ContainerKind::Item {
                number: other,
                done: is_other_done,
            },
        ) => {
            done == is_other_done
                && number.is_some() == other.is_some()
                && (!has_same_number || number == other)
        }
        _ => first == second,
    }
}
