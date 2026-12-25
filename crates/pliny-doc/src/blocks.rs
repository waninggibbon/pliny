use std::ops::Range;

use crate::{
    Container, ContainerKind, ViewMode,
    formatting::{Section, Typed, stop_at},
    inline::{self, Atom, AtomKind, Inline},
    markdown::{self, Block, BlockKind, Formats},
};

/// A block as an edit should leave it.
#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub kind: BlockKind,
    pub containers: Vec<Container>,
    /// The blocks whose symbols go before and after its text, if it keeps any.
    before: Option<usize>,
    after: Option<usize>,
    pub is_changed: bool,
    /// Whether a list item, quote or footnote it was in is gone.
    is_moved: bool,
    /// Whether it can end up in the same block as the one above.
    pub can_join: bool,
    /// Whether it's text where there was none, which can be in the same quote or list item as
    /// what's beside it.
    pub is_new: bool,
    /// Whether it can end up outside the quotes and list items it's in, as the line after Enter
    /// does.
    pub can_leave: bool,
    /// Whether it's a line without text that the edit doesn't change, which can keep the symbols
    /// on it.
    pub is_old_line: bool,
}

/// What an edit should leave of some blocks.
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
    /// Spaces before that which continue some formatting.
    pub spaces: Range<usize>,
    pub link: Option<usize>,
    /// Whether a line that the edit empties goes away.
    pub is_short: bool,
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
    /// The same with so much space after the marker of a list item that what's below, with less
    /// indentation, isn't in it.
    Wide,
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
    /// Whether it has more than one space after the marker of a list item.
    pub is_wide: bool,
}

const SPACE_CODE: &str = "&#32;";

impl Plan {
    /// The blocks that stay as they are.
    pub fn unchanged(&self) -> impl Iterator<Item = usize> {
        let pieces = self.pieces.iter();
        let unchanged = pieces.filter(|piece| !piece.is_changed && !piece.is_moved);
        unchanged.filter_map(|piece| piece.before)
    }
}

impl Piece {
    fn of(block: &Block, index: usize) -> Self {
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

fn starts_in(container: &Container, block: &Block) -> bool {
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

impl Section {
    /// Works out what the blocks around a selection should be once something is typed over it.
    ///
    /// The text on both sides ends up in the first block, and that stays what it is. If nothing is
    /// left on its line, the last block stays what it is instead. Text doesn't join code, a table
    /// and so on: the ones that are selected whole go away, and the others lose only what's
    /// selected.
    ///
    /// With `is_short`, a line that the edit empties goes away. Returns `None` if there is none, or
    /// if nothing can be typed there.
    pub fn plan(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
        formats: Formats,
        mode: ViewMode,
        is_short: bool,
    ) -> Option<Plan> {
        let touched = self.blocks_in(range);
        let (first, last) = (touched.start, touched.end.checked_sub(1)?);
        let (above, below) = (self.blocks.get(first)?, self.blocks.get(last)?);
        let is_everything = self.is_everything(range);
        let goes = |index: usize, block: &Block| self.goes_away(index, block, range, first == last);
        let (above_goes, below_goes) = (goes(first, above), goes(last, below));
        let is_line = matches!(above.kind, BlockKind::SceneBreak | BlockKind::TableRule);
        let is_enter = matches!(typed, Typed::LineBreak(_));
        let goes_below = is_line && !above_goes && !matches!(typed, Typed::Nothing);
        let has_place = can_join(above) || above_goes;
        let is_merged = first == last
            || (has_place || goes_below) && (can_join(below) || below_goes)
            || !has_place && !goes_below && below_goes;

        let narrow = self.inline(&touched)?;
        let mut start = narrow.index_at(range.start);
        let mut end = narrow.index_at(range.end);
        if is_enter && start == end {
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
            && (is_enter || matches!(typed, Typed::Nothing));
        // Spaces that don't show go with the line break before them, if other text comes there.
        let last_removed = end.checked_sub(1).filter(|last| *last >= start);
        let ends_with_break =
            last_removed.is_some_and(|last| narrow.atoms.get(last).is_some_and(Atom::is_break));
        if ends_with_break && !is_blank(head_line) {
            let rest = narrow.atoms.iter().skip(end);
            end += rest.take_while(|atom| atom.is_hidden).count();
        }
        let keeps_below = first != last && !is_merged && can_join(below);
        let has_more_below = tail_line.len() < tail.len();
        if keeps_below && has_more_below && is_blank(tail_line) && !self.has_symbols(below) {
            end += tail_line.len() + 1;
        }
        let types_text = !typed
            .text()
            .chars()
            .all(|character| matches!(character, ' ' | '\t'))
            && !is_enter;
        let has_text = types_text || !is_blank(head) || is_merged && !is_blank(tail);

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
            main.is_new = true;
        }
        let mut has_symbols = !main.is_new && self.has_symbols(above);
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

        let last_piece = Piece::of(below, last);
        // An emptied line beside a block that stays doesn't need to.
        let is_above_empty =
            has_place && !has_text && !has_symbols && !is_enter && !kept.is_empty();
        let is_below_empty = kept.last() == Some(&last)
            && (can_join(below) || self.is_row_of_text(below))
            && is_blank(tail)
            && !self.has_symbols(below);
        let is_in_item = |index: usize| {
            let block = self.blocks.get(index);
            let last = if is_merged { &main } else { &last_piece };
            let marker = last
                .containers
                .iter()
                .rfind(|container| has_marker(container));
            marker
                .is_some_and(|marker| block.is_some_and(|block| block.containers.contains(marker)))
        };
        // Markdown ends a list item at a blank line right after an empty first one.
        let is_emptied = if is_merged {
            !has_text && !is_enter && has_symbols
        } else {
            can_join(below) && is_blank(tail) && self.has_symbols(below)
        };
        let empties_item = is_emptied && {
            let next = self.blocks.get(last + 1);
            next.is_some_and(|next| next.kind == BlockKind::Blank) && is_in_item(last + 2)
        };
        if is_short && !is_above_empty && !is_below_empty && !empties_item {
            return None;
        }

        let mut region = touched.clone();
        let mut around: Vec<Piece> = Vec::new();
        let next_can_join = |index: usize| {
            let block = self.blocks.get(index);
            block.is_some_and(|block| can_join(block) && block.kind != BlockKind::Blank)
        };
        if empties_item {
            region.end += 1;
            if !is_short {
                around.push(Piece::of(self.blocks.get(last + 1)?, last + 1));
            }
        } else if is_merged && first != last && can_join(below) {
            let is_gone = |container: &Container| {
                below.containers.contains(container) && !main.containers.contains(container)
            };
            while let Some(block) = self.blocks.get(region.end)
                && block.containers.iter().any(is_gone)
            {
                around.push(Piece {
                    containers: moved(&block.containers, &below.containers, &main.containers),
                    is_moved: true,
                    ..Piece::of(block, region.end)
                });
                region.end += 1;
            }
        }
        let has_blank = below.kind == BlockKind::Blank
            && self.blocks.get(touched.clone())?.iter().all(can_join);
        if has_blank && has_text && around.is_empty() && next_can_join(region.end) {
            around.push(Piece {
                can_join: true,
                ..Piece::of(self.blocks.get(region.end)?, region.end)
            });
            region.end += 1;
        }
        let before = first.checked_sub(1).filter(|before| {
            let is_line_gone = takes_last && above.kind == BlockKind::Blank;
            (above.kind == BlockKind::Blank && has_text || is_line_gone) && next_can_join(*before)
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
            stop_at(&draft, range.start, mode)?.link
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
            let next = if empties_item { last + 2 } else { last + 1 };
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
        match typed {
            Typed::Nothing => {}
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
        let mut wanted = draft.clone();
        wanted.replace(removed.clone(), added);
        for block in touched {
            let first = break_before(block).map_or(0, |index| index + 1);
            let source = draft.source_of(first);
            let codes = wanted.atoms.iter_mut();
            for atom in
                codes.filter(|atom| atom.text == SPACE_CODE && atom.source.as_ref() == source)
            {
                atom.text = " ".into();
            }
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
            let own = if takes_last { last } else { first };
            let is_one_line =
                self.is_one_line(own) || own != last && matches!(main.kind, BlockKind::Heading(_));
            let outside = main.containers.iter();
            let outside = outside.filter(|container| !self.starts_at(first, container));
            let outside = outside.cloned().collect();
            if is_cell(above) && !above_goes {
                if is_enter && !removed.is_empty() {
                    return None;
                }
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
                    has_symbols,
                    is_one_line,
                    outside,
                    below: moved(&below.containers, &below.containers, &main.containers),
                };
                pieces.extend(lines.split(&mut wanted, main, start));
            }
        }
        for index in kept {
            let block = self.blocks.get(index)?;
            let is_emptied = index == last && is_below_empty;
            pieces.push(Piece {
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
        (count + 1 == pieces.len()).then_some(Plan {
            region,
            draft,
            wanted,
            pieces,
            removed,
            added: added_atoms,
            typed: typed_atoms,
            spaces,
            link,
            is_short,
        })
    }

    /// A plan that changes only the formatting of some atoms.
    pub fn plan_to_format(
        &self,
        region: Range<usize>,
        wanted: Inline,
        atoms: Range<usize>,
    ) -> Option<Plan> {
        let blocks = self.blocks.get(region.clone())?.iter();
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
            link: None,
            is_short: false,
        })
    }

    /// Whether a block starts with symbols of its own, so that it stays when its text goes.
    fn has_symbols(&self, block: &Block) -> bool {
        let starts = |container: &Container| has_marker(container) && starts_in(container, block);
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let text = self.text.get(block.content.clone()).unwrap_or("");
        let has_lines = text.contains(['\n', '\r']);
        is_heading && !has_lines || block.containers.iter().any(starts)
    }

    /// Whether a block is a row of a table without any pipes, which goes away with its text.
    fn is_row_of_text(&self, block: &Block) -> bool {
        let start = markdown::line_start(&self.text, block.source.start);
        let row = self.text.get(start..).unwrap_or("");
        let row = row.split(['\n', '\r']).next().unwrap_or("");
        is_cell(block) && !row.contains('|')
    }

    fn is_everything(&self, range: &Range<usize>) -> bool {
        let everything = self.on_screen(0)..self.on_screen(self.text.len());
        *range == everything && self.blocks.len() > 1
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
            if stays && !self.is_row_of_text(block) {
                cells.push(index);
            }
        }
        Some(cells)
    }

    /// Whether a selection covers a block, or all of the table that it's in.
    fn is_whole(&self, index: usize, range: &Range<usize>) -> bool {
        let Some(block) = self.blocks.get(index) else {
            return false;
        };
        let blocks = &self.blocks;
        let ends = match table_in(&block.containers) {
            Some(table) => {
                let first = blocks.partition_point(|block| block.source.end <= table.source.start);
                let end = blocks.partition_point(|block| block.source.start < table.source.end);
                blocks.get(first).zip(blocks.get(end.saturating_sub(1)))
            }
            None => Some((block, block)),
        };
        ends.is_some_and(|(first, last)| {
            let content = if block.kind == BlockKind::SceneBreak {
                block.source.clone()
            } else {
                inline::room(&self.text, first).start..inline::room(&self.text, last).end
            };
            let covers = |part: &Range<usize>| range.start <= part.start && part.end <= range.end;
            covers(&content) && (!content.is_empty() || covers(&block.source))
        })
    }

    /// The containers of a list item that takes the place of the ones before it. It gets the number
    /// of the first one.
    fn renumbered(&self, containers: &[Container], gone: Range<usize>) -> Vec<Container> {
        let mut containers = containers.to_vec();
        let depth = containers.len().saturating_sub(1);
        if let Some(Container {
            kind:
                ContainerKind::Item {
                    number: Some(number),
                    ..
                },
            ..
        }) = containers.last_mut()
        {
            let numbers = gone.filter_map(|index| {
                let container = self.blocks.get(index)?.containers.get(depth)?;
                match container.kind {
                    ContainerKind::Item { number, .. } if self.starts_at(index, container) => {
                        number
                    }
                    _ => None,
                }
            });
            *number = numbers.fold(*number, u64::min);
        }
        containers
    }

    /// The markdown around some pieces, with a blank line above each of the ones in `blanks`. The
    /// atoms in `codes` are written as character codes.
    pub fn frame(&self, plan: &Plan, symbols: Symbols, codes: &[usize], blanks: &[usize]) -> Frame {
        let breaks: Vec<usize> = (0..plan.wanted.atoms.len())
            .filter(|index| {
                let atom = plan.wanted.atoms.get(*index);
                atom.is_some_and(|atom| atom.kind == AtomKind::BlockBreak)
            })
            .collect();
        let mut frame = Frame {
            lead: String::new(),
            trail: String::new(),
            texts: Vec::new(),
            blank_breaks: Vec::new(),
            has_blank_before: false,
            has_blank_after: false,
            is_wide: symbols == Symbols::Wide,
        };
        let is_plain = matches!(symbols, Symbols::Plain | Symbols::Wide);
        let last_block = plan.region.end.saturating_sub(1);
        let ending = self.line_ending_beside(plan.region.start);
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
            let is_left = symbols == Symbols::Left || !is_changed(above) && !is_changed(piece);
            let (mut trail, mut lead) = match (above, piece) {
                _ if !is_left => (
                    above.map_or(String::new(), |above| {
                        let below = self.blocks.get(plan.region.end).map(|block| &block.kind);
                        let below = piece.map(|piece| &piece.kind).or(below);
                        self.trail(above, below, is_plain)
                    }),
                    piece.map_or(String::new(), |piece| {
                        self.lead(plan, index, piece, symbols)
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
        let codes = codes.iter().map(|space| (*space, SPACE_CODE.into()));
        frame.texts.extend(codes);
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
            if is_changed && atom.text == " " && !atom.is_code() {
                places.push(index);
            }
            is_start = atom.kind == AtomKind::BlockBreak;
        }
        places
    }

    /// The places where a blank line can go beside what changed, as the pieces below them.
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
        (0..=plan.pieces.len())
            .filter(|index| {
                let above_index = index.checked_sub(1);
                let above = kinds(above_index)
                    .or_else(|| outside(plan.region.start.checked_sub(1).filter(|_| *index == 0)));
                let below = kinds(Some(*index)).or_else(|| outside(Some(plan.region.end)));
                (is_changed(above_index) || is_changed(Some(*index)))
                    && above.zip(below).is_some_and(|(above, below)| {
                        let is_in_table = above.1.is_some() && above.1 == below.1;
                        !above.0 && !below.0 && !is_in_table
                    })
            })
            .collect()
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

    fn trail(&self, piece: &Piece, below: Option<&BlockKind>, is_plain: bool) -> String {
        let is_last_cell = !matches!(below, Some(BlockKind::TableCell { column: 1.., .. }));
        let own = piece.after.map_or("", |after| self.symbols_after(after));
        let is_spaces = own.chars().all(|character| matches!(character, ' ' | '\t'));
        match piece.kind {
            BlockKind::Paragraph | BlockKind::Heading(_) if is_plain && !is_spaces => String::new(),
            // Without text, only a pipe makes the last cell of a row.
            BlockKind::TableCell { .. } if is_plain && is_last_cell && !own.contains('|') => {
                " |".into()
            }
            BlockKind::TableCell { .. } if is_plain && !own.starts_with([' ', '\t']) => {
                format!(" {own}")
            }
            _ => own.into(),
        }
    }

    fn lead(&self, plan: &Plan, index: usize, piece: &Piece, symbols: Symbols) -> String {
        let is_plain = symbols != Symbols::Own;
        let is_same_kind = |before: &usize| {
            let block = self.blocks.get(*before);
            block.is_some_and(|block| (block.kind == BlockKind::Blank) == piece.is_blank())
        };
        let own = piece.before.filter(is_same_kind);
        let own = own.map(|before| self.symbols_before(before));
        if matches!(piece.kind, BlockKind::TableCell { .. }) {
            let own = own.unwrap_or("");
            // Without text, only a pipe makes the first cell of a row.
            let is_first = matches!(piece.kind, BlockKind::TableCell { column: 0, .. });
            let needs_pipe = is_plain && is_first && !own.contains('|');
            let pipe = if needs_pipe { "| " } else { "" };
            let needs_space = !own.is_empty() && !own.ends_with([' ', '\t']);
            let space = if needs_space { " " } else { "" };
            return format!("{own}{space}{pipe}");
        }
        if let Some(own) = own.filter(|_| !is_plain) {
            return own.into();
        }
        if piece.is_blank() && !is_plain {
            return self.blank_line(&piece.containers);
        }
        if piece.is_blank() && plan.typed.is_empty() {
            let shared = self.shared_containers(plan, index.checked_sub(1), index + 1);
            return self.blank_line(&shared);
        }
        let is_first = |container: &Container| self.starts_in_piece(plan, index, container);
        let spaces = if symbols == Symbols::Wide { 4 } else { 1 };
        let prefix = self.prefix(&piece.containers, is_first, spaces);
        let underline = piece.after.map_or("", |after| self.symbols_after(after));
        match piece.kind {
            BlockKind::Paragraph | BlockKind::Blank => prefix,
            BlockKind::Heading(_) if !is_plain && underline.contains(['\n', '\r']) => prefix,
            BlockKind::Heading(level) => format!("{prefix}{} ", "#".repeat(level.into())),
            _ => {
                let own = own.unwrap_or("");
                let block = piece.before.and_then(|before| self.blocks.get(before));
                let old = block.map_or(0, |block| self.prefix_length(block));
                prefix + own.get(old..).unwrap_or("")
            }
        }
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
        let before = self.blocks.get(..index).unwrap_or(&[]).iter();
        let shown = before.rev().find(|block| block.kind != BlockKind::Blank);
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
    fn prefix_length(&self, block: &Block) -> usize {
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

    /// A blank line needs the symbols of the quotes it's in, but no indentation at its end.
    fn blank_line(&self, containers: &[Container]) -> String {
        self.prefix(containers, |_| false, 1).trim_end().into()
    }

    /// What a line in some containers starts with. A list item that starts there has `spaces` after
    /// its marker.
    fn prefix(
        &self,
        containers: &[Container],
        is_first: impl Fn(&Container) -> bool,
        spaces: usize,
    ) -> String {
        let mut prefix = String::new();
        for container in containers {
            let source = self.text.get(container.source.clone()).unwrap_or("");
            match &container.kind {
                ContainerKind::Quote => prefix.push_str("> "),
                ContainerKind::Table => {}
                ContainerKind::Item { number, done } => {
                    let digits = source.len()
                        - source
                            .trim_start_matches(|character: char| character.is_ascii_digit())
                            .len();
                    let after = source.get(digits..).unwrap_or("");
                    let symbol = after.chars().next().unwrap_or('-');
                    if is_first(container) {
                        if let Some(number) = number {
                            prefix.push_str(&number.to_string());
                        }
                        prefix.push(symbol);
                        prefix.push_str(&" ".repeat(spaces));
                        prefix.push_str(match done {
                            Some(true) => "[x] ",
                            Some(false) => "[ ] ",
                            None => "",
                        });
                        continue;
                    }
                    let start = container.source.start;
                    let column = start - markdown::line_start(&self.text, start);
                    let after = after.get(symbol.len_utf8()..).unwrap_or("");
                    let spaces = after.len() - after.trim_start_matches(' ').len();
                    let has_text = after
                        .get(spaces..)
                        .is_some_and(|text| !text.starts_with(['\n', '\r']));
                    let spaces = if has_text && spaces <= 4 { spaces } else { 1 };
                    let width = column.max(prefix.len()) + digits + 1 + spaces;
                    prefix.push_str(&" ".repeat(width.saturating_sub(prefix.len())));
                }
                ContainerKind::Footnote { label } if is_first(container) => {
                    prefix.push_str(&format!("[^{label}]: "));
                }
                // CommonMark has no footnotes. The parser wants four spaces, whatever the label.
                ContainerKind::Footnote { .. } => prefix.push_str("    "),
            }
        }
        prefix
    }
}

/// What's needed to split a block where an edit leaves an empty line, or adds a line break.
struct Lines {
    typed: Range<usize>,
    is_enter: bool,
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
                new.is_new = false;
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
            new.can_leave = self.is_enter && line >= lower && is_continued;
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
