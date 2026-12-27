use std::{collections::BTreeSet, ops::Range};

use crate::{
    BlockFormat, Container, ContainerKind,
    blocks::{Piece, Plan, can_join, has_marker},
    formatting::{Edits, Replacement, Section, smallest_edit},
    inline::{Atom, AtomKind, Inline},
    markdown::{BlockKind, Formats},
};

/// The edits that give some paragraphs another block format.
pub(crate) struct BlockChange<'a> {
    before: &'a str,
    pub edits: Edits,
    /// The part of the text that they're in.
    source: Range<usize>,
    /// All of the text afterwards.
    after: String,
    /// The edges of the characters that stay and the starts of the paragraphs that change, before
    /// and after.
    places: Vec<(usize, usize)>,
}

/// What each block of a section should be, and what it should be in.
struct Arrangement<'a, 'b> {
    section: &'a Section,
    /// The paragraphs to change, in order.
    chosen: &'b [usize],
    kinds: Vec<BlockKind>,
    containers: Vec<Vec<Container>>,
}

/// The blank lines between two blocks, or between one and an end of the draft.
struct Gap {
    above: Option<usize>,
    below: Option<usize>,
    lines: Range<usize>,
}

/// An atom of a plan, and its index in the draft if it was there.
type Placed = (Option<usize>, Atom);

/// The pieces of a plan so far.
struct Pieces {
    pieces: Vec<Piece>,
    atoms: Vec<Placed>,
    ending: String,
    /// Each one that changes, and where its line starts in the draft.
    changed: Vec<(usize, usize)>,
}

impl Pieces {
    /// `breaks` are the draft's own breaks that can go before it.
    fn push(&mut self, piece: Piece, breaks: &mut Vec<Placed>, atoms: Vec<Placed>) {
        if !self.pieces.is_empty() {
            let own = (!breaks.is_empty()).then(|| breaks.remove(0));
            self.atoms.push(own.unwrap_or_else(|| {
                let ending = self.ending.clone();
                let new = Atom::new(AtomKind::BlockBreak, ending, Formats::default(), None);
                (None, new)
            }));
        }
        self.pieces.push(piece);
        self.atoms.extend(atoms);
    }

    /// The symbols before each atom, and after the last. `own` is where they are in the draft.
    fn gaps(&self, text: &str, own: &[Range<usize>]) -> Vec<String> {
        let mut next = 0;
        let mut take = |end: usize| {
            let gaps = own.get(next..end.max(next)).unwrap_or(&[]).iter();
            next = end.max(next);
            gaps.filter_map(|gap| text.get(gap.clone()))
                .collect::<String>()
        };
        let last = self.atoms.iter().rposition(|(index, _)| index.is_some());
        let atoms = self.atoms.iter().enumerate();
        let mut gaps: Vec<String> = atoms
            .map(|(place, (index, _))| match index {
                Some(index) => take(index + 1),
                None if last.is_none_or(|last| place > last) => take(own.len()),
                None => String::new(),
            })
            .collect();
        gaps.push(take(own.len()));
        gaps
    }
}

impl BlockChange<'_> {
    /// Where a place in the text before the change is afterwards.
    pub fn place(&self, offset: usize) -> usize {
        if self.edits.is_empty() || offset < self.source.start {
            return offset;
        }
        let moved = |offset: usize| (offset + self.after.len()).saturating_sub(self.before.len());
        if offset > self.source.end {
            return moved(offset);
        }
        let next = self.places.partition_point(|(old, _)| *old <= offset);
        let last = next.checked_sub(1).and_then(|last| self.places.get(last));
        let start = self.source.start;
        let (old, new) = last.copied().unwrap_or((start, start));
        // The symbols after a character often stay as they are too.
        let end = new + offset.saturating_sub(old);
        let next = self.places.get(next).map(|(_, new)| *new);
        let is_before_next = end <= next.unwrap_or(moved(self.source.end));
        if is_before_next && self.before.get(old..offset) == self.after.get(new..end) {
            end
        } else {
            new
        }
    }
}

fn is_item(container: &Container) -> bool {
    matches!(container.kind, ContainerKind::Item { .. })
}

fn is_quote(container: &Container) -> bool {
    container.kind == ContainerKind::Quote
}

fn number_of(container: &Container) -> Option<u64> {
    match container.kind {
        ContainerKind::Item { number, .. } => number,
        _ => None,
    }
}

fn is_item_of(container: &Container, is_numbered: bool) -> bool {
    is_item(container) && number_of(container).is_some() == is_numbered
}

fn shared_depth(above: &[Container], below: &[Container]) -> usize {
    let pairs = above.iter().zip(below);
    pairs.take_while(|(above, below)| above == below).count()
}

/// Whether two blocks are in items of the same list, one after the other.
pub(crate) fn are_in_one_list(above: &[Container], below: &[Container]) -> bool {
    let depth = shared_depth(above, below);
    above.get(depth).zip(below.get(depth)).is_some_and(|pair| {
        let (above, below) = pair;
        is_item(above) && is_item_of(below, number_of(above).is_some())
    })
}

/// Whether two blocks can do without a blank line between them, because the second starts an item
/// of the list that the first is in, or of one nested right under it.
fn can_touch(above: &[Container], below: &[Container]) -> bool {
    let depth = shared_depth(above, below);
    let is_nested = above.len() == depth && above.last().is_some_and(is_item);
    are_in_one_list(above, below) || is_nested && below.get(depth).is_some_and(is_item)
}

impl<'a, 'b> Arrangement<'a, 'b> {
    fn new(section: &'a Section, chosen: &'b [usize]) -> Self {
        let blocks = section.blocks.iter();
        Self {
            section,
            chosen,
            kinds: blocks.clone().map(|block| block.kind.clone()).collect(),
            containers: blocks.map(|block| block.containers.clone()).collect(),
        }
    }

    /// Whether a block is only a blank line between others.
    fn is_blank(&self, index: usize) -> bool {
        self.kinds.get(index) == Some(&BlockKind::Blank)
            && !self.chosen.binary_search(&index).is_ok()
    }

    fn containers(&self, index: usize) -> &[Container] {
        self.containers.get(index).map_or(&[], Vec::as_slice)
    }

    fn old_containers(&self, index: usize) -> &[Container] {
        let block = self.section.blocks.get(index);
        block.map_or(&[], |block| &block.containers)
    }

    fn is_chosen(&self, index: usize) -> bool {
        self.chosen.contains(&index)
    }

    fn set_kind(&mut self, index: usize, new: BlockKind) {
        if let Some(kind) = self.kinds.get_mut(index) {
            *kind = new;
        }
    }

    /// The last block before an index that isn't a blank line.
    fn above(&self, index: usize) -> Option<usize> {
        (0..index).rev().find(|above| !self.is_blank(*above))
    }

    /// The first block from an index on that isn't a blank line.
    fn below(&self, index: usize) -> Option<usize> {
        (index..self.kinds.len()).find(|below| !self.is_blank(*below))
    }

    /// The blocks around one that have the same first containers, up to a depth.
    fn blocks_like(&self, index: usize, depth: usize) -> Range<usize> {
        let shared = self.containers(index).get(..depth);
        self.stretch(index, |containers| containers.get(..depth) == shared)
    }

    /// The blocks around one, with the blank lines between them, whose containers are as wanted.
    fn stretch(&self, index: usize, is_wanted: impl Fn(&[Container]) -> bool) -> Range<usize> {
        let goes_on = |other: &usize| self.is_blank(*other) || is_wanted(self.containers(*other));
        let above = (0..index).rev().take_while(goes_on);
        let start = above.filter(|above| !self.is_blank(*above)).last();
        let below = (index + 1..self.kinds.len()).take_while(goes_on);
        let end = below.filter(|below| !self.is_blank(*below)).last();
        start.unwrap_or(index)..end.unwrap_or(index) + 1
    }

    /// Takes a paragraph out of all the list items it's in. What's below it in those moves out of
    /// them too.
    fn leave_lists(&mut self, index: usize) {
        let items = self.containers(index).iter().filter(|own| is_item(own));
        let gone: Vec<Container> = items.cloned().collect();
        let rest = index..self.kinds.len();
        let is_inside = |arrangement: &Self, index: usize| {
            let mut containers = arrangement.containers(index).iter();
            arrangement.is_blank(index) || containers.any(|own| gone.contains(own))
        };
        for index in rest {
            if !is_inside(self, index) {
                break;
            }
            if let Some(containers) = self.containers.get_mut(index) {
                containers.retain(|own| !gone.contains(own));
            }
        }
    }

    /// A list item that starts at a block. It's written like another one, if there is one to join.
    /// The number is right if nothing in the list comes before it. No container in the draft has a
    /// source that ends past the text, so this isn't the same as any of them.
    fn new_item(
        &self,
        index: usize,
        like: Option<&Container>,
        is_numbered: bool,
        done: Option<bool>,
    ) -> Container {
        let length = self.section.text.len();
        let below = like.and_then(number_of);
        let first = below.map_or(1, |below| below.saturating_sub(1).max(1));
        let number = is_numbered.then_some(first);
        Container {
            kind: ContainerKind::Item { number, done },
            source: like.map_or(length, |like| like.source.start)..length + 1 + index,
        }
    }

    /// The item of a list that some new items are right below or above.
    fn item_beside(
        &self,
        new: &Range<usize>,
        depth: usize,
        is_numbered: bool,
    ) -> Option<Container> {
        let own = self.containers(new.start).get(..depth);
        let item = |index: usize| {
            let containers = self.containers(index);
            let item = containers.get(depth)?;
            (containers.get(..depth) == own && is_item_of(item, is_numbered)).then_some(item)
        };
        let waits = |index: &usize| {
            self.is_blank(*index)
                || self.is_chosen(*index) && !self.containers(*index).iter().any(is_item)
        };
        let below = || (new.end..self.kinds.len()).find(|index| !waits(index));
        let above = self.above(new.start).and_then(item);
        above.or_else(|| item(below()?)).cloned()
    }

    /// Makes a list item of a paragraph that isn't in a list.
    fn start_item(&mut self, index: usize, is_numbered: bool) {
        let depth = self.containers(index).len();
        let like = self.item_beside(&(index..index + 1), depth, is_numbered);
        let item = self.new_item(index, like.as_ref(), is_numbered, None);
        if let Some(containers) = self.containers.get_mut(index) {
            containers.push(item);
        }
        self.set_kind(index, BlockKind::Paragraph);
    }

    /// Gives all items of the list that a paragraph is in the other kind of marker. `depth` is how
    /// many containers that list is in.
    fn change_list(&mut self, index: usize, depth: usize, is_numbered: bool) {
        let symbol = |item: &Container| {
            let source = self.section.text.get(item.source.clone()).unwrap_or("");
            source
                .trim_start_matches(|it: char| it.is_ascii_digit())
                .chars()
                .next()
        };
        let own = self.containers(index);
        let outside = own.get(..depth);
        let own_symbol = own.get(depth).map(symbol);
        let list = self.stretch(index, |containers| {
            containers.get(..depth) == outside
                && containers
                    .get(depth)
                    .filter(|item| is_item(item))
                    .map(symbol)
                    == own_symbol
        });
        let like = self.item_beside(&list, depth, is_numbered);
        let mut last: Option<(Container, Container)> = None;
        for index in list {
            let Some(old) = self
                .containers(index)
                .get(depth)
                .filter(|item| is_item(item))
            else {
                continue;
            };
            let new = match &last {
                Some((last, new)) if last == old => new.clone(),
                _ => {
                    let done = match old.kind {
                        ContainerKind::Item { done, .. } => done,
                        _ => None,
                    };
                    let new = self.new_item(index, like.as_ref(), is_numbered, done);
                    last = Some((old.clone(), new.clone()));
                    new
                }
            };
            let containers = self.containers.get_mut(index);
            if let Some(item) = containers.and_then(|containers| containers.get_mut(depth)) {
                *item = new;
            }
        }
    }

    /// Makes headings or plain paragraphs that aren't in a list.
    fn make_text(&mut self, kind: &BlockKind) {
        for index in self.chosen {
            self.leave_lists(*index);
            let is_empty_line = self.kinds.get(*index) == Some(&BlockKind::Blank);
            if !is_empty_line || *kind != BlockKind::Paragraph {
                self.set_kind(*index, kind.clone());
            }
        }
    }

    fn make_list(&mut self, is_numbered: bool) {
        for index in self.chosen {
            let own = self.containers(*index);
            let depth = own.iter().rposition(is_item);
            let item = depth.and_then(|depth| own.get(depth));
            if self.kinds.get(*index) == Some(&BlockKind::Blank) {
                self.leave_lists(*index);
            } else if let Some(depth) = depth
                && !item.is_some_and(|item| is_item_of(item, is_numbered))
            {
                self.change_list(*index, depth, is_numbered);
            }
        }
        for index in self.chosen {
            if !self.containers(*index).iter().any(is_item) {
                self.start_item(*index, is_numbered);
            }
        }
        self.count_items();
    }

    /// Gives each new item that has another one above it the number after that.
    fn count_items(&mut self) {
        let mut above: Vec<Container> = Vec::new();
        for index in 0..self.kinds.len() {
            if self.is_blank(index) {
                continue;
            }
            let Some(containers) = self.containers.get_mut(index) else {
                break;
            };
            for depth in 0..containers.len() {
                let is_shared = containers.get(..depth) == above.get(..depth);
                let pair = containers.get_mut(depth).zip(above.get(depth));
                let Some((item, last)) = pair.filter(|_| is_shared) else {
                    break;
                };
                if item.source.end <= self.section.text.len() {
                    continue;
                }
                if let ContainerKind::Item {
                    number: Some(number),
                    ..
                } = &mut item.kind
                    && let Some(last_number) = number_of(last)
                {
                    let is_other = item.source != last.source;
                    *number = last_number.saturating_add(u64::from(is_other));
                }
            }
            above.clone_from(containers);
        }
    }

    /// Puts one quote around the paragraphs that aren't in one, or around all of them if `is_nested`
    /// is set. In a list it goes around the outermost items.
    fn add_quote(&mut self, is_nested: bool) {
        let is_quoted = |index: &usize| self.containers(*index).iter().any(is_quote);
        let chosen = self.chosen.iter().copied();
        let bare: Vec<usize> = chosen
            .filter(|index| is_nested || !is_quoted(index))
            .collect();
        let length = self.section.text.len();
        let new = Container {
            kind: ContainerKind::Quote,
            source: length..length + 1,
        };
        let mut done = BTreeSet::new();
        for index in bare {
            if done.contains(&index) {
                continue;
            }
            let own = self.containers(index);
            let item = own.iter().position(is_item);
            let depth = item.unwrap_or(own.len());
            let outside = own.get(..depth);
            let mut others = self.chosen.iter().map(|other| self.containers(*other));
            let quote = others.find_map(|other| {
                let quote = other.get(depth).filter(|quote| is_quote(quote))?;
                (other.get(..depth) == outside).then(|| quote.clone())
            });
            let quote = quote.unwrap_or_else(|| new.clone());
            let blocks = match item {
                Some(item) => self.blocks_like(index, item + 1),
                None => index..index + 1,
            };
            for index in blocks
                .filter(|index| !self.is_blank(*index))
                .collect::<Vec<_>>()
            {
                if let Some(containers) = self.containers.get_mut(index) {
                    containers.insert(depth, quote.clone());
                }
                done.insert(index);
            }
        }
    }

    /// Takes the paragraphs out of the innermost quote that each is in, with all of the list item
    /// right inside it.
    fn leave_quotes(&mut self) {
        let mut done = BTreeSet::new();
        for index in self.chosen {
            let own = self.containers(*index);
            let Some(depth) = own
                .iter()
                .rposition(is_quote)
                .filter(|_| !done.contains(index))
            else {
                continue;
            };
            let blocks = if own.get(depth + 1).is_some_and(is_item) {
                self.blocks_like(*index, depth + 2)
            } else {
                *index..index + 1
            };
            for index in blocks
                .filter(|index| !self.is_blank(*index))
                .collect::<Vec<_>>()
            {
                if let Some(containers) = self.containers.get_mut(index) {
                    containers.remove(depth);
                }
                done.insert(index);
            }
        }
    }

    fn is_changed(&self, index: usize) -> bool {
        let block = self.section.blocks.get(index);
        block.is_some_and(|block| {
            self.kinds.get(index) != Some(&block.kind) || self.containers(index) != block.containers
        })
    }

    /// How many blank lines should be in a gap.
    fn blank_count(&self, gap: &Gap) -> usize {
        let count = gap.lines.len();
        let Some((above, below)) = gap.above.zip(gap.below) else {
            return count;
        };
        let new = (self.containers(above), self.containers(below));
        let old = (self.old_containers(above), self.old_containers(below));
        let joins = are_in_one_list(new.0, new.1) && !are_in_one_list(old.0, old.1);
        if joins && (count == 1 || self.is_chosen(above) && self.is_chosen(below)) {
            return 0;
        }
        let is_set_apart = [above, below].iter().any(|index| {
            let is_heading = |kind: Option<&BlockKind>| matches!(kind, Some(BlockKind::Heading(_)));
            let old_kind = self.section.blocks.get(*index).map(|block| &block.kind);
            self.is_chosen(*index)
                && (is_heading(self.kinds.get(*index)) != is_heading(old_kind)
                    || self.containers(*index) != self.old_containers(*index))
        });
        let needs_line = !can_touch(new.0, new.1) && (is_set_apart || can_touch(old.0, old.1));
        count.max(usize::from(needs_line))
    }

    /// Whether a list item or footnote starts at a block.
    fn starts_item(&self, index: usize) -> bool {
        let above = self.above(index);
        let above = above.map_or(&[][..], |above| self.containers(above));
        let mut own = self.containers(index).iter();
        own.any(|own| has_marker(own) && !above.contains(own))
    }

    /// The piece for a block that isn't a blank line, with its atoms. `skipped` is how many atoms
    /// go from the start of a paragraph that changes.
    fn piece(
        &self,
        index: usize,
        atoms: Vec<Placed>,
        skipped: usize,
    ) -> Option<(Piece, Vec<Placed>)> {
        let block = self.section.blocks.get(index)?;
        let old = Piece::of(block, index);
        if !self.is_changed(index) {
            return Some((old, atoms));
        }
        let containers = self.containers(index).to_vec();
        let is_chosen = self.is_chosen(index);
        // The space that starts a link can be all of its text.
        let is_space = |(_, atom): &Placed| {
            let is_space = matches!(atom.shown.as_str(), " " | "\t");
            atom.is_hidden || is_space && atom.text == atom.shown && atom.link.is_none()
        };
        let had_symbol = is_chosen && skipped > 0;
        let skipped = if had_symbol { skipped } else { 0 };
        let mut atoms: Vec<Placed> = atoms.into_iter().skip(skipped).collect();
        // A space after a typed symbol and its space was there before those.
        let keeps_spaces = had_symbol && atoms.iter().any(|atom| !is_space(atom));
        if can_join(block) && !keeps_spaces {
            atoms = atoms.into_iter().skip_while(is_space).collect();
        }
        if !is_chosen {
            let moved = Piece {
                containers,
                is_moved: true,
                ..old
            };
            return Some((moved, atoms));
        }
        let kind = match self.kinds.get(index)? {
            heading @ BlockKind::Heading(_) => heading.clone(),
            _ if atoms.is_empty() && !self.starts_item(index) => BlockKind::Blank,
            _ => BlockKind::Paragraph,
        };
        if matches!(kind, BlockKind::Heading(_)) {
            join_lines(&mut atoms);
        }
        let changed = Piece {
            is_new: kind == BlockKind::Blank,
            kind,
            containers,
            before: None,
            after: None,
            is_changed: true,
            ..old
        };
        Some((changed, atoms))
    }

    /// What to write for some blocks and the blank lines between them.
    fn pieces(&self, blocks: Range<usize>, draft: &Inline, skipped: usize) -> Option<Pieces> {
        let section = self.section;
        let mut own: Vec<(Option<Placed>, Vec<Placed>)> = vec![(None, Vec::new())];
        for (index, atom) in draft.atoms.iter().enumerate() {
            let atom = (Some(index), atom.clone());
            if atom.1.kind == AtomKind::BlockBreak {
                own.push((Some(atom), Vec::new()));
            } else if let Some((_, atoms)) = own.last_mut() {
                atoms.push(atom);
            }
        }
        let mut own = own.into_iter();
        let mut pieces = Pieces {
            pieces: Vec::new(),
            atoms: Vec::new(),
            ending: section.line_ending_beside(blocks.start).into(),
            changed: Vec::new(),
        };
        let mut above = self.above(blocks.start);
        let mut next = blocks.start;
        loop {
            let inside = self.below(next).filter(|below| *below < blocks.end);
            let gap = Gap {
                above,
                below: inside.or((blocks.end < self.kinds.len()).then_some(blocks.end)),
                lines: next..inside.unwrap_or(blocks.end),
            };
            let lines: Vec<_> = own.by_ref().take(gap.lines.len()).collect();
            let block = inside.and_then(|_| own.next());
            let (block_break, atoms) = block.unwrap_or_default();
            let breaks = lines
                .iter()
                .filter_map(|(line_break, _)| line_break.clone());
            let mut breaks: Vec<Placed> = breaks.chain(block_break).collect();
            let mut beside = [gap.above, gap.below].into_iter().flatten();
            if beside.any(|index| self.is_changed(index)) {
                for _ in 0..self.blank_count(&gap) {
                    pieces.push(self.blank_line(&gap), &mut breaks, Vec::new());
                }
            } else {
                for (index, (_, atoms)) in gap.lines.clone().zip(lines) {
                    let line = Piece::of(section.blocks.get(index)?, index);
                    pieces.push(line, &mut breaks, atoms);
                }
            }
            let Some(index) = inside else {
                break;
            };
            let (piece, atoms) = self.piece(index, atoms, skipped)?;
            if piece.is_changed {
                let line = section.blocks.get(index)?.source.start;
                pieces.changed.push((pieces.pieces.len(), line));
            }
            pieces.push(piece, &mut breaks, atoms);
            above = Some(index);
            next = index + 1;
        }
        Some(pieces)
    }

    /// Finds the edits that make the section as it should be. Returns `None` if markdown can't say
    /// it. `skipped` is how many characters go from the start of each paragraph.
    fn write(&self, skipped: usize) -> Option<BlockChange<'a>> {
        let section = self.section;
        let mut blocks = 0..self.kinds.len();
        let Some(first) = blocks.find(|index| self.is_changed(*index)) else {
            return Some(BlockChange {
                before: &section.text,
                edits: Vec::new(),
                source: 0..0,
                after: section.text.clone(),
                places: Vec::new(),
            });
        };
        let last = blocks
            .rfind(|index| self.is_changed(*index))
            .unwrap_or(first);
        let start = self.above(first).map_or(0, |above| above + 1);
        let end = self.below(last + 1).unwrap_or(self.kinds.len());
        let draft = section.inline(&(start..end))?;

        let pieces = self.pieces(start..end, &draft, skipped)?;
        let gaps = pieces.gaps(&section.text, &draft.gaps());
        let mut wanted = draft.clone();
        wanted.atoms = pieces.atoms.into_iter().map(|(_, atom)| atom).collect();
        let mut own = section.blocks.get(start..end)?.iter();
        let first = own.next()?;
        let source = first.source.start..own.next_back().unwrap_or(first).source.end;
        let plan = Plan::for_blocks(start..end, draft, wanted, pieces.pieces, pieces.ending);
        let written = section.write_blocks(&plan, &gaps)?;
        let atoms = plan.wanted.atoms.iter().zip(&written.atoms);
        let edges = atoms.filter_map(|(atom, new)| {
            let old = atom.source.as_ref()?;
            Some([(old.start, new.start), (old.end, new.end)])
        });
        let starts = pieces.changed.into_iter();
        let starts = starts.filter_map(|(piece, line)| Some((line, *written.starts.get(piece)?)));
        let mut places: Vec<(usize, usize)> = edges.flatten().chain(starts).collect();
        places.sort_unstable();
        Some(BlockChange {
            before: &section.text,
            edits: written.edits,
            source,
            after: written.text,
            places,
        })
    }

    fn blank_line(&self, gap: &Gap) -> Piece {
        let above = gap.above.map_or(&[][..], |above| self.containers(above));
        let below = gap.below.map_or(&[][..], |below| self.containers(below));
        let shared = above.get(..shared_depth(above, below)).unwrap_or(&[]);
        Piece::blank_line(shared.to_vec())
    }
}

/// Puts one space in place of each line break and the spaces around it.
fn join_lines(atoms: &mut Vec<Placed>) {
    let mut line: Vec<Placed> = Vec::new();
    let mut is_line_start = false;
    for (index, mut atom) in std::mem::take(atoms) {
        if is_line_start && atom.is_hidden {
            continue;
        }
        is_line_start = atom.is_break();
        if is_line_start {
            while line.pop_if(|(_, last)| last.is_space()).is_some() {}
            atom.kind = AtomKind::Text;
            atom.text = " ".into();
            atom.shown = " ".into();
        }
        line.push((index, atom));
    }
    *atoms = line;
}

impl Section {
    /// The paragraph with the cursor, if a block command can change it. An empty line counts as one.
    pub fn paragraph_at(&self, offset: usize) -> Option<usize> {
        let index = self.block_at(offset);
        self.blocks.get(index).filter(|block| can_join(block))?;
        Some(index)
    }

    /// The paragraphs in a selection that a block command can change. One that the selection only
    /// ends right before isn't in it, also if the selection has symbols that its text starts with.
    /// `is_start` is whether the selection starts in this section.
    pub fn paragraphs_in(&self, range: &Range<usize>, is_start: bool) -> Vec<usize> {
        let blocks = self.blocks_in(range);
        let first = blocks.start;
        let is_reached = |index: usize| {
            let inline = self.inline(&(index..index + 1))?;
            let start = inline.atoms.iter().find(|atom| !atom.is_hidden);
            let start = start.map_or(inline.source.start, |atom| atom.screen_start);
            Some(start < range.end)
        };
        let is_chosen = |index: &usize| {
            self.blocks.get(*index).is_some_and(|block| {
                let is_first = is_start && *index == first;
                can_join(block)
                    && block.kind != BlockKind::Blank
                    && (is_first
                        || block.source.end < range.end
                        || is_reached(*index).unwrap_or(false))
            })
        };
        blocks.filter(is_chosen).collect()
    }

    pub fn has_block_format(&self, index: usize, format: BlockFormat) -> bool {
        self.blocks.get(index).is_some_and(|block| {
            let is_empty_line = block.kind == BlockKind::Blank;
            let mut containers = block.containers.iter();
            let item = containers.clone().rfind(|own| is_item(own));
            let is_in_list = |is_numbered| {
                !is_empty_line && item.is_some_and(|item| is_item_of(item, is_numbered))
            };
            match format {
                BlockFormat::Heading(level) => {
                    block.kind == BlockKind::Heading(level) && item.is_none()
                }
                BlockFormat::BulletedList => is_in_list(false),
                BlockFormat::NumberedList => is_in_list(true),
                BlockFormat::Quote => containers.any(is_quote),
                BlockFormat::Paragraph => false,
            }
        })
    }

    /// Gives some paragraphs a block format, or takes it off them if `is_on` isn't set. After a
    /// typed symbol, `symbol` is how many characters go from the start of each.
    ///
    /// Returns `None` if markdown can't say it.
    pub fn change_blocks(
        &self,
        paragraphs: &[usize],
        format: BlockFormat,
        is_on: bool,
        symbol: Option<usize>,
    ) -> Option<BlockChange<'_>> {
        let mut arrangement = Arrangement::new(self, paragraphs);
        match format {
            BlockFormat::BulletedList if is_on => arrangement.make_list(false),
            BlockFormat::NumberedList if is_on => arrangement.make_list(true),
            BlockFormat::Quote if is_on => arrangement.add_quote(symbol.is_some()),
            BlockFormat::Quote => arrangement.leave_quotes(),
            _ => {
                let kind = match format {
                    BlockFormat::Heading(level) if is_on => BlockKind::Heading(level),
                    _ => BlockKind::Paragraph,
                };
                arrangement.make_text(&kind);
            }
        }
        arrangement.write(symbol.unwrap_or(0))
    }

    /// The block format that a space typed at a place gives the paragraph there, because the only
    /// thing before it is a symbol for that. Also returns how long the symbol is.
    fn typed_symbol(&self, offset: usize) -> Option<(BlockFormat, usize)> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        if block.kind != BlockKind::Paragraph || !block.containers.iter().all(is_quote) {
            return None;
        }
        let inline = self.inline(&(index..index + 1))?;
        let before = inline.atoms.get(..inline.index_at(offset))?;
        let is_text = |atom: &Atom| !atom.is_code() && atom.link.is_none();
        if before.len() > 6 || !before.iter().all(is_text) {
            return None;
        }
        let symbol: String = before.iter().map(|atom| atom.shown.as_str()).collect();
        let format = match symbol.as_str() {
            "-" | "*" | "+" => BlockFormat::BulletedList,
            "1." | "1)" => BlockFormat::NumberedList,
            ">" => BlockFormat::Quote,
            "#" => BlockFormat::Heading(1),
            "##" => BlockFormat::Heading(2),
            "###" => BlockFormat::Heading(3),
            "####" => BlockFormat::Heading(4),
            "#####" => BlockFormat::Heading(5),
            "######" => BlockFormat::Heading(6),
            _ => return None,
        };
        Some((format, before.len()))
    }

    /// What a space typed at a place turns the symbol before it into, once it's there as text. Also
    /// returns the cursor.
    ///
    /// If there's only a symbol on the paragraph's first line, the other lines stay a paragraph.
    pub fn start_block(&self, offset: usize, typed: &Replacement) -> Option<(Edits, usize)> {
        let (format, length) = self.typed_symbol(offset)?;
        let after = self.with_edits(&typed.edits);
        let index = after.paragraph_at(typed.cursor)?;
        let start = |section: &Self, symbol: usize| {
            let change = section.change_blocks(&[index], format, true, Some(symbol))?;
            let cursor = change.place(section.blocks.get(index)?.source.start);
            (!change.edits.is_empty()).then_some((change.edits, cursor))
        };
        let inline = after.inline(&(index..index + 1))?;
        let rest = inline.atoms.get(length..)?;
        let is_space = |atom: &&Atom| atom.is_space() && !atom.is_break();
        let line_break = length + rest.iter().take_while(is_space).count();
        if !inline.atoms.get(line_break).is_some_and(Atom::is_break) {
            return start(&after, length + 1);
        }
        let without_symbol = after.with_empty_line(index, &inline, line_break)?;
        let (edits, cursor) = start(&without_symbol, 0)?;
        let text = without_symbol.with_edits(&edits).text;
        Some((vec![smallest_edit(0, &after.text, &text)], cursor))
    }

    /// The same draft with an empty line in place of the first line of a paragraph. Returns `None`
    /// if the rest wouldn't be a paragraph by itself.
    fn with_empty_line(&self, index: usize, inline: &Inline, line_break: usize) -> Option<Self> {
        let block = self.blocks.get(index)?;
        let below = inline.atoms.get(line_break + 1..)?;
        let indentation = below.iter().take_while(|atom| atom.is_hidden).count();
        let rest = below.get(indentation..)?;
        let quotes = self.blank_line(&block.containers);
        let space = if quotes.is_empty() { "" } else { " " };
        let empty_line = [self.line_ending_beside(index), &quotes, space].concat();
        let end = inline.source_of(line_break + indentation)?.end;
        let after = self.with_edits(&vec![(block.content.start..end, empty_line)]);

        let below = after.blocks.get(index + 1)?;
        let own = after.inline(&(index + 1..index + 2))?;
        let shown =
            |atoms: &[Atom]| -> String { atoms.iter().map(|atom| atom.shown.as_str()).collect() };
        let is_same = after.blocks.len() == self.blocks.len() + 1
            && below.kind == BlockKind::Paragraph
            && below.containers.len() == block.containers.len()
            && shown(&own.atoms) == shown(rest);
        is_same.then_some(after)
    }
}
