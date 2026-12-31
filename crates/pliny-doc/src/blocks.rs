use std::{
    collections::{BTreeSet, HashMap},
    iter,
    ops::Range,
};

use crate::{
    Container, ContainerKind, ViewMode,
    arrangement::are_in_one_list,
    document::EmptyLine,
    formatting::{Edits, Section, Typed, stop_at},
    inline::{self, Atom, AtomKind, Inline, InlineLink},
    markdown::{self, Block, BlockKind, Formats},
    pasting::Pasted,
};

/// A block as an edit should leave it.
#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub kind: BlockKind,
    pub containers: Vec<Container>,
    /// The blocks whose symbols go before and after its text, if it keeps any.
    pub before: Option<usize>,
    pub after: Option<usize>,
    pub is_changed: bool,
    /// Whether a list item, quote or footnote it was in is gone.
    pub is_moved: bool,
    /// Whether it can end up in the same block as the one above.
    pub can_join: bool,
    /// Whether it's text where there was none, which can be in the same quote or list item as
    /// what's beside it.
    pub is_new: bool,
    /// Whether it can end up outside the quotes and list items it's in, as an empty line after
    /// Enter does.
    pub can_leave: bool,
    /// Whether it's a line without text that the edit doesn't change, which can keep the symbols
    /// on it.
    pub is_old_line: bool,
    /// Whether it gets blank lines around it that markdown can do without.
    pub is_set_apart: bool,
    /// Whether the list items it's in stay in line with others at their level.
    pub keeps_place: bool,
}

/// What an edit should leave of some blocks.
#[derive(Clone)]
pub(crate) struct Plan {
    pub region: Range<usize>,
    pub draft: Inline,
    /// There is a block break between every two pieces.
    pub wanted: Inline,
    pub pieces: Vec<Piece>,
    /// The atoms of the draft that go.
    pub removed: Range<usize>,
    /// The wanted atoms in place of them, which are what was typed and the breaks before the blocks
    /// that stay.
    pub added: Range<usize>,
    pub typed: Range<usize>,
    /// Set for a paste, to the symbols before each of its atoms and after the last.
    pasted: Option<Vec<String>>,
    /// Spaces before that which continue some formatting.
    pub spaces: Range<usize>,
    pub link: Option<usize>,
    /// Whether a line that the edit empties goes away.
    pub is_short: bool,
    /// Whether what it writes again has one space after each marker, and the indentation of the
    /// list items it's in on every line.
    is_tidy: bool,
    /// The line ending to add.
    ending: String,
}

/// Which symbols the pieces get.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Symbols {
    /// What's left when only the selection goes.
    Left,
    /// All of the ones that each piece had.
    Own,
    /// The plainest ones for each kind of block.
    Plain,
    /// Their own, and a new list item has as many spaces after its marker as the one before it.
    Spaced,
    /// The plainest ones, and the outermost list that moves gets another marker, which keeps it
    /// apart from a list beside it.
    Apart,
}

impl Symbols {
    fn are_own(self) -> bool {
        matches!(self, Self::Own | Self::Spaced)
    }
}

/// The markdown around the text of some pieces.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    pub lead: String,
    pub trail: String,
    /// The atoms that differ from the wanted ones, and what they are in markdown.
    pub texts: Vec<(usize, String)>,
    /// How many blank lines it adds, and the atoms and ends they are in.
    pub blank_breaks: Vec<usize>,
    pub has_blank_before: bool,
    pub has_blank_after: bool,
}

/// Where the marker of a list item or footnote is, for a line in it. With a place in the draft, it
/// goes as far from the start of its line as that is. The number is how many more spaces than one
/// are after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Marker {
    Here(Option<usize>, usize),
    /// On a line above that's written again.
    New(Option<usize>, usize),
    /// Where it was in the draft.
    Old,
}

/// The character codes that a space and a tab can be written as.
const SPACE_CODES: [(&str, &str); 2] = [(" ", "&#32;"), ("\t", "&#9;")];

fn space_code(space: &str) -> Option<&'static str> {
    let mut codes = SPACE_CODES.into_iter();
    codes.find(|(own, _)| *own == space).map(|(_, code)| code)
}

/// Writes a space as itself instead of as a character code.
fn decode_space(atom: &mut Atom) {
    let mut codes = SPACE_CODES.into_iter();
    if let Some((space, _)) = codes.find(|(_, code)| *code == atom.text) {
        atom.text = space.into();
    }
}

impl Piece {
    pub fn of(block: &Block, index: usize) -> Self {
        Self {
            kind: block.kind.clone(),
            containers: block.containers.clone(),
            before: Some(index),
            after: Some(index),
            is_changed: false,
            is_moved: false,
            can_join: false,
            is_new: false,
            can_leave: false,
            is_old_line: false,
            is_set_apart: false,
            keeps_place: false,
        }
    }

    /// A blank line between other blocks.
    pub fn blank_line(containers: Vec<Container>) -> Self {
        Self {
            kind: BlockKind::Blank,
            containers,
            before: None,
            after: None,
            is_changed: false,
            is_moved: true,
            can_join: false,
            is_new: false,
            can_leave: false,
            is_old_line: false,
            is_set_apart: false,
            keeps_place: false,
        }
    }

    pub fn is_blank(&self) -> bool {
        self.kind == BlockKind::Blank
    }
}

pub(crate) fn can_join(block: &Block) -> bool {
    block.holds_formatting() && !is_cell(block)
}

pub(crate) fn is_cell(block: &Block) -> bool {
    matches!(block.kind, BlockKind::TableCell { .. })
}

/// Whether a container starts with a symbol that only its first line has.
pub(crate) fn has_marker(container: &Container) -> bool {
    matches!(
        container.kind,
        ContainerKind::Item { .. } | ContainerKind::Footnote { .. }
    )
}

/// The labels of the footnotes among some containers.
pub(crate) fn footnotes<'a>(
    containers: impl Iterator<Item = &'a Vec<Container>>,
) -> BTreeSet<String> {
    let label = |container: &Container| match &container.kind {
        ContainerKind::Footnote { label } => Some(label.to_lowercase()),
        _ => None,
    };
    containers.flatten().filter_map(label).collect()
}

pub(crate) fn starts_in(container: &Container, block: &Block) -> bool {
    block.source.start <= container.source.start
}

/// Markdown counts only these as nothing.
fn is_blank(atoms: &[Atom]) -> bool {
    let is_space = |atom: &Atom| matches!(atom.shown.as_str(), " " | "\t");
    atoms.iter().all(is_space)
}

fn part(atoms: &[Atom], range: Range<usize>) -> &[Atom] {
    atoms.get(range).unwrap_or(&[])
}

impl Plan {
    /// A plan that gives some blocks other kinds and containers, and types nothing.
    pub fn for_blocks(
        region: Range<usize>,
        draft: Inline,
        wanted: Inline,
        pieces: Vec<Piece>,
        ending: String,
    ) -> Self {
        Self {
            region,
            draft,
            wanted,
            pieces,
            removed: 0..0,
            added: 0..0,
            typed: 0..0,
            pasted: None,
            spaces: 0..0,
            link: None,
            is_short: false,
            is_tidy: true,
            ending,
        }
    }

    /// Whether a list item has to get the number that it has in the plan. After a block command, an
    /// item that was there keeps the number in its source, which can differ from the one that shows.
    pub fn sets_number(&self, section: &Section, item: &Container) -> bool {
        !self.is_tidy || item.source.end > section.text.len()
    }

    /// The wanted atoms of a piece, and where they are.
    pub fn atoms_of(&self, piece: usize) -> impl Iterator<Item = (usize, &Atom)> {
        let mut pieces = 0;
        self.wanted
            .atoms
            .iter()
            .enumerate()
            .filter(move |(_, atom)| {
                let is_break = atom.kind == AtomKind::BlockBreak;
                pieces += usize::from(is_break);
                !is_break && pieces == piece
            })
    }

    /// Whether Tab or Shift+Tab made the plan. Then the symbols of the formatting can stay.
    pub fn only_moves(&self) -> bool {
        self.pieces.iter().any(|piece| piece.keeps_place)
    }

    /// The wanted atoms from the first piece that changes to the last one.
    pub fn changed_atoms(&self) -> Range<usize> {
        let mut starts = vec![0];
        let atoms = self.wanted.atoms.iter().enumerate();
        let breaks = atoms.filter(|(_, atom)| atom.kind == AtomKind::BlockBreak);
        starts.extend(breaks.map(|(index, _)| index + 1));
        let is_changed = |piece: &Piece| piece.is_changed || piece.can_join;
        let first = self.pieces.iter().position(is_changed).unwrap_or(0);
        let last = self.pieces.iter().rposition(is_changed);
        let start = starts.get(first).copied().unwrap_or(0);
        let next = last.and_then(|last| starts.get(last + 1));
        start..next.map_or(self.wanted.atoms.len(), |next| next - 1)
    }

    /// Writes the references to some footnotes as text.
    fn spell_references(&mut self, labels: &BTreeSet<String>) {
        if labels.is_empty() {
            return;
        }
        let draft = self.draft.spell_references(labels);
        let wanted = self.wanted.spell_references(labels);
        self.move_ranges(&draft, &wanted);
    }

    /// Writes some links as text.
    fn spell_links(&mut self, links: &BTreeSet<usize>, cut: &BTreeSet<usize>) {
        if links.is_empty() {
            return;
        }
        let draft = self.draft.spell_links(links, cut);
        let wanted = self.wanted.spell_links(links, cut);
        self.move_ranges(&draft, &wanted);
        self.link = self.link.filter(|link| !links.contains(link));
    }

    /// Keeps the ranges on the same atoms, given the new index of each atom.
    fn move_ranges(&mut self, draft: &[usize], wanted: &[usize]) {
        let move_to = |range: &mut Range<usize>, places: &[usize]| {
            let place = |index: usize| places.get(index).copied().unwrap_or(index);
            *range = place(range.start)..place(range.end);
        };
        move_to(&mut self.removed, draft);
        for range in [&mut self.added, &mut self.typed, &mut self.spaces] {
            move_to(range, wanted);
        }
    }

    /// The symbols before each pasted atom and after the last, if no others came in between.
    pub fn gaps(&self) -> &[String] {
        let gaps = self.pasted.as_deref().unwrap_or(&[]);
        let is_whole = gaps.len() == self.typed.len() + 1;
        if is_whole { gaps } else { &[] }
    }

    /// The same with text for what an edit leaves of an address between `<` and `>` that isn't one
    /// any more. Returns `None` if there is none.
    pub fn without_cut_addresses(&self) -> Option<Self> {
        let mut wanted = self.wanted.clone();
        let is_cut = |(index, link): &(usize, &InlineLink)| {
            let own = wanted.atoms.iter().filter(|atom| atom.link == Some(*index));
            let text: String = own.map(|atom| atom.shown.as_str()).collect();
            link.is_address && !text.is_empty() && !markdown::is_address(&text)
        };
        let links = wanted.links.iter().enumerate().filter(is_cut);
        let links: BTreeSet<usize> = links.map(|(index, _)| index).collect();
        for atom in &mut wanted.atoms {
            if atom.link.is_some_and(|link| links.contains(&link)) {
                (atom.link, atom.literal) = (None, None);
            }
        }
        (!links.is_empty()).then(|| Self {
            wanted,
            link: self.link.filter(|link| !links.contains(link)),
            ..self.clone()
        })
    }

    /// The same without the formatting and links of the blocks that change. Returns `None` if they
    /// have none.
    pub fn without_formatting(&self) -> Option<Self> {
        let mut wanted = self.wanted.clone();
        let mut pieces = self.pieces.iter();
        let mut is_changed = pieces.next()?.is_changed;
        let mut has_formatting = false;
        for atom in &mut wanted.atoms {
            if atom.kind == AtomKind::BlockBreak {
                is_changed = pieces.next()?.is_changed;
            } else if is_changed {
                has_formatting |= (atom.formats, atom.link) != (Formats::default(), None);
                (atom.formats, atom.link) = (Formats::default(), None);
            }
        }
        has_formatting.then(|| Self {
            wanted,
            pasted: self.pasted.as_ref().map(|_| Vec::new()),
            spaces: self.typed.start..self.typed.start,
            link: None,
            ..self.clone()
        })
    }
}

impl Section {
    /// Works out what the blocks around a selection should be once something is typed over it.
    ///
    /// The text on both sides ends up in the first block, and that stays what it is. If nothing is
    /// left on its line, the last block stays what it is instead. Text doesn't join code, a table
    /// and so on: the ones that are selected whole go away, and the others lose only what's
    /// selected.
    ///
    /// With `is_short`, a line that the edit empties goes away. Returns `None` if there is none, if
    /// nothing can be typed there, or if it would leave a footnote reference right before a link.
    pub fn plan(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Formats,
        is_short: bool,
    ) -> Option<Plan> {
        let mut touched = self.blocks_in(range);
        let next = self.blocks.get(touched.end);
        // The line under the headings of a table without rows goes with them.
        let takes_rule = next.is_some_and(|next| next.kind == BlockKind::TableRule)
            && (touched.len() > 1 || self.is_selected_beyond)
            && self.is_whole(touched.end, range);
        touched.end += usize::from(takes_rule);
        let (first, last) = (touched.start, touched.end.checked_sub(1)?);
        let (above, below) = (self.blocks.get(first)?, self.blocks.get(last)?);
        let is_everything = self.is_everything(range);
        let is_alone = first == last && !self.is_selected_beyond;
        let goes = |index: usize, block: &Block| self.goes_away(index, block, range, is_alone);
        let (above_goes, below_goes) = (goes(first, above), goes(last, below));
        let is_line = matches!(above.kind, BlockKind::SceneBreak | BlockKind::TableRule);
        let is_enter = matches!(typed, Typed::LineBreak(_));
        let goes_below = is_line && !above_goes && !matches!(typed, Typed::Nothing);
        let has_place = can_join(above) || above_goes;
        let is_merged =
            first == last || (has_place || goes_below) && (can_join(below) || below_goes);

        let narrow = self.inline(&touched)?;
        let mut start = narrow.index_at(range.start);
        let mut end = if takes_rule {
            narrow.atoms.len()
        } else {
            narrow.index_at(range.end)
        };
        let line = narrow.atoms.get(end..)?.split(Atom::is_break).next();
        if is_enter && start == end && !line.is_none_or(is_blank) {
            // Spaces that don't show stay with the text after them.
            let before = narrow.atoms.get(..start)?.iter().rev();
            start -= before.take_while(|atom| atom.is_hidden).count();
            end = start;
        }
        let is_block_break = |atom: &Atom| atom.kind == AtomKind::BlockBreak;
        let head = part(&narrow.atoms, 0..start);
        let head_line = head.iter().rposition(Atom::is_break);
        let head_line = part(
            head,
            head_line.map_or(0, |line_break| line_break + 1)..start,
        );
        let tail = part(&narrow.atoms, end..narrow.atoms.len());
        let tail = part(
            tail,
            0..tail.iter().position(is_block_break).unwrap_or(tail.len()),
        );
        let tail_line = tail.iter().position(Atom::is_break).unwrap_or(tail.len());
        let tail_line = part(tail, 0..tail_line);
        let is_from_start = narrow
            .atoms
            .get(..end)?
            .last()
            .is_none_or(|atom| atom.is_break() || atom.is_hidden);
        let takes_last = first != last
            && is_merged
            && has_place
            && can_join(below)
            && !is_everything
            && is_blank(head_line)
            && is_from_start
            && !is_blank(tail_line)
            && matches!(typed, Typed::Nothing);
        let types_text = !typed
            .text()
            .chars()
            .all(|character| matches!(character, ' ' | '\t'))
            && !is_enter;
        // Spaces that don't show go with the line break before them, if other text comes there.
        let last_removed = end.checked_sub(1).filter(|last| *last >= start);
        let ends_with_break =
            last_removed.is_some_and(|last| narrow.atoms.get(last).is_some_and(Atom::is_break));
        if ends_with_break && (types_text || !is_blank(head_line)) {
            let rest = narrow.atoms.iter().skip(end);
            end += rest.take_while(|atom| atom.is_hidden).count();
        }
        let keeps_below = first != last && !is_merged && can_join(below);
        let has_more_below = tail_line.len() < tail.len();
        if keeps_below && has_more_below && is_blank(tail_line) && !self.has_symbols(below) {
            end += tail_line.len() + 1;
        }
        let has_text = types_text || !is_blank(head) || is_merged && !is_blank(tail);
        // Spaces that would put the line in the list item above it need a character code, which
        // makes them text.
        let is_blank_text = typed.is_blank() && !typed.text().is_empty() && !is_enter;
        let continues_item = is_blank_text && first == last && self.is_below_item(first);
        let is_apart = above.kind == BlockKind::Blank
            && self.line != EmptyLine::OfParagraph
            && !is_enter
            && !typed.text().is_empty();
        let enters_item = || {
            let after = self.with_edits(&vec![(range.clone(), typed.text().into())]);
            let line = after.blocks.get(after.block_at(range.start));
            line.is_some_and(|line| line.containers.len() > above.containers.len())
        };
        let is_kept_out = is_apart && continues_item && enters_item();

        let mut main = Piece {
            is_changed: true,
            ..Piece::of(above, first)
        };
        if above_goes || goes_below {
            let in_table = |container: &Container| container.kind == ContainerKind::Table;
            main.before = None;
            main.after = None;
            main.containers.retain(|container| !in_table(container));
            if is_everything {
                main.containers.clear();
            }
        }
        if main.is_blank() || above_goes || goes_below {
            main.kind = BlockKind::Paragraph;
            // Text in place of what a list item or footnote starts with keeps its marker.
            let has_marker = !main.containers.is_empty() && self.has_marker_at(first);
            main.is_new = goes_below || !has_marker && !is_apart;
            main.is_set_apart = is_apart && !has_marker && (types_text || is_kept_out);
        }
        let mut has_symbols = is_kept_out || !main.is_new && self.has_symbols(above);
        let mut previous = None;
        if takes_last {
            let first_line = Piece {
                is_new: false,
                ..main.clone()
            };
            previous = head.last().map(|_| first_line).filter(|_| !is_blank(head));
            main = Piece {
                is_changed: true,
                can_join: previous.is_some(),
                ..Piece::of(below, last)
            };
            let gone = first + usize::from(previous.is_some());
            let start = self.blocks.get(gone)?.source.start;
            main.containers = without_emptied(&main.containers, start..below.source.start);
            main.containers = self.renumbered(&main.containers, gone..last);
            has_symbols = self.has_symbols(below);
        }

        let mut kept = Vec::new();
        if !is_merged {
            kept = self.cells_between(first, last, range)?;
            if !below_goes {
                kept.push(last);
            }
        }

        // Markdown only has a check box before text, so it goes with the text.
        let mut loses_box = false;
        let last_piece = Piece::of(below, last);
        let new_containers = if is_merged {
            main.containers.clone()
        } else {
            let start = self.blocks.get(first + 1)?.source.start;
            let containers = without_emptied(&below.containers, start..below.source.start);
            let mut containers = self.renumbered(&containers, first + 1..last);
            let item = containers.last_mut().filter(|item| {
                !can_join(below) && item.source.start >= start && !self.starts_at(last, item)
            });
            if let Some(ContainerKind::Item { done, .. }) = item.map(|item| &mut item.kind) {
                loses_box = done.take().is_some();
            }
            containers
        };
        // An emptied line beside a block that stays doesn't need to.
        let is_above_empty = has_place && !has_text && !has_symbols && !kept.is_empty();
        let is_below_empty = kept.last() == Some(&last)
            && can_join(below)
            && is_blank(tail)
            && !self.has_symbols(below);
        let is_in_item = |index: usize| {
            let block = self.blocks.get(index);
            let is_in_same = |piece: &Piece| {
                let marker = piece
                    .containers
                    .iter()
                    .rfind(|container| has_marker(container))
                    .filter(|container| matches!(container.kind, ContainerKind::Item { .. }));
                marker.is_some_and(|marker| {
                    block.is_some_and(|block| block.containers.contains(marker))
                })
            };
            let takes_place = !is_merged || main.containers.len() == last_piece.containers.len();
            is_merged && is_in_same(&main) || takes_place && is_in_same(&last_piece)
        };
        // Markdown ends a list item at a blank line right after an empty first one. A heading's symbol
        // or a space that's written as a character code keeps that from being empty.
        let is_line_empty =
            head.iter().all(|atom| atom.is_hidden) && typed.text().is_empty() && tail.is_empty();
        let is_heading = matches!(main.kind, BlockKind::Heading(_));
        let is_emptied = if is_merged {
            is_line_empty && !is_heading && has_symbols
        } else {
            can_join(below) && is_blank(tail) && self.has_symbols(below)
        };
        let next_shown = self.next_shown(last + 1);
        let empties_item = is_emptied && next_shown > last + 1 && is_in_item(next_shown);
        if is_short && !is_above_empty && !is_below_empty && !empties_item {
            return None;
        }

        let mut region = touched.clone();
        let mut around: Vec<Piece> = Vec::new();
        let next_can_join = |index: usize| {
            let block = self.blocks.get(index);
            block.is_some_and(|block| can_join(block) && block.kind != BlockKind::Blank)
        };
        let is_joined = has_text
            && !is_apart
            && (below.kind == BlockKind::Blank || self.line == EmptyLine::OfParagraph)
            && self.blocks.range(touched.clone())?.all(can_join);
        if empties_item {
            region.end = next_shown;
            for blank in (last + 1..next_shown).filter(|_| !is_short) {
                around.push(Piece::of(self.blocks.get(blank)?, blank));
            }
        }
        if can_join(below) && !(empties_item && first == last) || loses_box || below_goes {
            let is_gone = |container: &Container| {
                below.containers.contains(container) && !new_containers.contains(container)
            };
            // Below text that's now in a list item, or a blank line that was text, the marker of
            // another item can't stay indented.
            let depth = below.containers.len();
            let is_line_emptied = below.kind != BlockKind::Blank && !has_text && !has_symbols;
            let is_indented_item = |containers: &[Container]| {
                let marker = containers.get(depth).filter(|item| has_marker(item));
                containers.starts_with(&below.containers)
                    && (new_containers.len() > depth || is_line_emptied)
                    && marker.is_some_and(|marker| {
                        let outside =
                            self.prefix(&below.containers, |_| Marker::Old, Symbols::Plain);
                        let column = markdown::column(&self.text, marker.source.start);
                        column > markdown::column(&outside, outside.len())
                    })
            };
            // The indentation of other text would put it in the item above it. Markdown doesn't do
            // that below an empty item with a blank line under it.
            let is_pulled_in = |block: &Block, piece: Option<&Piece>| {
                let above = piece.map_or(&new_containers, |piece| &piece.containers);
                let marker = |container: &Container| {
                    let place = piece.and_then(|piece| self.place_left(piece, container));
                    Marker::New(place, 0)
                };
                let item = self.item_that_takes(block, above, marker);
                item.is_some_and(|item| has_text || !below.containers.contains(item))
            };
            // What's in an item that moves goes along.
            let follows = |block: &Block, above: Option<&Piece>| {
                let above = above.filter(|above| above.is_moved);
                let mut own = block.containers.iter().filter(|own| has_marker(own));
                above.is_some_and(|above| {
                    own.any(|own| above.containers.contains(own) && !new_containers.contains(own))
                })
            };
            let moves = |index: usize, around: &[Piece]| {
                let above = around.iter().rfind(|above| !above.is_blank());
                let block = self.blocks.get(self.next_shown(index));
                block.is_some_and(|block| {
                    block.containers.iter().any(is_gone)
                        || is_indented_item(&block.containers)
                        || is_pulled_in(block, above)
                        || follows(block, above)
                })
            };
            while let Some(block) = self.blocks.get(region.end) {
                if !moves(region.end, &around) {
                    break;
                }
                around.push(Piece {
                    containers: moved(&block.containers, &below.containers, &new_containers),
                    is_moved: true,
                    can_join: is_joined && region.end == touched.end && next_can_join(region.end),
                    ..Piece::of(block, region.end)
                });
                region.end += 1;
            }
        }
        if is_joined && around.is_empty() && next_can_join(region.end) {
            around.push(Piece {
                can_join: true,
                ..Piece::of(self.blocks.get(region.end)?, region.end)
            });
            region.end += 1;
        }
        let before = first.checked_sub(1).filter(|before| {
            let is_line_gone = takes_last && above.kind == BlockKind::Blank;
            let is_joined = !is_apart && (has_text || continues_item);
            (above.kind == BlockKind::Blank && is_joined || is_line_gone) && next_can_join(*before)
        });
        let mut pieces = Vec::new();
        if let Some(before) = before {
            pieces.push(Piece::of(self.blocks.get(before)?, before));
            region.start = before;
            main.can_join = true;
        }

        let draft = self.inline(&region)?;
        let before = draft.index_at(range.start) - narrow.index_at(range.start);
        let mut removed = before + start..before + end;
        let link = if removed.is_empty() {
            stop_at(&draft, range.start, ViewMode::Hidden)?.link
        } else {
            draft.atoms.get(removed.start)?.link
        };
        let breaks: Vec<usize> = (0..draft.atoms.len())
            .filter(|index| draft.atoms.get(*index).is_some_and(is_block_break))
            .collect();
        let break_before = |block: usize| -> Option<usize> {
            breaks.get(block.checked_sub(region.start + 1)?).copied()
        };
        let ending = self.line_ending_beside(first).to_string();
        let new_break = || {
            Atom::new(
                AtomKind::BlockBreak,
                ending.clone(),
                Formats::default(),
                None,
            )
        };
        if is_short && is_above_empty {
            removed.start = break_before(first).map_or(0, |index| index + 1);
        }
        if is_short && !is_above_empty {
            let next = if empties_item { next_shown } else { last + 1 };
            removed.end = break_before(next)
                .filter(|_| next < region.end)
                .unwrap_or(draft.atoms.len());
            if is_below_empty {
                kept.pop();
            }
        }
        let is_fixed = !has_place && !goes_below && !is_cell(above);
        let kind = |kind| if is_fixed { AtomKind::Fixed } else { kind };
        let mut added: Vec<Atom> = Vec::new();
        if goes_below {
            pieces.push(Piece {
                is_changed: true,
                ..Piece::of(above, first)
            });
            added.push(new_break());
        }
        let mut typed_atoms = removed.start + added.len()..removed.start + added.len();
        let mut wanted = draft.clone();
        let mut pasted = None;
        match typed {
            Typed::Nothing => {}
            Typed::Pasted(paste) if is_fixed => {
                let characters = paste.text.chars();
                added.extend(
                    characters.map(|character| {
                        Atom::new(AtomKind::Fixed, character.into(), formats, None)
                    }),
                );
            }
            Typed::Pasted(paste) => {
                added.extend(paste.atoms(&mut wanted, formats, link));
                pasted = Some(paste.gaps.clone());
            }
            Typed::Text(text) => {
                added.extend(text.chars().map(|character| {
                    Atom::new(kind(AtomKind::Text), character.into(), formats, link)
                }))
            }
            Typed::LineBreak(_) if goes_below => typed_atoms.start = removed.start,
            Typed::LineBreak(text) => added.push(Atom {
                shown: "\n".into(),
                ..Atom::new(kind(AtomKind::LineBreak), text.into(), formats, link)
            }),
        }
        typed_atoms.end = removed.start + added.len();
        let skips_break = is_short && is_above_empty;
        for index in kept.iter().skip(usize::from(skips_break)) {
            added.push(draft.atoms.get(break_before(*index)?)?.clone());
        }
        let added_atoms = removed.start..removed.start + added.len();
        wanted.replace(removed.clone(), added);
        wanted.end_code_at_breaks(&added_atoms);
        if added_atoms.is_empty() && wanted.is_between_note_and_link(added_atoms.start) {
            return None;
        }
        for block in touched {
            let first = break_before(block).map_or(0, |index| index + 1);
            let source = draft.source_of(first);
            let atoms = wanted.atoms.iter_mut();
            atoms
                .filter(|atom| atom.source.as_ref() == source)
                .for_each(decode_space);
        }
        let mut spaces = typed_atoms.start..typed_atoms.start;
        if !typed.is_blank() {
            spaces = wanted.continue_through_spaces(typed_atoms.start, formats);
        }

        if let Some(previous) = previous {
            pieces.push(previous);
            let line_break = (0..removed.start)
                .rev()
                .find(|index| wanted.atoms.get(*index).is_some_and(Atom::is_break))?;
            end_block(&mut wanted, line_break);
        }
        if !skips_break {
            let start = pieces.len();
            let own = if takes_last || above_goes && is_merged {
                last
            } else {
                first
            };
            // A paragraph that's pasted over a heading or table can have several lines.
            let is_paragraph = pasted.is_some() && main.kind == BlockKind::Paragraph;
            let is_one_line = self.is_one_line(own) && !is_paragraph
                || own != last && matches!(main.kind, BlockKind::Heading(_));
            let outside = main.containers.iter();
            let outside = outside.filter(|container| !self.starts_at(first, container));
            let outside = outside.cloned().collect();
            if is_cell(above) && !above_goes {
                pieces.extend(break_beside_cell(
                    &mut wanted,
                    main,
                    &typed_atoms,
                    is_enter,
                )?);
            } else if is_fixed {
                pieces.push(main);
            } else {
                let lines = Lines {
                    typed: typed_atoms.clone(),
                    is_enter: is_enter && !goes_below,
                    adds_line: is_enter,
                    has_symbols,
                    is_one_line,
                    outside,
                    below: main.containers.clone(),
                };
                pieces.extend(lines.split(&mut wanted, main, start));
            }
        }
        for index in kept {
            let block = self.blocks.get(index)?;
            let is_emptied = index == last && is_below_empty;
            pieces.push(Piece {
                containers: if index == last {
                    new_containers.clone()
                } else {
                    block.containers.clone()
                },
                is_changed: true,
                kind: if is_emptied {
                    BlockKind::Blank
                } else {
                    block.kind.clone()
                },
                ..Piece::of(block, index)
            });
        }
        pieces.extend(around);
        let count = wanted
            .atoms
            .iter()
            .filter(|atom| is_block_break(atom))
            .count();
        if count + 1 != pieces.len() {
            return None;
        }
        clear_empty_lines(&mut wanted, &pieces);
        let mut plan = Plan {
            region,
            draft,
            wanted,
            pieces,
            removed,
            added: added_atoms,
            typed: typed_atoms,
            pasted,
            spaces,
            link,
            is_short,
            is_tidy: false,
            ending,
        };
        plan.spell_references(&self.footnotes_gone(&plan));
        let links = self.links_gone(&plan);
        let cut = plan.draft.links.iter().enumerate();
        let cut = cut.filter(|(_, link)| is_cut(link, range));
        let cut = cut.map(|(index, _)| index).collect();
        plan.spell_links(&links, &cut);
        self.settle_tasks(&mut plan);
        Some(plan)
    }

    /// Leaves out what markdown can't have right after a check box: a quote or list around the
    /// text, or an underlined heading without text.
    fn settle_tasks(&self, plan: &mut Plan) {
        let is_break = |atom: &Atom| atom.kind == AtomKind::BlockBreak;
        let texts = plan.wanted.atoms.split(is_break).map(is_blank);
        let is_task = |container: &Container| {
            matches!(container.kind, ContainerKind::Item { done: Some(_), .. })
        };
        let pieces = plan.pieces.iter().zip(texts).enumerate();
        let tasks: Vec<(usize, usize, bool)> = pieces
            .filter(|(_, (piece, _))| {
                piece.is_changed
                    && matches!(piece.kind, BlockKind::Paragraph | BlockKind::Heading(_))
            })
            .filter_map(|(index, (piece, is_blank))| {
                let task = piece.containers.iter().position(|container| {
                    is_task(container) && self.starts_in_piece(plan, index, container)
                });
                Some((index, task?, is_blank))
            })
            .collect();
        for (index, task, is_blank) in tasks {
            if let Some(piece) = plan.pieces.get_mut(index) {
                piece.containers.truncate(task + 1);
                if is_blank && matches!(piece.kind, BlockKind::Heading(_)) {
                    piece.kind = BlockKind::Paragraph;
                    piece.after = None;
                }
            }
        }
    }

    /// The labels of the footnotes that a plan leaves nothing of.
    fn footnotes_gone(&self, plan: &Plan) -> BTreeSet<String> {
        if !self.has_footnotes() {
            return BTreeSet::new();
        }
        let containers = self.blocks.unmoved().map(|(_, block)| &block.containers);
        let mut labels = footnotes(containers.clone());
        if !labels.is_empty() {
            let above = containers.clone().take(plan.region.start);
            let rest = above.chain(containers.skip(plan.region.end));
            let pieces = plan.pieces.iter().map(|piece| &piece.containers);
            let kept = footnotes(rest.chain(pieces));
            labels.retain(|label| !kept.contains(label));
        }
        labels
    }

    /// The links in a plan's draft that lose their definition.
    fn links_gone(&self, plan: &Plan) -> BTreeSet<usize> {
        let is_kept = |index: usize| plan.pieces.iter().any(|piece| piece.before == Some(index));
        let gone = plan.region.clone().filter(|index| !is_kept(*index));
        let gone = gone.filter_map(|index| self.blocks.get(index));
        let gone = gone.filter(|block| block.kind == BlockKind::Source);
        let edits: Edits = gone
            .map(|block| (block.source.clone(), String::new()))
            .collect();
        if edits.is_empty() {
            return BTreeSet::new();
        }
        let left = self.with_edits(&edits);
        let links = plan.draft.links.iter().enumerate();
        let lost = links.filter(|(_, link)| {
            let reference = link.reference.as_ref();
            reference.is_some_and(|reference| !left.defines(&reference.label))
        });
        lost.map(|(index, _)| index).collect()
    }

    /// Works out what Enter should leave.
    ///
    /// In a list item it starts another item, which takes what's below the cursor along. Anywhere
    /// else it starts a paragraph in the same quotes. On an empty item or an empty line of a quote,
    /// the line leaves that instead.
    ///
    /// Markdown has no empty paragraphs. One is written as an empty line with a blank line, or an
    /// end of the draft, on either side.
    pub fn plan_new_line(&self, offset: usize, ending: &str) -> Option<Plan> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let narrow = self.inline(&(index..index + 1))?;
        let mut place = narrow.index_at(offset);
        // Spaces that don't show stay with the text after them. On an empty line they would show.
        let (before, after) = narrow.atoms.split_at_checked(place)?;
        if is_blank(after) {
            place += after.iter().take_while(|atom| atom.is_hidden).count();
        } else {
            let hidden = before.iter().rev().take_while(|atom| atom.is_hidden);
            place -= hidden.count();
        }
        let (head, tail) = narrow.atoms.split_at_checked(place)?;
        let is_blank_line = block.kind == BlockKind::Blank;
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let is_end = is_blank(tail);
        let is_start = is_blank(head) && can_join(block) && !(is_heading && is_end);
        let is_filled = |index: Option<usize>| {
            let block = index.and_then(|index| self.blocks.get(index));
            block.is_some_and(|block| block.kind != BlockKind::Blank)
        };
        let is_under_text = is_filled(index.checked_sub(1));

        let below = self.blocks.get(self.next_shown(index + 1));
        let is_last =
            |container: &Container| below.is_none_or(|below| !below.containers.contains(container));
        let is_alone = |container: &Container| match container.kind {
            ContainerKind::Item { .. } => self.starts_at(index, container) && is_last(container),
            ContainerKind::Footnote { .. } => {
                !self.starts_at(index, container) && is_last(container)
            }
            ContainerKind::Quote => true,
            ContainerKind::Table => false,
        };
        let mut outside = block.containers.clone();
        let leaves = is_start && is_end && outside.last().is_some_and(is_alone);
        let left = if leaves { outside.pop() } else { None };
        // The line keeps the label of a footnote that starts on it.
        let has_label = leaves
            && outside.last().is_some_and(|last| {
                matches!(last.kind, ContainerKind::Footnote { .. }) && self.starts_at(index, last)
            });
        let left_quote = left.filter(|left| left.kind == ContainerKind::Quote);
        // The blank lines beside the cursor would keep the quote's symbols.
        let is_left_blank = |block: &&Block| {
            let is_inside = |quote| block.containers.contains(quote);
            block.kind == BlockKind::Blank && left_quote.as_ref().is_some_and(is_inside)
        };
        let blanks_above = self.blocks.range(..index)?.rev();
        let blanks_above = blanks_above.take_while(is_left_blank).count();
        let blanks_below = self.blocks.range(index + 1..)?;
        let blanks_below = blanks_below.take_while(is_left_blank).count();
        let old_item = outside.last().cloned();
        let old_item = old_item.filter(|last| matches!(last.kind, ContainerKind::Item { .. }));
        let mut containers = outside.clone();
        let is_first_line = |item: &&Container| self.starts_at(index, item);
        // Out of an item on the first line of another one, the line is still in that.
        let next = old_item
            .as_ref()
            .filter(|item| !(leaves && is_first_line(item)));
        // At the start of a task, the text and its check box move down together.
        let is_above = is_start && !is_end;
        let next_item = |item: &Container| self.next_item(item, is_above);
        if let Some(item) = next {
            containers.pop();
            containers.push(next_item(item));
        }

        let own = Piece {
            is_changed: true,
            ..Piece::of(block, index)
        };
        let blank = Piece {
            kind: BlockKind::Blank,
            containers: outside,
            before: None,
            after: None,
            is_moved: left_quote.is_some(),
            can_leave: left_quote.is_some(),
            ..own.clone()
        };
        let empty = Piece {
            is_new: true,
            can_leave: false,
            ..blank.clone()
        };
        // Something has to follow the marker of an item.
        let mut first_line = Piece {
            kind: BlockKind::Paragraph,
            after: None,
            ..own.clone()
        };
        if let Some(Container {
            kind:
                ContainerKind::Item {
                    done: Some(done @ true),
                    ..
                },
            ..
        }) = first_line.containers.last_mut().filter(|_| is_above)
        {
            *done = false;
            first_line.before = None;
        }
        let mut pieces = Vec::new();
        let mut converted = Vec::new();
        if old_item.is_none() {
            pieces.extend(iter::repeat_n(blank.clone(), blanks_above));
        }
        if !is_start {
            pieces.push(own.clone());
            let line_break = head.iter().rposition(Atom::is_break);
            let last = line_break.filter(|last| is_blank(part(head, last + 1..head.len())));
            if let Some(last) = last {
                converted.push(last);
                pieces.push(blank.clone());
            }
        } else if let Some(item) = old_item.as_ref().filter(|_| !leaves) {
            pieces.extend(self.starts_at(index, item).then_some(first_line));
        } else if self.has_marker_at(index) && !leaves {
            pieces.push(first_line);
        } else if !leaves {
            pieces.extend((is_under_text && !is_blank_line).then(|| blank.clone()));
            pieces.push(empty.clone());
        }
        let is_apart = if leaves {
            !is_under_text || has_label
        } else {
            is_blank_line
        };
        pieces.extend((old_item.is_none() && !is_apart).then(|| blank.clone()));
        let breaks = pieces.len() - converted.len();

        let text = Piece {
            kind: BlockKind::Paragraph,
            containers,
            before: None,
            after: None,
            ..own.clone()
        };
        let line_break = tail.iter().position(Atom::is_break);
        let first = line_break.filter(|first| is_blank(part(tail, 0..*first)));
        if old_item.is_none() && !has_label && (is_end || first.is_some()) {
            pieces.push(empty);
        } else if is_start && !is_end {
            // A later paragraph of an item has no marker of its own to keep.
            let has_marker = old_item.as_ref().is_none_or(|item| is_first_line(&item));
            pieces.push(Piece {
                containers: text.containers.clone(),
                before: own.before.filter(|_| has_marker),
                ..own
            });
        } else {
            pieces.push(text.clone());
        }
        let lines_below = first.map(|first| part(tail, first + 1..tail.len()));
        let has_text_below = lines_below.is_some_and(|lines| !is_blank(lines));
        // A blank line would end an empty item, so the text below stays right under that.
        let is_split_below = has_text_below && old_item.is_none();
        pieces.extend(is_split_below.then(|| blank.clone()));
        pieces.extend(first.map(|_| if has_text_below { text } else { blank.clone() }));
        let new_below = usize::from(is_end && is_filled(Some(index + 1)));
        let new_below = if old_item.is_none() {
            blanks_below + new_below
        } else {
            0
        };
        pieces.extend(iter::repeat_n(blank, new_below));

        // The indentation of what's below could put it in the list item above.
        let indented = below.filter(|below| {
            let line = self.text.get(below.source.start..).unwrap_or("");
            leaves && old_item.is_none() && line.starts_with([' ', '\t'])
        });
        let mut region = index - blanks_above..index + 1;
        if let Some(item) = &old_item {
            let rest = self.blocks.iter().enumerate().skip(index + 1);
            // Whether a blank line below is in the item depends on the text in it.
            let last = rest.rev().find(|(_, block)| {
                block.kind != BlockKind::Blank && block.containers.contains(item)
            });
            region.end = last.map_or(region.end, |(last, _)| last + 1);
            // Text that isn't indented enough for this item can be for the next one.
            let next = self.next_shown(region.end);
            let is_indented = self.blocks.get(next).is_some_and(|next| {
                let line = self.text.get(next.source.start..).unwrap_or("");
                block.containers.strip_suffix(std::slice::from_ref(item)) == Some(&next.containers)
                    && line.starts_with([' ', '\t'])
            });
            if is_indented && !is_end {
                region.end = next + 1;
            }
        } else if let Some(below) = indented {
            // The items of a list have to stay in line.
            let is_item =
                |container: &Container| matches!(container.kind, ContainerKind::Item { .. });
            let is_filled = |block: &Block| block.kind != BlockKind::Blank;
            let is_in_list = below.containers.first().is_some_and(is_item);
            let rest = self.blocks.iter().enumerate().skip(index + 1);
            let near = rest.take_while(|(_, block)| {
                let is_next = is_in_list && block.containers.first().is_some_and(is_item);
                !is_filled(block) || is_next || std::ptr::eq(*block, below)
            });
            let last = near.filter(|(_, block)| is_filled(block)).last();
            region.end = last.map_or(region.end, |(last, _)| last + 1);
        }
        // Markdown ends a list item at a blank line right after an empty first one.
        let next_shown = self.next_shown(index + 1);
        let gone = if is_end && old_item.is_some() && region.contains(&next_shown) {
            next_shown - (index + 1)
        } else {
            0
        };
        let gone = gone.max(blanks_below);
        region.end = region.end.max(index + 1 + gone);
        for index in index + 1 + gone..region.end {
            let block = self.blocks.get(index)?;
            let mut piece = Piece {
                is_moved: true,
                ..Piece::of(block, index)
            };
            for container in &mut piece.containers {
                if next == Some(container) {
                    *container = next_item(container);
                }
            }
            pieces.push(piece);
        }

        let draft = self.inline(&region)?;
        let mut wanted = draft.clone();
        let atoms_above = draft.index_at(narrow.source.start);
        converted.extend(first.map(|first| place + first));
        for line_break in converted {
            end_block(&mut wanted, line_break);
        }
        for start in [0, place] {
            wanted.atoms.get_mut(start).map(decode_space);
        }
        let line_break = || {
            Atom::new(
                AtomKind::BlockBreak,
                ending.into(),
                Formats::default(),
                None,
            )
        };
        let is_block_break = |atom: &Atom| atom.kind == AtomKind::BlockBreak;
        let mut breaks_below = (atoms_above + narrow.atoms.len()..draft.atoms.len())
            .filter(|index| draft.atoms.get(*index).is_some_and(is_block_break));
        let end = breaks_below.nth(gone).unwrap_or(draft.atoms.len());
        let removed = match (leaves || old_item.is_some() && is_blank_line, is_end) {
            (true, _) => 0..end,
            (_, true) => place..end,
            _ => place..place,
        };
        let mut added: Vec<Atom> = (0..breaks).map(|_| line_break()).collect();
        let typed = removed.start..removed.start + added.len();
        if is_end && !leaves {
            added.extend(tail.iter().cloned());
        }
        let new_below = new_below + usize::from(is_split_below);
        added.extend((0..new_below).map(|_| line_break()));
        let added_atoms = removed.start..removed.start + added.len();
        wanted.replace(removed.clone(), added);
        wanted.end_code_at_breaks(&added_atoms);
        clear_empty_lines(&mut wanted, &pieces);
        // A line can have only the symbols of a link or some code, which it may not keep.
        let mut lines = Vec::new();
        for piece in pieces {
            let index = lines.len();
            if piece.is_changed && !piece.is_blank() {
                let old = Lines {
                    typed: 0..0,
                    is_enter: false,
                    adds_line: false,
                    has_symbols: true,
                    is_one_line: false,
                    outside: Vec::new(),
                    below: piece.containers.clone(),
                };
                lines.extend(old.split(&mut wanted, piece, index));
            } else {
                lines.push(piece);
            }
        }
        Some(Plan {
            region,
            draft,
            wanted,
            pieces: lines,
            removed,
            added: added_atoms,
            spaces: typed.start..typed.start,
            typed,
            pasted: None,
            link: None,
            is_short: false,
            is_tidy: false,
            ending: ending.into(),
        })
    }

    /// Works out what some text should be once it's split in two paragraphs, in the same quotes and
    /// list items. What's pasted goes at the end of the first and at the start of the second. A line
    /// break at the place goes if nothing is between it and the new paragraph.
    pub fn plan_to_split(
        &self,
        offset: usize,
        [first, last]: [Option<&Pasted>; 2],
        formats: Formats,
        ending: &str,
    ) -> Option<Plan> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index).filter(|block| can_join(block))?;
        let draft = self.inline(&(index..index + 1))?;
        let place = draft.index_at(offset);
        let is_break = |index: &usize| draft.atoms.get(*index).is_some_and(Atom::is_break);
        let mut atoms = draft.atoms.get(..place)?.iter();
        let before = atoms.rposition(|atom| !atom.is_hidden).filter(is_break);
        let start = before.filter(|_| first.is_none()).unwrap_or(place);
        let is_before = before.is_none() && last.is_none() && is_break(&place);
        let removed = start..place + usize::from(is_before);
        let link = stop_at(&draft, offset, ViewMode::Hidden)?.link;
        let mut wanted = draft.clone();
        let mut part = |pasted: Option<&Pasted>| match pasted {
            Some(pasted) => (
                pasted.atoms(&mut wanted, formats, link),
                pasted.gaps.clone(),
            ),
            None => (Vec::new(), vec![String::new()]),
        };
        let (above, below) = (part(first), part(last));
        let line_break = Atom::new(
            AtomKind::BlockBreak,
            ending.into(),
            Formats::default(),
            None,
        );
        let added = [above.0, vec![line_break; 2], below.0].concat();
        let gaps = [above.1, vec![String::new()], below.1].concat();
        let typed = removed.start..removed.start + added.len();
        wanted.replace(removed.clone(), added);
        wanted.end_code_at_breaks(&typed);
        let above = Piece {
            is_changed: true,
            ..Piece::of(block, index)
        };
        let blank = Piece {
            is_changed: true,
            is_moved: false,
            ..Piece::blank_line(block.containers.clone())
        };
        let below = Piece {
            kind: BlockKind::Paragraph,
            before: None,
            after: None,
            ..above.clone()
        };
        Some(Plan {
            region: index..index + 1,
            draft,
            wanted,
            pieces: vec![above, blank, below],
            removed,
            added: typed.clone(),
            spaces: typed.start..typed.start,
            typed,
            pasted: Some(gaps),
            link: None,
            is_short: false,
            is_tidy: false,
            ending: ending.into(),
        })
    }

    /// Works out what Backspace at the start of a block should leave.
    ///
    /// A heading becomes a paragraph. Other text leaves the innermost list item or footnote it's in,
    /// along with everything below it there, or the quote that it's the first paragraph of. An empty
    /// line can't be the last thing in a list item, so it leaves the ones that end there too.
    ///
    /// Returns `None` if there's nothing to leave.
    pub fn plan_to_leave(&self, index: usize) -> Option<Plan> {
        let block = self.blocks.get(index).filter(|block| can_join(block))?;
        let above = index.checked_sub(1);
        let above = above.and_then(|above| self.blocks.get(above));
        let is_first = |container: &Container| {
            self.starts_at(index, container)
                && above.is_none_or(|above| !above.containers.contains(container))
        };
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let gone = block.containers.last().filter(|_| !is_heading);
        let rest = self.blocks.iter().enumerate().skip(index + 1);
        let end = match gone {
            None if is_heading => index + 1,
            Some(last) if last.kind == ContainerKind::Quote && is_first(last) => {
                let blanks = rest.take_while(|(_, block)| {
                    block.kind == BlockKind::Blank && block.containers.contains(last)
                });
                index + 1 + blanks.count()
            }
            Some(last)
                if has_marker(last) && (block.kind != BlockKind::Blank || is_first(last)) =>
            {
                let last = rest
                    .rev()
                    .find(|(_, block)| block.containers.contains(last));
                last.map_or(index, |(last, _)| last) + 1
            }
            _ => return None,
        };
        let outside = |containers: &[Container]| -> Vec<Container> {
            let kept = containers
                .iter()
                .filter(|container| Some(*container) != gone);
            kept.cloned().collect()
        };

        let line = self.inline(&(index..index + 1))?.atoms;
        // Without the item, the indentation of what's below can put that in the one above.
        let next = self.next_shown(end);
        let mut shown = self.blocks.range(..index)?;
        let shown = shown.rfind(|block| block.kind != BlockKind::Blank);
        let taken = self.blocks.get(next).zip(shown).filter(|(next, shown)| {
            let item = self.item_that_takes(next, &shown.containers, |_| Marker::Old);
            is_blank(&line) && item.is_some()
        });
        let region = index..if taken.is_some() { next + 1 } else { end };
        let draft = self.inline(&region)?;
        let own = Piece {
            kind: BlockKind::Paragraph,
            containers: outside(&block.containers),
            before: None,
            after: None,
            is_changed: true,
            ..Piece::of(block, index)
        };
        let ending = self.line_ending_beside(index);
        let mut wanted = draft.clone();
        let mut pieces = Vec::new();
        let mut removed = 0..0;
        let mut added = 0..0;
        let mut typed = 0..0;
        let mut around = own.containers.iter();
        let starts_other =
            around.any(|container| has_marker(container) && self.starts_at(index, container));
        if is_blank(&line) && !starts_other {
            let below = self.blocks.get(self.next_shown(index + 1));
            let ends = |container: &Container| {
                has_marker(container)
                    && below.is_none_or(|below| !below.containers.contains(container))
            };
            let mut containers = own.containers.clone();
            while containers.pop_if(|last| ends(last)).is_some() {}
            // Markdown ends an item whose first two lines are empty.
            if index
                .checked_sub(1)
                .is_some_and(|above| self.is_below_empty_marker(above, &containers))
            {
                return None;
            }
            let is_filled = |index: Option<usize>| {
                let block = index.and_then(|index| self.blocks.get(index));
                block.is_some_and(|block| block.kind != BlockKind::Blank)
            };
            let blank = Piece {
                kind: BlockKind::Blank,
                containers,
                is_moved: true,
                ..own
            };
            let empty = Piece {
                is_new: true,
                ..blank.clone()
            };
            let above = is_filled(index.checked_sub(1)).then(|| blank.clone());
            let below = is_filled(Some(index + 1)).then_some(blank);
            typed.end = usize::from(above.is_some());
            added.end = typed.end + usize::from(below.is_some());
            removed.end = line.len();
            let line_break = Atom::new(
                AtomKind::BlockBreak,
                ending.into(),
                Formats::default(),
                None,
            );
            wanted.replace(removed.clone(), vec![line_break; added.end]);
            pieces.extend(above.into_iter().chain([empty]).chain(below));
        } else {
            removed.end = line.iter().take_while(|atom| atom.is_hidden).count();
            wanted.replace(removed.clone(), Vec::new());
            pieces.push(own);
        }
        for index in index + 1..region.end {
            let block = self.blocks.get(index)?;
            pieces.push(Piece {
                containers: outside(&block.containers),
                is_moved: true,
                ..Piece::of(block, index)
            });
        }
        let mut plan = Plan {
            region,
            draft,
            wanted,
            pieces,
            removed,
            added,
            spaces: typed.start..typed.start,
            typed,
            pasted: None,
            link: None,
            is_short: false,
            is_tidy: false,
            ending: ending.into(),
        };
        plan.spell_references(&self.footnotes_gone(&plan));
        Some(plan)
    }

    /// A list item after another one. Its source is only the other one's marker. A task isn't done,
    /// unless it takes the other one's text.
    fn next_item(&self, item: &Container, has_text: bool) -> Container {
        let mut next = item.clone();
        if let ContainerKind::Item { number, done } = &mut next.kind {
            *number = number.map(|number| number.saturating_add(1));
            *done = done.map(|done| done && has_text);
        }
        let source = self.text.get(item.source.clone()).unwrap_or("");
        let marker = source.find(|character: char| !character.is_ascii_digit());
        next.source.end = item.source.start + marker.map_or(0, |marker| marker + 1);
        next
    }

    /// A plan that changes only the formatting of some atoms.
    pub fn plan_to_format(
        &self,
        region: Range<usize>,
        wanted: Inline,
        atoms: Range<usize>,
    ) -> Option<Plan> {
        let blocks = self.blocks.range(region.clone())?;
        Some(Plan {
            draft: self.inline(&region)?,
            pieces: blocks
                .zip(region.clone())
                .map(|(block, index)| Piece {
                    is_changed: true,
                    ..Piece::of(block, index)
                })
                .collect(),
            region,
            wanted,
            removed: 0..0,
            added: atoms.clone(),
            spaces: atoms.end..atoms.end,
            typed: atoms,
            pasted: None,
            link: None,
            is_short: false,
            is_tidy: false,
            ending: String::new(),
        })
    }

    /// Whether a block is the first in a list item or footnote.
    pub fn has_marker_at(&self, index: usize) -> bool {
        let block = self.blocks.get(index);
        let mut containers = block.map_or(&[][..], |block| &block.containers).iter();
        containers.any(|container| has_marker(container) && self.starts_at(index, container))
    }

    /// The list item or footnote that a block isn't in, but would be from its indentation if it came
    /// right below some text in the containers in `above`. `marker` says how that item is written.
    fn item_that_takes<'a>(
        &self,
        block: &Block,
        above: &'a [Container],
        marker: impl Fn(&Container) -> Marker,
    ) -> Option<&'a Container> {
        let pairs = above.iter().zip(&block.containers);
        let depth = pairs.take_while(|(above, own)| above == own).count();
        let item = above.get(depth).filter(|item| has_marker(item))?;
        let marker = |container: &Container| {
            if container == item {
                marker(container)
            } else {
                Marker::Old
            }
        };
        let least = self.prefix(above.get(..=depth)?, marker, Symbols::Plain);
        let start = markdown::skip_line_prefix(&self.text, block.source.start, above.get(..depth)?);
        let start = markdown::skip_spaces(&self.text, start);
        let is_inside =
            markdown::column(&self.text, start) >= markdown::column(&least, least.len());
        is_inside.then_some(item)
    }

    /// Whether a block is the first in a list item or footnote and has no text.
    pub fn is_empty_marker(&self, index: usize) -> bool {
        let block = self.blocks.get(index);
        let text = block.and_then(|block| self.text.get(block.content.clone()));
        text.is_some_and(markdown::is_blank)
            && block.is_some_and(can_join)
            && self.has_marker_at(index)
    }

    /// Whether a line in some containers would be right below the empty first line of a list item
    /// that it's in, given the block above it.
    pub fn is_below_empty_marker(&self, above: usize, containers: &[Container]) -> bool {
        let own = self.blocks.get(above).map(|above| &above.containers);
        let item = own.and_then(|own| own.iter().rfind(|own| has_marker(own)));
        item.is_some_and(|item| {
            matches!(item.kind, ContainerKind::Item { .. }) && containers.contains(item)
        }) && self.is_empty_marker(above)
    }

    /// Whether a block starts with symbols of its own, so that it stays when its text goes.
    fn has_symbols(&self, block: &Block) -> bool {
        let starts = |container: &Container| has_marker(container) && starts_in(container, block);
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let text = self.text.get(block.content.clone()).unwrap_or("");
        let has_lines = text.contains(['\n', '\r']);
        is_heading && !has_lines || block.containers.iter().any(starts)
    }

    /// Where the text is of the code block or table at a place.
    pub fn whole_block(&self, offset: usize) -> Option<Range<usize>> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let is_code = matches!(block.kind, BlockKind::Code { .. });
        let is_whole = is_code || table_in(&block.containers).is_some();
        self.room_of_whole(index).filter(|_| is_whole)
    }

    pub fn is_everything(&self, range: &Range<usize>) -> bool {
        *range == (0..self.text.len()) && self.blocks.len() > 1 && !markdown::is_blank(&self.text)
    }

    /// Whether a block that text can't join goes away with a selection. `is_alone` is whether the
    /// selection is only in that block.
    fn goes_away(&self, index: usize, block: &Block, range: &Range<usize>, is_alone: bool) -> bool {
        let is_partly = is_alone && block.kind != BlockKind::SceneBreak;
        self.is_everything(range) || !can_join(block) && !is_partly && self.is_whole(index, range)
    }

    /// The cells between two blocks, in tables that a selection covers only part of.
    fn cells_between(&self, first: usize, last: usize, range: &Range<usize>) -> Option<Vec<usize>> {
        let mut cells = Vec::new();
        let mut table: Option<(Range<usize>, bool)> = None;
        for index in first + 1..last {
            let block = self.blocks.get(index)?;
            let Some(source) = table_in(&block.containers).map(|table| table.source.clone()) else {
                continue;
            };
            if table.as_ref().is_none_or(|(table, _)| *table != source) {
                table = Some((source, self.goes_away(index, block, range, false)));
            }
            let stays = table.as_ref().is_some_and(|(_, goes)| !goes);
            if stays {
                cells.push(index);
            }
        }
        Some(cells)
    }

    /// Whether a selection covers a block, or all of the table that it's in.
    pub fn is_whole(&self, index: usize, range: &Range<usize>) -> bool {
        self.room_of_whole(index)
            .is_some_and(|room| range.start <= room.start && room.end <= range.end)
    }

    /// Where letters can go in a block, or in all of the table that it's in.
    fn room_of_whole(&self, index: usize) -> Option<Range<usize>> {
        let block = self.blocks.get(index)?;
        if block.kind == BlockKind::SceneBreak {
            return Some(block.source.clone());
        }
        let blocks = &self.blocks;
        let ends = match table_in(&block.containers) {
            Some(table) => {
                let first = blocks.partition_point(|block| block.source.end <= table.source.start);
                let end = blocks.partition_point(|block| block.source.start < table.source.end);
                let is_shown = |block: &&Block| block.kind != BlockKind::TableRule;
                let mut rows = blocks.range(first..end)?.filter(is_shown);
                let first = rows.next()?;
                Some((first, rows.next_back().unwrap_or(first)))
            }
            None => Some((block, block)),
        };
        ends.map(|(first, last)| {
            inline::room(&self.text, first).start..inline::room(&self.text, last).end
        })
    }

    /// The containers of a list item that takes the place of the ones before it. It gets the number
    /// of the first one.
    fn renumbered(&self, containers: &[Container], gone: Range<usize>) -> Vec<Container> {
        let mut containers = containers.to_vec();
        let depth = containers.iter().rposition(has_marker).unwrap_or(0);
        if let Some(Container {
            kind:
                ContainerKind::Item {
                    number: Some(number),
                    ..
                },
            ..
        }) = containers.get_mut(depth)
        {
            let mut numbers = gone.filter_map(|index| {
                let container = self.blocks.get(index)?.containers.get(depth)?;
                match container.kind {
                    ContainerKind::Item { number, .. } if self.starts_at(index, container) => {
                        number
                    }
                    _ => None,
                }
            });
            *number = numbers.next().unwrap_or(*number);
        }
        containers
    }

    /// The markdown around some pieces, with a blank line above each of the ones in `blanks`. The
    /// atoms in `codes` are written as character codes.
    pub fn frame(
        &self,
        layout: &Layout<'_>,
        symbols: Symbols,
        codes: &[usize],
        blanks: &[usize],
    ) -> Frame {
        let Layout { plan, breaks, .. } = layout;
        let mut frame = Frame {
            lead: String::new(),
            trail: String::new(),
            texts: Vec::new(),
            blank_breaks: Vec::new(),
            has_blank_before: false,
            has_blank_after: false,
        };
        let is_plain = matches!(symbols, Symbols::Plain | Symbols::Apart);
        let last_block = plan.region.end.saturating_sub(1);
        let ending = plan.ending.as_str();
        for index in 0..=plan.pieces.len() {
            let above = index
                .checked_sub(1)
                .and_then(|above| plan.pieces.get(above));
            let piece = plan.pieces.get(index);
            let is_changed = |piece: Option<&Piece>| {
                piece.is_some_and(|piece| piece.is_changed || piece.is_moved && is_plain)
            };
            let line_break = index
                .checked_sub(1)
                .and_then(|line_break| breaks.get(line_break));
            let atom = line_break.and_then(|line_break| plan.wanted.atoms.get(*line_break));
            if let Some(piece) = piece.filter(|_| is_plain && is_changed(piece)) {
                let marker = |container: &Container| {
                    let new = self.new_marker(layout, index + 1, container);
                    new.filter(|_| plan.is_tidy).unwrap_or(Marker::Old)
                };
                let prefix = self.prefix(&piece.containers, marker, Symbols::Plain);
                // Indentation isn't part of the line break.
                let quotes = prefix.trim_end_matches([' ', '\t']).len();
                let space = usize::from(quotes > 0);
                let quotes = prefix.get(..quotes + space).unwrap_or("");
                let prefix = if plan.is_tidy { &prefix } else { quotes };
                let mut is_start = false;
                for (index, atom) in layout.atoms_of(index) {
                    let is_enter = plan.typed.contains(&index) && plan.pasted.is_none();
                    if atom.kind == AtomKind::LineBreak && !is_enter {
                        let line = markdown::line_start(&atom.text, atom.text.len());
                        let line_break = atom.text.get(..line).unwrap_or("");
                        frame.texts.push((index, [line_break, prefix].concat()));
                        is_start = true;
                    } else if is_start && atom.is_hidden {
                        frame.texts.push((index, String::new()));
                    } else {
                        is_start = false;
                    }
                }
            }
            if let Some(piece) = piece.filter(|_| symbols != Symbols::Left) {
                let mut atoms = layout.atoms_of(index);
                let typed = atoms.find(|(index, atom)| {
                    atom.kind == AtomKind::LineBreak
                        && plan.typed.contains(index)
                        && plan.pasted.is_none()
                });
                let marker = |container: &Container| {
                    let new = self.new_marker(layout, index + 1, container);
                    new.filter(|_| is_plain).unwrap_or(Marker::Old)
                };
                let prefix = self.prefix(&piece.containers, marker, Symbols::Plain);
                let text =
                    typed.map(|(index, atom)| (index, [&atom.text, prefix.as_str()].concat()));
                frame.texts.extend(text);
            }
            if let Some(piece) = piece.filter(|piece| piece.is_moved && is_plain) {
                let lines = layout.atoms_of(index);
                let lines = lines.filter(|(_, atom)| atom.kind == AtomKind::Fixed);
                let lines = lines.filter(|(_, atom)| atom.shown == "\n");
                let text = |atom: &Atom| self.indented_like(layout, index, piece, &atom.text);
                frame
                    .texts
                    .extend(lines.map(|(index, atom)| (index, text(atom))));
            }
            // A line that starts a block has the indentation of that instead of its own.
            let line = piece.filter(|piece| {
                let holds_formatting =
                    matches!(piece.kind, BlockKind::Paragraph | BlockKind::Heading(_));
                holds_formatting
                    && symbols != Symbols::Left
                    && (piece.is_moved && is_plain || piece.before.is_none())
            });
            if let Some((line_break, piece)) = line_break.zip(line) {
                let atoms = plan.wanted.atoms.iter().enumerate().skip(line_break + 1);
                let spaces = atoms.take_while(|(_, atom)| {
                    let is_space = matches!(atom.shown.as_str(), " " | "\t");
                    is_space && (atom.is_hidden || piece.is_moved)
                });
                frame
                    .texts
                    .extend(spaces.map(|(index, _)| (index, String::new())));
            }
            let is_left = symbols == Symbols::Left || !is_changed(above) && !is_changed(piece);
            let (mut trail, mut lead) = match (above, piece) {
                _ if !is_left => (
                    index.checked_sub(1).map_or(String::new(), |above| {
                        let below = self.blocks.get(plan.region.end).map(|block| &block.kind);
                        let below = piece.map(|piece| &piece.kind).or(below);
                        self.trail(layout, above, below, is_plain)
                    }),
                    piece.map_or(String::new(), |piece| {
                        self.lead(layout, index, piece, symbols)
                    }),
                ),
                (None, _) => (String::new(), self.symbols_before(plan.region.start).into()),
                (_, None) => (self.symbols_after(last_block).into(), String::new()),
                (Some(_), Some(piece)) => {
                    let text = atom.map_or("", |atom| atom.text.as_str());
                    let own = piece
                        .before
                        .map_or("", |before| self.symbols_before(before));
                    let lead = if text.ends_with(own) && !own.is_empty() {
                        text.len() - own.len()
                    } else {
                        markdown::line_start(text, text.len())
                    };
                    let (trail, lead) = text.split_at_checked(lead).unwrap_or((text, ""));
                    (trail.into(), lead.into())
                }
            };
            if !is_left && above.is_some() && piece.is_some() {
                let own = atom.map_or("", |atom| atom.text.as_str());
                let own = own.get(..markdown::line_break(own, 0)).unwrap_or("");
                let ending = if own.is_empty() { ending } else { own };
                trail.push_str(self.separator(above, piece, ending));
            }
            if blanks.contains(&index) {
                let shared = self.shared_containers(plan, index.checked_sub(1), index);
                let blank = self.blank_line(&shared);
                if piece.is_some() {
                    lead = [&blank, ending, &lead].concat();
                } else {
                    trail = [&trail, ending, &blank].concat();
                }
                frame.has_blank_before |= index == 0;
                frame.has_blank_after |= piece.is_none();
                frame.blank_breaks.extend(line_break);
            }
            match line_break {
                Some(line_break) if piece.is_some() => {
                    frame.texts.push((*line_break, trail + &lead));
                }
                _ if index == 0 => frame.lead = lead,
                _ => frame.trail = trail,
            }
        }
        frame.texts.extend(codes.iter().filter_map(|index| {
            let space = plan.wanted.atoms.get(*index)?;
            Some((*index, space_code(&space.text)?.into()))
        }));
        frame
    }

    /// The containers that two of a plan's pieces are both in. Past either end of the plan, it's the
    /// block there.
    fn shared_containers(&self, plan: &Plan, above: Option<usize>, below: usize) -> Vec<Container> {
        let outside = |block: Option<usize>| {
            let block = block.and_then(|block| self.blocks.get(block));
            block.map_or(&[][..], |block| &block.containers)
        };
        let above = above.and_then(|above| plan.pieces.get(above));
        let above = above.map_or_else(
            || outside(plan.region.start.checked_sub(1)),
            |above| &above.containers,
        );
        let below = plan.pieces.get(below);
        let below = below.map_or_else(|| outside(Some(plan.region.end)), |below| &below.containers);
        let shared = above
            .iter()
            .zip(below)
            .take_while(|(above, below)| above == below);
        shared.map(|(container, _)| container.clone()).collect()
    }

    /// The spaces at the start of a line that changes, which could make it another kind of block or
    /// go missing.
    pub fn places_for_codes(&self, plan: &Plan) -> Vec<usize> {
        let mut pieces = plan.pieces.iter();
        let mut is_start = true;
        let mut places = Vec::new();
        for (index, atom) in plan.wanted.atoms.iter().enumerate() {
            let is_changed = is_start && pieces.next().is_some_and(|piece| piece.is_changed);
            if is_changed && space_code(&atom.text).is_some() && !atom.is_code() {
                places.push(index);
            }
            is_start = atom.kind == AtomKind::BlockBreak;
        }
        places
    }

    /// Whether a block comes after a list item or footnote that it isn't in, with only blank lines
    /// between them.
    fn is_below_item(&self, index: usize) -> bool {
        let mut above = self.blocks.iter().take(index).rev();
        let above = above.find(|above| above.kind != BlockKind::Blank);
        let block = self.blocks.get(index);
        above.zip(block).is_some_and(|(above, block)| {
            let mut containers = above.containers.iter();
            containers.any(|container| {
                matches!(
                    container.kind,
                    ContainerKind::Item { .. } | ContainerKind::Footnote { .. }
                ) && !block.containers.contains(container)
            })
        })
    }

    /// The places where a blank line can go beside what changed or below what moved, as the pieces
    /// below them.
    pub fn places_for_blanks(&self, plan: &Plan) -> Vec<usize> {
        let kinds = |index: Option<usize>| {
            let piece = index.and_then(|index| plan.pieces.get(index))?;
            Some((piece.is_blank(), table_in(&piece.containers)))
        };
        let outside = |block: Option<usize>| {
            let block = block.and_then(|block| self.blocks.get(block))?;
            Some((block.kind == BlockKind::Blank, table_in(&block.containers)))
        };
        let is_changed = |index: Option<usize>| {
            let piece = index.and_then(|index| plan.pieces.get(index));
            piece.is_some_and(|piece| piece.is_changed)
        };
        let is_last_moved = plan.pieces.last().is_some_and(|piece| piece.is_moved);
        (0..=plan.pieces.len())
            .filter(|index| {
                let above_index = index.checked_sub(1);
                let above = kinds(above_index)
                    .or_else(|| outside(plan.region.start.checked_sub(1).filter(|_| *index == 0)));
                let below = kinds(Some(*index)).or_else(|| outside(Some(plan.region.end)));
                let is_end = is_last_moved && *index == plan.pieces.len();
                (is_changed(above_index) || is_changed(Some(*index)) || is_end)
                    && above.zip(below).is_some_and(|(above, below)| {
                        let is_in_table = above.1.is_some() && above.1 == below.1;
                        !above.0 && !below.0 && !is_in_table
                    })
            })
            .collect()
    }

    /// Which of the places for blank lines should have one even if markdown can do without. Items
    /// of the same list have none between them, as after Enter.
    pub fn places_set_apart(&self, plan: &Plan, places: &[usize]) -> Vec<usize> {
        let outside = |block: Option<usize>| Some(&self.blocks.get(block?)?.containers);
        let is_wanted = |place: &usize| {
            let above = place
                .checked_sub(1)
                .and_then(|above| plan.pieces.get(above));
            let below = plan.pieces.get(*place);
            let first = plan.region.start.checked_sub(1);
            let own = |piece: &Piece| piece.is_set_apart;
            let above_containers = above.map(|above| &above.containers);
            let below_containers = below.map(|below| &below.containers);
            let pair = above_containers
                .or_else(|| outside(first))
                .zip(below_containers.or_else(|| outside(Some(plan.region.end))));
            let is_right_below = self.line == EmptyLine::RightBelow;
            (above.is_some_and(own) || !is_right_below && below.is_some_and(own))
                && !pair.is_some_and(|(above, below)| are_in_one_list(above, below))
        };
        places.iter().copied().filter(is_wanted).collect()
    }

    fn symbols_before(&self, block: usize) -> &str {
        let block = self.blocks.get(block);
        block
            .and_then(|block| {
                let start = inline::room(&self.text, block).start;
                self.text.get(block.source.start..start)
            })
            .unwrap_or("")
    }

    fn symbols_after(&self, block: usize) -> &str {
        let block = self.blocks.get(block);
        block
            .and_then(|block| {
                let end = inline::room(&self.text, block).end;
                self.text.get(end..block.source.end)
            })
            .unwrap_or("")
    }

    /// Whether a piece is a heading that Tab moves with the line under it.
    fn keeps_underline(&self, piece: &Piece) -> bool {
        let underline = piece.after.map_or("", |after| self.symbols_after(after));
        piece.keeps_place && underline.contains(['\n', '\r'])
    }

    /// What's between two pieces that isn't a symbol of either, which is nothing between two cells
    /// of a row.
    fn separator<'a>(
        &'a self,
        above: Option<&Piece>,
        below: Option<&Piece>,
        ending: &'a str,
    ) -> &'a str {
        let above = above.and_then(|above| above.after);
        let below = below.and_then(|below| below.before);
        above
            .zip(below)
            .filter(|(above, below)| above + 1 == *below)
            .and_then(|(above, below)| {
                let (above, below) = (self.blocks.get(above)?, self.blocks.get(below)?);
                self.text.get(above.source.end..below.source.start)
            })
            .unwrap_or(ending)
    }

    /// The spaces before the fence of some code, past those of the list items it's in.
    pub fn fence_indentation(&self, block: &Block) -> &str {
        let line = self.text.get(block.source.start..block.content.start);
        let own = line.and_then(|line| line.get(self.prefix_length(block)..));
        let own = own.unwrap_or("");
        let fence = own.trim_start_matches(' ');
        let spaces = own.len() - fence.len();
        own.get(..spaces)
            .filter(|_| !fence.is_empty())
            .unwrap_or("")
    }

    /// Some lines of code that moves, with the indentation that it needs in the list items it's in
    /// now. The first line keeps what it has.
    fn indented_like(
        &self,
        layout: &Layout<'_>,
        index: usize,
        piece: &Piece,
        lines: &str,
    ) -> String {
        let block = piece.before.and_then(|before| self.blocks.get(before));
        let Some(block) = block.filter(|_| piece.is_moved) else {
            return lines.into();
        };
        let lead = self.text.get(block.source.start..block.content.start);
        let fence = block.source.start + self.prefix_length(block);
        let fence = markdown::skip_spaces(&self.text, fence);
        let width = if lead.is_some_and(|lead| lead.contains(['\n', '\r'])) {
            markdown::column(&self.text, fence)
        } else {
            let old = self.prefix(&block.containers, |_| Marker::Old, Symbols::Plain);
            old.len()
        };
        let containers = block.containers.iter();
        let quotes = containers.filter(|container| container.kind == ContainerKind::Quote);
        let quotes = quotes.count();
        let marker = |container: &Container| {
            let new = self.new_marker(layout, index, container);
            new.unwrap_or(Marker::Old)
        };
        let new = self.prefix(&piece.containers, marker, Symbols::Plain);
        let last = lines.ends_with('\n').then_some("");
        let lines = lines.split_inclusive('\n').chain(last).enumerate();
        let lines = lines.map(|(index, line)| {
            if index == 0 {
                return line.into();
            }
            let symbols = markdown::after_quotes(line, quotes);
            let text = line.trim_start_matches([' ', '\t', '>']);
            let is_blank = markdown::is_blank(text);
            let mut column = markdown::column(line, symbols);
            let mut rest = line.get(symbols..).unwrap_or("");
            while let Some(after) = rest.strip_prefix([' ', '\t']).filter(|_| column < width) {
                let start = line.len() - after.len();
                column = markdown::column(line, start);
                rest = after;
            }
            let new = if is_blank && column < width {
                new.trim_end()
            } else {
                &new
            };
            // Part of a tab stays as spaces.
            [new, &" ".repeat(column.saturating_sub(width)), rest].concat()
        });
        lines.collect()
    }

    fn trail(
        &self,
        layout: &Layout<'_>,
        index: usize,
        below: Option<&BlockKind>,
        is_plain: bool,
    ) -> String {
        let Some(piece) = layout.plan.pieces.get(index) else {
            return String::new();
        };
        let is_last_cell = !matches!(below, Some(BlockKind::TableCell { column: 1.., .. }));
        let own = piece.after.map_or("", |after| self.symbols_after(after));
        let is_spaces = own.chars().all(|character| matches!(character, ' ' | '\t'));
        match piece.kind {
            BlockKind::Heading(_) if self.keeps_underline(piece) => {
                self.indented_like(layout, index, piece, own)
            }
            BlockKind::Paragraph | BlockKind::Heading(_) if is_plain && !is_spaces => String::new(),
            // Without text, only a pipe makes the last cell of a row.
            BlockKind::TableCell { .. } if is_plain && is_last_cell && !own.contains('|') => {
                " |".into()
            }
            BlockKind::TableCell { .. } if is_plain && !own.starts_with([' ', '\t']) => {
                format!(" {own}")
            }
            _ if is_plain => self.indented_like(layout, index, piece, own),
            _ => own.into(),
        }
    }

    fn lead(&self, layout: &Layout<'_>, index: usize, piece: &Piece, symbols: Symbols) -> String {
        let plan = layout.plan;
        let is_plain = !symbols.are_own();
        let is_same_kind = |before: &usize| {
            let block = self.blocks.get(*before);
            block.is_some_and(|block| (block.kind == BlockKind::Blank) == piece.is_blank())
        };
        let own = piece.before.filter(is_same_kind);
        let own = own.map(|before| self.symbols_before(before));
        if matches!(piece.kind, BlockKind::TableCell { .. }) {
            let own = own.unwrap_or("");
            let is_top = piece.is_moved && is_plain && piece.containers.len() == 1;
            let own = if is_top {
                own.trim_start_matches(' ')
            } else {
                own
            };
            // Without text, only a pipe makes the first cell of a row.
            let is_first = matches!(piece.kind, BlockKind::TableCell { column: 0, .. });
            let needs_pipe = is_plain && is_first && !own.contains('|');
            let pipe = if needs_pipe { "| " } else { "" };
            let needs_space = !own.is_empty() && !own.ends_with([' ', '\t']);
            let space = if needs_space { " " } else { "" };
            return format!("{own}{space}{pipe}");
        }
        let has_spaces = piece.is_blank() && layout.atoms_of(index).next().is_some();
        if piece.is_blank() && (piece.is_new || has_spaces && is_plain) {
            return self.indentation(&piece.containers);
        }
        if let Some(own) = own.filter(|_| !is_plain) {
            return own.into();
        }
        if piece.is_blank() && !is_plain {
            return self.blank_line(&piece.containers);
        }
        if piece.is_blank() && (piece.is_moved || plan.typed.is_empty()) {
            let containers = if piece.is_moved {
                piece.containers.clone()
            } else {
                self.shared_containers(plan, index.checked_sub(1), index + 1)
            };
            let marker = |container: &Container| {
                let new = self.new_marker(layout, index, container);
                new.unwrap_or(Marker::Old)
            };
            let line = self.prefix(&containers, marker, Symbols::Plain);
            return line.trim_end().into();
        }
        let marker = |container: &Container| {
            if self.starts_in_piece(plan, index, container) {
                let place = self.place_left(piece, container).filter(|_| is_plain);
                let is_like_old = piece.is_moved && !plan.is_tidy || symbols == Symbols::Spaced;
                Marker::Here(place, self.marker_spaces(container, is_like_old))
            } else {
                let new = self.new_marker(layout, index, container);
                new.filter(|_| is_plain).unwrap_or(Marker::Old)
            }
        };
        let prefix = self.prefix(&piece.containers, marker, symbols);
        let underline = piece.after.map_or("", |after| self.symbols_after(after));
        match piece.kind {
            BlockKind::Paragraph | BlockKind::Blank => prefix,
            BlockKind::Heading(_) if self.keeps_underline(piece) => prefix,
            BlockKind::Heading(_) if !is_plain && underline.contains(['\n', '\r']) => prefix,
            BlockKind::Heading(level) => format!("{prefix}{} ", "#".repeat(level.into())),
            _ => {
                let own = own.unwrap_or("");
                let block = piece.before.and_then(|before| self.blocks.get(before));
                let old = block.map_or(0, |block| self.prefix_length(block));
                let own = own.get(old..).unwrap_or("");
                let block = block.filter(|_| piece.is_moved);
                let spaces = block.map_or("", |block| self.fence_indentation(block));
                let own = own.strip_prefix(spaces).unwrap_or(own);
                prefix + &self.indented_like(layout, index, piece, own)
            }
        }
    }

    /// The marker of a list item that starts in a piece above, if that's written again.
    fn new_marker(
        &self,
        layout: &Layout<'_>,
        index: usize,
        container: &Container,
    ) -> Option<Marker> {
        let plan = layout.plan;
        let first = *layout.first_pieces.get(container)?;
        let piece = plan.pieces.get(first).filter(|_| first < index)?;
        let is_written =
            (piece.is_changed || piece.is_moved) && self.starts_in_piece(plan, first, container);
        let atoms = layout.atoms_of(first);
        let spaces = atoms.take_while(|(_, atom)| atom.is_hidden && !piece.is_moved);
        let is_like_old = piece.is_moved && !plan.is_tidy;
        let spaces = spaces.count() + self.marker_spaces(container, is_like_old);
        let place = self.place_left(piece, container);
        is_written.then_some(Marker::New(place, spaces))
    }

    /// How many more spaces than one go after the marker of a list item that's written again.
    fn marker_spaces(&self, container: &Container, is_like_old: bool) -> usize {
        let start = container.source.start;
        let marker = self.text.get(start..).unwrap_or("");
        let symbol = marker.find(['-', '*', '+', '.', ')']).unwrap_or(0);
        let width = markdown::item_marker_width(&self.text, start);
        if is_like_old {
            width.saturating_sub(symbol + 2)
        } else {
            0
        }
    }

    /// Where the marker of the list item right around another one was, if a piece leaves only that.
    /// What was in it takes its place, so that it stays in line with the items below. One that Tab
    /// moves is in line with the list that it joins.
    fn place_left(&self, piece: &Piece, container: &Container) -> Option<usize> {
        let old = &self.blocks.get(piece.before?)?.containers;
        let depth = piece
            .containers
            .iter()
            .position(|other| other == container)?;
        let in_line = || {
            let start = container.source.start;
            let containers = &self.blocks.get(self.block_at(start))?.containers;
            let own = containers.get(depth)?;
            let outer = depth.checked_sub(1).and_then(|outer| containers.get(outer));
            // What's below the first line of a footnote doesn't line up with that.
            let is_after_label = outer.is_some_and(|outer| {
                matches!(outer.kind, ContainerKind::Footnote { .. })
                    && markdown::line_start(&self.text, start) <= outer.source.start
            });
            (own.source.start == start && !is_after_label).then_some(start)
        };
        if let Some(place) = piece.keeps_place.then(in_line).flatten() {
            return Some(place);
        }
        let last = old.get(depth).filter(|_| piece.is_moved)?;
        let is_item = matches!(last.kind, ContainerKind::Item { .. });
        (is_item && old.get(depth + 1) == Some(container)).then_some(last.source.start)
    }

    /// Whether a numbered list that a plan moves outwards becomes one with the list below it.
    pub fn joins_moved_list(&self, plan: &Plan, after: &Self) -> bool {
        // How many quotes the first list item is in, and its marker without the number.
        let marker = |section: &'_ Self, index: usize| -> Option<(usize, char)> {
            let containers = &section.blocks.get(index)?.containers;
            let depth = containers.iter().position(has_marker)?;
            let item = containers.get(depth)?;
            let source = section.text.get(item.source.clone())?;
            let digits = source.trim_start_matches(|character: char| character.is_ascii_digit());
            let is_numbered = digits.len() < source.len();
            let symbol = digits.chars().next().filter(|_| is_numbered)?;
            Some((depth, symbol))
        };
        let is_outwards = |piece: &Piece| {
            let old = piece.before.and_then(|before| self.blocks.get(before));
            let depth = old.map_or(0, |old| old.containers.len());
            piece.is_moved && piece.containers.len() < depth
        };
        let below = self.next_shown(plan.region.end);
        let place = (after.blocks.len() + below).checked_sub(self.blocks.len());
        let blocks = place.and_then(|place| after.blocks.range(..place));
        let above =
            blocks.and_then(|mut blocks| blocks.rposition(|block| block.kind != BlockKind::Blank));
        let new = place.and_then(|place| marker(after, place));
        // An item that goes can be in the list below.
        let old = marker(self, below);
        let is_in_list_below = |index: usize| marker(self, index) == old;
        !plan.region.clone().any(is_in_list_below)
            && plan.pieces.last().is_some_and(is_outwards)
            && new.is_some()
            && above.and_then(|above| marker(after, above)) == new
    }

    /// Whether one of a plan's pieces is the first in a container, not counting blank lines.
    pub fn starts_in_piece(&self, plan: &Plan, index: usize, container: &Container) -> bool {
        let mut before = plan.pieces.iter().take(index).rev();
        match before.find(|before| !before.is_blank()) {
            Some(before) => !before.containers.contains(container),
            None => self.starts_at(plan.region.start, container),
        }
    }

    /// Whether a block is the first in a container, not counting blank lines.
    pub fn starts_at(&self, index: usize, container: &Container) -> bool {
        let mut before = self.blocks.range(..index).into_iter().flatten();
        let shown = before.rfind(|block| block.kind != BlockKind::Blank);
        shown.is_none_or(|shown| !shown.containers.contains(container))
    }

    /// The containers of one of a plan's pieces, and of what's above and below it.
    pub fn containers_beside<'a>(
        &'a self,
        plan: &'a Plan,
        index: usize,
    ) -> impl Iterator<Item = &'a [Container]> {
        let outside = |index: Option<usize>| Some(&self.blocks.get(index?)?.containers);
        let piece = |index: usize| Some(&plan.pieces.get(index)?.containers);
        let above = match index.checked_sub(1) {
            Some(above) => piece(above),
            None => outside(plan.region.start.checked_sub(1)),
        };
        let below = piece(index + 1).or_else(|| outside(Some(plan.region.end)));
        [above, piece(index), below]
            .into_iter()
            .flatten()
            .map(Vec::as_slice)
    }

    /// The length of the symbols of the containers that a block is in, on its first line.
    pub fn prefix_length(&self, block: &Block) -> usize {
        let line = block.source.start;
        let last = block
            .containers
            .iter()
            .rfind(|container| starts_in(container, block));
        let end = last.map_or_else(
            || markdown::skip_line_prefix(&self.text, line, &block.containers),
            |last| markdown::skip_item_marker(&self.text, last.source.start, &last.kind),
        );
        end.saturating_sub(line)
    }

    /// The fence of some code, if it has one.
    pub fn fence(&self, block: &Block) -> Option<Fence> {
        let start = block.source.start + self.prefix_length(block);
        let start = markdown::skip_spaces(&self.text, start);
        let mut lead = self.text.get(start..block.content.start)?.chars();
        let mark = lead.next().filter(|mark| matches!(mark, '`' | '~'))?;
        let line = self.text.get(start..)?;
        let close = self.text.get(block.content.end..block.source.end)?;
        let close = close.find(mark).map(|close| block.content.end + close);
        matches!(block.kind, BlockKind::Code { .. }).then(|| Fence {
            start,
            mark,
            length: line.len() - line.trim_start_matches(mark).len(),
            close,
        })
    }

    /// The same markdown with fences around the code in some blocks that has only indentation, and
    /// where each place is in it. If `closes_open` is set, code without a closing fence gets that
    /// too. Returns `None` if there is no such code.
    pub fn with_fences(
        &self,
        blocks: Range<usize>,
        closes_open: bool,
    ) -> Option<(Self, impl Fn(usize) -> usize)> {
        let mut text = String::new();
        let mut end = 0;
        let mut places = vec![(0, 0)];
        for index in blocks {
            let block = self.blocks.get(index)?;
            let open = self
                .fence(block)
                .filter(|fence| closes_open && fence.close.is_none());
            if let Some(open) = open {
                text.push_str(self.text.get(end..block.source.end)?);
                end = block.source.end;
                places.push((end, text.len()));
                text.push_str(self.line_ending_beside(index));
                text.push_str(&self.prefix(&block.containers, |_| Marker::Old, Symbols::Plain));
                text.push_str(self.fence_indentation(block));
                text.extend(iter::repeat_n(open.mark, open.length));
                places.push((end + 1, text.len() + 1));
                continue;
            }
            if !self.is_indented_code(block) {
                continue;
            }
            text.push_str(self.text.get(end..block.source.start)?);
            let marker = |container: &Container| {
                if has_marker(container) && starts_in(container, block) {
                    Marker::Here(None, 0)
                } else {
                    Marker::Old
                }
            };
            let prefix = self.prefix(&block.containers, |_| Marker::Old, Symbols::Plain);
            let ending = self.line_ending_beside(index);
            let code = self.inline(&(index..index + 1))?;
            let shown: String = code.atoms.iter().map(|atom| atom.shown.as_str()).collect();
            let runs = shown.split(|character| character != '`').map(str::len);
            let fence = "`".repeat(runs.max().unwrap_or(0).max(2) + 1);
            text.push_str(&self.prefix(&block.containers, marker, Symbols::Own));
            text.extend([&fence, ending, &prefix]);
            places.push((block.source.start, text.len()));
            for atom in &code.atoms {
                places.push((atom.screen_start, text.len()));
                if atom.shown == "\n" {
                    let line_break = markdown::line_break(&atom.text, 0);
                    text.push_str(atom.text.get(..line_break)?);
                    text.push_str(&prefix);
                } else {
                    text.push_str(&atom.text);
                }
            }
            end = block.source.end;
            places.push((end, text.len()));
            text.extend([ending, &prefix, &fence]);
            places.push((end + 1, text.len() + 1));
        }
        let place = move |offset: usize| {
            let next = places.partition_point(|(old, _)| *old <= offset);
            let (old, new) = places
                .get(next.saturating_sub(1))
                .copied()
                .unwrap_or((0, 0));
            let most = places.get(next).map_or(usize::MAX, |(_, new)| *new);
            (new + offset.saturating_sub(old)).min(most)
        };
        text.push_str(self.text.get(end..).filter(|_| end > 0)?);
        let mut section = Self::new(text);
        section.is_selected_beyond = self.is_selected_beyond;
        section.line = self.line;
        Some((section, place))
    }

    pub fn is_indented_code(&self, block: &Block) -> bool {
        let lead = self.text.get(block.source.start..block.content.start);
        matches!(block.kind, BlockKind::Code { .. })
            && !block.content.is_empty()
            && lead.is_some_and(|lead| !lead.contains(['\n', '\r']))
    }

    /// A blank line needs the symbols of the quotes it's in, but no indentation at its end.
    pub fn blank_line(&self, containers: &[Container]) -> String {
        self.indentation(containers).trim_end().into()
    }

    /// What a later line in some containers starts with.
    pub fn indentation(&self, containers: &[Container]) -> String {
        self.prefix(containers, |_| Marker::Old, Symbols::Plain)
    }

    /// What a line in some containers starts with.
    fn prefix(
        &self,
        containers: &[Container],
        marker: impl Fn(&Container) -> Marker,
        symbols: Symbols,
    ) -> String {
        let mut prefix = String::new();
        let outer = containers.iter().position(has_marker);
        for (index, container) in containers.iter().enumerate() {
            let marker = marker(container);
            match &container.kind {
                ContainerKind::Quote => prefix.push_str("> "),
                ContainerKind::Table => {}
                ContainerKind::Item { number, done } => {
                    let start = container.source.start;
                    let source = self.text.get(start..).unwrap_or("");
                    let after =
                        source.trim_start_matches(|character: char| character.is_ascii_digit());
                    let (symbols_of_kind, plain) = match number {
                        Some(_) => (&['.', ')'][..], '.'),
                        None => (&['-', '*', '+'][..], '-'),
                    };
                    // A new list has nothing to copy the symbol from, or one of the other kind.
                    let symbol = after.chars().next();
                    let symbol = symbol.filter(|symbol| symbols_of_kind.contains(symbol));
                    let symbol = symbol.unwrap_or(plain);
                    let block = self.blocks.get(self.block_at(start));
                    let is_old = block.is_some_and(|block| block.containers.contains(container));
                    let own = source.strip_suffix(after).filter(|_| is_old);
                    let digits = number.map_or(String::new(), |number| {
                        own.map_or_else(|| number.to_string(), String::from)
                    });
                    let place = match marker {
                        Marker::Here(None, _) if symbols.are_own() => Some(start),
                        Marker::Here(place, _) | Marker::New(place, _) => place,
                        Marker::Old => Some(start),
                    };
                    // The parser counts the columns of what's on a footnote's first line from the
                    // first symbol after its label, wherever that is.
                    let starts_footnote = marker == Marker::Old
                        && index
                            .checked_sub(1)
                            .and_then(|outer| containers.get(outer))
                            .is_some_and(|outer| {
                                matches!(outer.kind, ContainerKind::Footnote { .. })
                                    && markdown::line_start(&self.text, outer.source.start)
                                        == markdown::line_start(&self.text, start)
                            });
                    if let Some(place) = place.filter(|place| *place < self.text.len())
                        && !starts_footnote
                    {
                        self.indent_to(&mut prefix, place);
                    }
                    let spaces = match marker {
                        Marker::Here(_, spaces) => {
                            prefix.push_str(&digits);
                            let is_apart = symbols == Symbols::Apart && outer == Some(index);
                            prefix.push(if is_apart {
                                other_marker(symbol)
                            } else {
                                symbol
                            });
                            prefix.push_str(&" ".repeat(spaces + 1));
                            prefix.push_str(match done {
                                Some(true) => "[x] ",
                                Some(false) => "[ ] ",
                                None => "",
                            });
                            continue;
                        }
                        Marker::New(_, spaces) => digits.len() + 2 + spaces,
                        Marker::Old => {
                            let own = markdown::item_marker_width(&self.text, start);
                            own.max(digits.len() + 2)
                        }
                    };
                    prefix.push_str(&" ".repeat(spaces));
                }
                ContainerKind::Footnote { label } if matches!(marker, Marker::Here(..)) => {
                    prefix.push_str(&format!("[^{label}]: "));
                }
                // CommonMark has no footnotes. The parser wants four spaces, whatever the label.
                ContainerKind::Footnote { .. } => prefix.push_str("    "),
            }
        }
        prefix
    }

    /// Adds what a line has before a place, if that's only indentation after the symbols that are
    /// there already. This keeps tabs.
    fn indent_to(&self, prefix: &mut String, place: usize) {
        let column = markdown::column(&self.text, place);
        let width = markdown::column(prefix, prefix.len());
        // Markdown would make code of it.
        if column > width + 3 {
            return;
        }
        let start = markdown::line_start(&self.text, place);
        let line = self.text.get(start..place).filter(|line| {
            let rest = line.strip_prefix(prefix.trim_end_matches(' '));
            width <= column
                && rest.is_some_and(|rest| rest.contains('\t') && rest.trim().is_empty())
        });
        match line {
            Some(line) => *prefix = line.into(),
            None => prefix.push_str(&" ".repeat(column.saturating_sub(width))),
        }
    }
}

/// Where the fences of some code are, and what they're made of.
pub(crate) struct Fence {
    pub start: usize,
    pub mark: char,
    pub length: usize,
    /// Where the closing one starts, if there is one.
    pub close: Option<usize>,
}

/// Whether a selection has part of a link in it.
pub(crate) fn is_cut(link: &InlineLink, range: &Range<usize>) -> bool {
    range.start < link.source.end && link.source.start < range.end
}

fn other_marker(symbol: char) -> char {
    match symbol {
        '.' => ')',
        ')' => '.',
        '-' => '*',
        _ => '-',
    }
}

/// Where the pieces of a plan are, so that writing each of them doesn't go over all of it.
pub(crate) struct Layout<'a> {
    plan: &'a Plan,
    /// The breaks between the pieces.
    breaks: Vec<usize>,
    /// The first piece in each container.
    first_pieces: HashMap<&'a Container, usize>,
}

impl<'a> Layout<'a> {
    pub fn new(plan: &'a Plan) -> Self {
        let atoms = plan.wanted.atoms.iter().enumerate();
        let breaks = atoms.filter(|(_, atom)| atom.kind == AtomKind::BlockBreak);
        let mut first_pieces = HashMap::new();
        for (index, piece) in plan.pieces.iter().enumerate() {
            for container in &piece.containers {
                first_pieces.entry(container).or_insert(index);
            }
        }
        Self {
            plan,
            breaks: breaks.map(|(index, _)| index).collect(),
            first_pieces,
        }
    }

    /// The wanted atoms of a piece, and where they are.
    fn atoms_of(&self, piece: usize) -> impl Iterator<Item = (usize, &'a Atom)> + use<'a> {
        let above = piece.checked_sub(1).map(|above| self.breaks.get(above));
        let start = above.map_or(Some(0), |above| Some(above? + 1));
        let atoms = self.plan.wanted.atoms.iter().enumerate();
        let atoms = atoms.skip(start.unwrap_or(usize::MAX));
        atoms.take_while(|(_, atom)| atom.kind != AtomKind::BlockBreak)
    }
}

/// What's needed to split a block where an edit leaves an empty line, or adds a line break.
struct Lines {
    typed: Range<usize>,
    is_enter: bool,
    /// Whether what's typed is a line break, which can also go below the block.
    adds_line: bool,
    /// Whether the block stays when its first line has no text.
    has_symbols: bool,
    /// Whether the block ends with the line that changes.
    is_one_line: bool,
    /// The containers that the block isn't the first in.
    outside: Vec<Container>,
    /// The containers of the lines below, if nothing is left above them.
    below: Vec<Container>,
}

impl Lines {
    /// `index` is how many pieces come before this one.
    fn split(&self, wanted: &mut Inline, piece: Piece, index: usize) -> Vec<Piece> {
        let is_block_break = |atom: &Atom| atom.kind == AtomKind::BlockBreak;
        let mut atoms = 0..wanted.atoms.len();
        let breaks = wanted.atoms.iter().enumerate();
        let mut breaks = breaks
            .filter(|(_, atom)| is_block_break(atom))
            .map(|(index, _)| index);
        if let Some(before) = index.checked_sub(1).and_then(|before| breaks.nth(before)) {
            atoms.start = before + 1;
        }
        if let Some(after) = breaks.next() {
            atoms.end = after;
        }
        let mut lines: Vec<Range<usize>> = Vec::new();
        let mut start = atoms.start;
        for index in atoms.clone() {
            if wanted.atoms.get(index).is_some_and(Atom::is_break) {
                lines.push(start..index);
                start = index + 1;
            }
        }
        lines.push(start..atoms.end);
        let line_at = |atom: usize| lines.iter().position(|line| atom <= line.end);
        let is_empty: Vec<bool> = lines
            .iter()
            .map(|line| is_blank(part(&wanted.atoms, line.clone())))
            .collect();
        let is_empty = |line: usize| is_empty.get(line).copied().unwrap_or(true);
        let upper = line_at(self.typed.start).unwrap_or(0);
        let lower = line_at(self.typed.end).unwrap_or(0);

        let is_heading = matches!(piece.kind, BlockKind::Heading(_));
        let has_symbols = self.has_symbols || is_heading && (0..lines.len()).all(is_empty);
        let mut pieces: Vec<Piece> = Vec::new();
        let mut is_started = false;
        for (line, range) in lines.iter().enumerate() {
            let is_old = !(upper..=lower).contains(&line);
            // Above a line break at the start of a block, there is nothing for its symbols.
            let is_above = self.is_enter && line == upper && !is_empty(lower);
            let is_blank = is_empty(line) && (is_above || is_started || !has_symbols);
            let is_after = |previous: &Piece| previous.is_blank();
            let starts = !is_started
                || is_blank
                || pieces.last().is_some_and(is_after)
                || line == upper + 1 && self.is_one_line
                || line == 1 && is_empty(0) && has_symbols;
            if !starts {
                continue;
            }
            let is_continued = is_started;
            let mut new = piece.clone();
            if is_blank {
                new.kind = BlockKind::Blank;
                new.is_new = self.adds_line && line == lower;
                new.is_old_line = is_old;
                if is_continued || is_above {
                    new.before = None;
                    new.after = None;
                }
                new.can_join = is_continued || is_above;
                if is_above && !is_continued {
                    new.containers.clone_from(&self.outside);
                }
            } else {
                is_started = true;
                if is_continued {
                    let keeps_kind = !self.is_one_line;
                    new.before = None;
                    new.kind = if keeps_kind {
                        piece.kind.clone()
                    } else {
                        BlockKind::Paragraph
                    };
                    if !keeps_kind || !matches!(new.kind, BlockKind::Heading(_)) {
                        new.after = None;
                    }
                    new.can_join = pieces.last().is_some_and(is_after);
                } else if line > 0 {
                    new.can_join = true;
                    if line > lower {
                        new.containers.clone_from(&self.below);
                    }
                }
            }
            if is_continued && line > lower && self.is_one_line {
                new.containers.clone_from(&self.below);
            }
            new.can_leave = self.is_enter && line >= lower && is_continued && is_blank;
            if line > 0 {
                end_block(wanted, range.start.saturating_sub(1));
            }
            pieces.push(new);
        }
        pieces
    }
}

/// Puts a line break at the start or end of a table's cell outside the table. Nothing can go
/// anywhere else in it.
fn break_beside_cell(
    wanted: &mut Inline,
    cell: Piece,
    typed: &Range<usize>,
    is_enter: bool,
) -> Option<Vec<Piece>> {
    if !is_enter {
        return Some(vec![cell]);
    }
    let blank = Piece {
        kind: BlockKind::Blank,
        containers: Vec::new(),
        before: None,
        after: None,
        ..cell.clone()
    };
    let is_break = |atom: &&Atom| atom.kind == AtomKind::BlockBreak;
    let before = wanted.atoms.get(..typed.start)?;
    let after = wanted.atoms.get(typed.end..)?;
    let is_top = matches!(
        cell.kind,
        BlockKind::TableCell {
            row: 0,
            column: 0,
            ..
        }
    );
    let is_first = before
        .iter()
        .rev()
        .take_while(|atom| !is_break(atom))
        .all(|atom| atom.is_hidden);
    let is_last = after
        .iter()
        .take_while(|atom| !is_break(atom))
        .all(|atom| atom.is_hidden);
    end_block(wanted, typed.start);
    if is_first && (is_top || !is_last) {
        Some(vec![blank, cell])
    } else {
        is_last.then(|| vec![cell, blank])
    }
}

/// Leaves out the formatting of the spaces on a line that has nothing else, because symbols there
/// would keep it from being blank.
fn clear_empty_lines(wanted: &mut Inline, pieces: &[Piece]) {
    let lines = wanted
        .atoms
        .split_mut(|atom| atom.kind == AtomKind::BlockBreak);
    let empty = lines.zip(pieces);
    let empty = empty.filter(|(line, piece)| piece.is_changed && is_blank(line));
    for atom in empty.flat_map(|(line, _)| line) {
        atom.formats = Formats::default();
        atom.link = None;
    }
}

fn end_block(wanted: &mut Inline, line_break: usize) {
    if let Some(atom) = wanted.atoms.get_mut(line_break) {
        atom.kind = AtomKind::BlockBreak;
        atom.link = None;
    }
}

pub(crate) fn table_in(containers: &[Container]) -> Option<&Container> {
    let mut containers = containers.iter();
    containers.find(|container| container.kind == ContainerKind::Table)
}

/// The containers of a block once everything in a range above it is gone. The list items around it
/// that lose their first line go too.
fn without_emptied(containers: &[Container], gone: Range<usize>) -> Vec<Container> {
    let own = containers.iter().rposition(has_marker);
    let containers = containers.iter().enumerate().filter(|(depth, container)| {
        Some(*depth) == own || !has_marker(container) || !gone.contains(&container.source.start)
    });
    containers.map(|(_, container)| container.clone()).collect()
}

/// The containers of a block once some text above it, which was in `old`, is in `new`. What was
/// nested in a list item is then nested in the one that takes its place, if there is one.
fn moved(containers: &[Container], old: &[Container], new: &[Container]) -> Vec<Container> {
    let is_same_kind = |first: &Container, second: &Container| {
        std::mem::discriminant(&first.kind) == std::mem::discriminant(&second.kind)
    };
    let mut moved = Vec::new();
    let mut is_shared = true;
    for (depth, container) in containers.iter().enumerate() {
        is_shared = is_shared && old.get(depth) == Some(container);
        let other = new
            .get(depth)
            .filter(|other| is_same_kind(other, container));
        if !is_shared || !has_marker(container) && other.is_none() {
            moved.push(container.clone());
        } else {
            moved.extend(other.cloned());
        }
    }
    moved
}
