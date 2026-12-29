use std::{collections::BTreeSet, ops::Range};

use crate::{
    BlockFormat, Container, ContainerKind, ParagraphStyle, ViewMode,
    blocks::{Piece, Plan, can_join, has_marker, table_in},
    document::EmptyLine,
    formatting::{Edits, Replacement, Section, Typed, smallest_edit},
    inline::{Atom, AtomKind, Inline},
    markdown::{self, BlockKind, Formats},
};

/// An em space at the start of a paragraph. Markdown reads it as text.
const INDENT: &str = "\u{2003}";

/// More markdown than any block symbol or check box takes to write, with escapes and the symbols
/// of formatting around it, after the indents.
const LONGEST_TYPED_SYMBOL: usize = 64;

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

/// The edits that indent paragraphs or move list items, and where the selection is afterwards.
pub(crate) struct IndentChange {
    pub edits: Edits,
    pub start: usize,
    pub end: usize,
}

/// What each block of a section should be, and what it should be in.
struct Arrangement<'a, 'b> {
    section: &'a Section,
    /// The paragraphs to change, in order.
    chosen: &'b [usize],
    kinds: Vec<BlockKind>,
    containers: Vec<Vec<Container>>,
    /// Whether list items move in or out, which keeps the blank lines between them.
    moves_items: bool,
}

/// The blank lines between two blocks, or between one and an end of the draft.
struct Gap {
    above: Option<usize>,
    below: Option<usize>,
    lines: Range<usize>,
}

/// What symbols typed at the start of a paragraph begin.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Started {
    Block(BlockFormat),
    /// A check box, and whether it's ticked.
    Task(bool),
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
            moves_items: false,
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

    /// The blocks of the list that a block is in. `depth` is how many containers that list is in.
    fn list_around(&self, index: usize, depth: usize) -> Range<usize> {
        let outside = self.containers(index).get(..depth);
        self.stretch(index, |containers| {
            containers.get(..depth) == outside && containers.get(depth).is_some_and(is_item)
        })
    }

    fn outermost_list(&self, index: usize) -> Range<usize> {
        let mut own = self.containers(index).iter();
        let depth = own.position(is_item);
        depth.map_or(index..index + 1, |depth| self.list_around(index, depth))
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
        let is_bulleted_task = |own: &[Container]| {
            own.iter().rfind(|own| is_item(own)).is_some_and(|item| {
                matches!(
                    item.kind,
                    ContainerKind::Item {
                        number: None,
                        done: Some(_)
                    }
                )
            })
        };
        let tasks: Vec<usize> = self
            .chosen
            .iter()
            .copied()
            .filter(|index| !is_numbered && is_bulleted_task(self.containers(*index)))
            .collect();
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
        self.take_off_boxes(&tasks);
        self.count_items();
    }

    /// Takes the check box off the innermost item of each of some paragraphs.
    fn take_off_boxes(&mut self, paragraphs: &[usize]) {
        let mut unboxed: Vec<(Container, Container)> = Vec::new();
        for index in paragraphs {
            let own = self.containers(*index);
            let Some(item) = own.iter().rfind(|own| is_item(own)) else {
                continue;
            };
            let mut new = item.clone();
            if let ContainerKind::Item { done, .. } = &mut new.kind
                && done.is_some()
            {
                *done = None;
                unboxed.push((item.clone(), new));
            }
        }
        for containers in &mut self.containers {
            for container in containers.iter_mut() {
                if let Some((_, new)) = unboxed.iter().find(|(old, _)| old == container) {
                    *container = new.clone();
                }
            }
        }
    }

    /// Gives the innermost item of each paragraph a check box, or makes a bulleted item with one of
    /// a paragraph that isn't in a list. An item that has a box keeps it.
    fn make_tasks(&mut self, is_done: bool) {
        for index in self.chosen {
            if self.kinds.get(*index) == Some(&BlockKind::Blank)
                && self.containers(*index).iter().any(is_item)
            {
                self.leave_lists(*index);
            }
        }
        let mut boxed: Vec<(Container, Container)> = Vec::new();
        for index in self.chosen {
            let own = self.containers(*index);
            let Some(item) = own.iter().rfind(|own| is_item(own)) else {
                self.start_item(*index, false);
                let containers = self.containers.get_mut(*index);
                if let Some(ContainerKind::Item { done, .. }) = containers
                    .and_then(|containers| containers.last_mut())
                    .map(|item| &mut item.kind)
                {
                    *done = Some(is_done);
                }
                continue;
            };
            let mut new = item.clone();
            if let ContainerKind::Item { done, .. } = &mut new.kind
                && done.is_none()
            {
                *done = Some(is_done);
                boxed.push((item.clone(), new));
            }
        }
        for containers in &mut self.containers {
            for container in containers.iter_mut() {
                if let Some((_, new)) = boxed.iter().find(|(old, _)| old == container) {
                    *container = new.clone();
                }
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

    /// Moves some list items a level in or out, with everything in them. Each is the first block and
    /// how many containers the item is in. Where one of them can't move, all of that list stays.
    fn move_items(&mut self, items: &[(usize, usize)], is_in: bool) {
        self.moves_items = true;
        let lists: Vec<_> = items
            .iter()
            .map(|(index, depth)| (self.outermost_list(*index).start, *index, *depth))
            .collect();
        for items in lists.chunk_by(|(first, ..), (second, ..)| first == second) {
            let before = self.containers.clone();
            let mut items = items.iter();
            let moves = items.all(|(_, index, depth)| {
                let moved = if is_in {
                    self.move_in(*index, *depth)
                } else {
                    self.move_out(*index, *depth)
                };
                moved.is_some()
            });
            if !moves {
                self.containers = before;
            }
        }
        self.count_items();
    }

    /// Makes an item the last one in the item above it. Returns `None` if there's none at its level.
    fn move_in(&mut self, index: usize, depth: usize) -> Option<()> {
        let own = self.containers(index);
        let item = own.get(depth)?;
        let above = self.containers(self.above(index)?);
        let is_beside = above.get(..depth) == own.get(..depth);
        let parent = above
            .get(depth)
            .filter(|above| is_beside && is_item(above))?;
        let list = above.get(depth + 1).filter(|list| is_item(list));
        let is_numbered = number_of(list.unwrap_or(item)).is_some();
        let new = self.moved_item(index, item, list.unwrap_or(item), is_numbered.then_some(1));
        let new = [parent.clone(), new];
        for index in self.blocks_like(index, depth + 1) {
            self.replace_containers(index, depth..depth + 1, &new);
        }
        Some(())
    }

    /// Puts an item right after the one it's in. The rest of that one goes in it. Returns `None` if
    /// it isn't right inside another.
    fn move_out(&mut self, index: usize, depth: usize) -> Option<()> {
        let own = self.containers(index);
        let item = own.get(depth)?;
        let outer = depth.checked_sub(1)?;
        let parent = own.get(outer).filter(|parent| is_item(parent))?;
        let new = self.moved_item(index, item, parent, number_of(parent));
        let (inside, all) = (
            self.blocks_like(index, depth + 1),
            self.blocks_like(index, depth),
        );
        for index in inside.clone() {
            self.replace_containers(index, outer..depth + 1, std::slice::from_ref(&new));
        }
        for index in inside.end..all.end {
            self.replace_containers(index, outer..depth, std::slice::from_ref(&new));
        }
        let next = self.below(inside.end).filter(|next| *next < all.end);
        if let Some(next) = next {
            self.start_count(next, depth);
        }
        Some(())
    }

    /// Gives an item the number 1 if it's the first of a numbered list.
    fn start_count(&mut self, index: usize, depth: usize) {
        let own = self.containers(index);
        let above = self.above(index).map(|above| self.containers(above));
        let is_first = !above.is_some_and(|above| are_in_one_list(above, own));
        let item = own.get(depth).filter(|item| number_of(item).is_some());
        if let Some(item) = item.filter(|_| is_first) {
            let new = self.moved_item(index, item, item, Some(1));
            for index in self.blocks_like(index, depth + 1) {
                self.replace_containers(index, depth..depth + 1, std::slice::from_ref(&new));
            }
        }
    }

    /// The same item in another list, with a marker like another one's.
    fn moved_item(
        &self,
        index: usize,
        item: &Container,
        like: &Container,
        number: Option<u64>,
    ) -> Container {
        let done = match item.kind {
            ContainerKind::Item { done, .. } => done,
            _ => None,
        };
        Container {
            kind: ContainerKind::Item { number, done },
            source: like.source.start..self.section.text.len() + 1 + index,
        }
    }

    fn replace_containers(&mut self, index: usize, range: Range<usize>, new: &[Container]) {
        let is_blank = self.is_blank(index);
        let containers = self.containers.get_mut(index).filter(|_| !is_blank);
        if let Some(containers) = containers.filter(|containers| range.end <= containers.len()) {
            containers.splice(range, new.iter().cloned());
        }
    }

    /// Whether an item without text would be right below the text of the item it's in. Markdown
    /// reads its marker as more of that text, or as the line under a heading.
    fn needs_held_line(&self, above: usize, below: usize) -> bool {
        let (outer, own) = (self.containers(above), self.containers(below));
        let is_plain = matches!(
            own.get(outer.len()).map(|item| &item.kind),
            Some(ContainerKind::Item { done: None, .. })
        );
        is_plain
            && own.starts_with(outer)
            && outer.last().is_some_and(is_item)
            && matches!(
                self.kinds.get(above),
                Some(BlockKind::Paragraph | BlockKind::Source)
            )
            && !self.section.is_empty_marker(above)
            && self.section.is_empty_marker(below)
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
        if self.moves_items {
            let is_held = self.section.held_line(below).is_some();
            // Markdown ends an item at a blank line right below its empty first line.
            let is_split = self.section.is_empty_marker(above) && new.1.starts_with(new.0);
            return if self.needs_held_line(above, below) {
                count.max(1)
            } else if is_held || is_split {
                0
            } else {
                count
            };
        }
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
        let is_in_item = |containers: &[Container]| containers.iter().any(is_item);
        if matches!(self.kinds.get(index), Some(BlockKind::Heading(_)))
            || is_in_item(&containers) && !is_in_item(&block.containers)
        {
            let is_indent = |(_, atom): &Placed| atom.shown == INDENT;
            atoms = atoms.into_iter().skip_while(is_indent).collect();
        }
        // A tab is another width in another place.
        if self.moves_items && self.section.text.contains('\t') {
            leave_indentation(&mut atoms);
        }
        if !is_chosen {
            let moved = Piece {
                containers,
                is_moved: true,
                keeps_place: self.moves_items,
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
            let block = section.blocks.get(index)?;
            if piece.is_changed || piece.keeps_place {
                pieces
                    .changed
                    .push((pieces.pieces.len(), block.source.start));
            }
            if piece.keeps_place {
                pieces
                    .changed
                    .push((pieces.pieces.len(), block.content.start));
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
        let written = self.write_with(skipped, false);
        written.or_else(|| self.moves_items.then(|| self.write_with(skipped, true))?)
    }

    /// With `takes_next`, it also writes the indentation of what's below again, which could put
    /// that in an item that moves.
    fn write_with(&self, skipped: usize, takes_next: bool) -> Option<BlockChange<'a>> {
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
        let mut end = self.below(last + 1).unwrap_or(self.kinds.len());
        let mut next = end..end;
        if takes_next {
            let outer = self
                .containers(end)
                .first()
                .filter(|_| end < self.kinds.len());
            let is_in_same = |containers: &[Container]| {
                let first = containers.first().zip(outer);
                first.is_some_and(|(first, outer)| {
                    first == outer || is_item(first) && is_item(outer)
                })
            };
            next.end = self.stretch(end, is_in_same).end.min(self.kinds.len());
            end = next.end;
        }
        let draft = section.inline(&(start..end))?;

        let mut pieces = self.pieces(start..end, &draft, skipped)?;
        for piece in &mut pieces.pieces {
            piece.is_moved |= piece.before.is_some_and(|before| next.contains(&before));
        }
        let gaps = pieces.gaps(&section.text, &draft.gaps());
        let mut wanted = draft.clone();
        wanted.atoms = pieces.atoms.into_iter().map(|(_, atom)| atom).collect();
        let mut own = section.blocks.range(start..end)?;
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

/// Leaves out the spaces that don't show at the start of each line but the first.
fn leave_indentation(atoms: &mut Vec<Placed>) {
    let mut is_start = false;
    atoms.retain(|(_, atom)| {
        let is_indentation = is_start && atom.is_hidden && !atom.is_break();
        is_start = atom.is_break() || is_indentation;
        !is_indentation
    });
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
        let mut blocks = self.touched_blocks(range, is_start);
        blocks.retain(|index| self.blocks.get(*index).is_some_and(can_join));
        blocks
    }

    /// The same for blocks of any kind, except blank lines.
    pub fn touched_blocks(&self, range: &Range<usize>, is_start: bool) -> Vec<usize> {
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
                block.kind != BlockKind::Blank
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
                BlockFormat::BulletedList => {
                    is_in_list(false)
                        && !item.is_some_and(|item| {
                            matches!(item.kind, ContainerKind::Item { done: Some(_), .. })
                        })
                }
                BlockFormat::NumberedList => is_in_list(true),
                BlockFormat::TaskList => {
                    !is_empty_line
                        && item.is_some_and(|item| {
                            matches!(item.kind, ContainerKind::Item { done: Some(_), .. })
                        })
                }
                BlockFormat::Quote => containers.any(is_quote),
                BlockFormat::Paragraph => false,
            }
        })
    }

    /// The innermost list items with check boxes that some blocks are in, each once, with whether
    /// they're ticked.
    pub fn tasks_of(&self, blocks: &[usize]) -> Vec<(Container, bool)> {
        let mut tasks: Vec<(Container, bool)> = Vec::new();
        for index in blocks {
            let Some(block) = self.blocks.get(*index) else {
                continue;
            };
            let task = block
                .containers
                .iter()
                .rev()
                .find_map(|own| match own.kind {
                    ContainerKind::Item {
                        done: Some(is_done),
                        ..
                    } => Some((own.clone(), is_done)),
                    _ => None,
                });
            if let Some(task) = task.filter(|task| !tasks.contains(task)) {
                tasks.push(task);
            }
        }
        tasks
    }

    /// The character between the brackets of an item's check box.
    pub fn box_of(&self, item: &Container) -> Option<Range<usize>> {
        let source = self.text.get(item.source.start..)?;
        let digits = source.len()
            - source
                .trim_start_matches(|it: char| it.is_ascii_digit())
                .len();
        let open = markdown::skip_spaces(&self.text, item.source.start + digits + 1);
        let inside = open + 1..open + 2;
        let is_box = self.text.get(open..open + 1) == Some("[")
            && matches!(self.text.get(inside.clone()), Some(" " | "x" | "X"))
            && self.text.get(open + 2..open + 3) == Some("]");
        is_box.then_some(inside)
    }

    pub fn style(&self, index: usize) -> Option<ParagraphStyle> {
        let block = self.blocks.get(index)?;
        Some(match block.kind {
            BlockKind::Heading(level) => ParagraphStyle::Heading(level),
            _ if block.containers.iter().any(is_quote) => ParagraphStyle::Quote,
            _ => ParagraphStyle::Text,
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
            BlockFormat::TaskList if is_on => arrangement.make_tasks(false),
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

    /// Gives some paragraphs check boxes, after a typed box that is `symbol` characters long.
    ///
    /// Returns `None` if markdown can't say it.
    fn start_tasks(
        &self,
        paragraphs: &[usize],
        is_done: bool,
        symbol: usize,
    ) -> Option<BlockChange<'_>> {
        let mut arrangement = Arrangement::new(self, paragraphs);
        arrangement.make_tasks(is_done);
        arrangement.write(symbol)
    }

    /// Moves the list items that some blocks are in a level in or out. An item inside another one
    /// that moves goes along with that.
    ///
    /// Returns `None` if markdown can't say it.
    pub fn move_items(&self, blocks: &[usize], is_in: bool) -> Option<BlockChange<'_>> {
        let mut arrangement = Arrangement::new(self, &[]);
        let item = |index: &usize| {
            let own = arrangement.containers(*index);
            let depth = own.iter().rposition(is_item)?;
            Some((*index, depth, own.get(depth)?))
        };
        let touched: Vec<_> = blocks.iter().filter_map(item).collect();
        let is_touched = |own: &Container| touched.iter().any(|(.., item)| *item == own);
        let mut items: Vec<(usize, usize)> = Vec::new();
        for (index, depth, _) in &touched {
            let outer = arrangement.containers(*index).get(..*depth);
            if !outer.is_some_and(|outer| outer.iter().any(is_touched)) {
                let first = arrangement.blocks_like(*index, depth + 1).start;
                items.push((first, *depth));
            }
        }
        items.dedup();
        arrangement.move_items(&items, is_in);
        arrangement.write(0)
    }

    /// The indents that a paragraph starts with, or where the first one goes. Returns `None` in a
    /// list item, where Tab moves that instead.
    fn indent(&self, index: usize) -> Option<Range<usize>> {
        let block = self.blocks.get(index)?;
        let start = markdown::skip_spaces(&self.text, block.content.start);
        let rest = self.text.get(start..block.source.end)?;
        let length = rest.len() - rest.trim_start_matches(INDENT).len();
        let is_paragraph =
            block.kind == BlockKind::Paragraph && !block.containers.iter().any(is_item);
        is_paragraph.then_some(start..start + length)
    }

    /// The indents of a paragraph, if a place is before any of its other text.
    fn indent_at(&self, offset: usize) -> Option<Range<usize>> {
        let index = self.block_at(offset);
        let indent = self.indent(index)?;
        let inline = self.inline(&(index..index + 1))?;
        (inline.index_at(offset) <= inline.index_at(indent.end)).then_some(indent)
    }

    /// Where Tab puts an indent with the cursor at a place, if it does. A line of a paragraph
    /// can't have one, unless that's the first.
    pub fn place_for_indent(&self, offset: usize) -> Option<Range<usize>> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        if block.kind == BlockKind::Blank {
            let is_later_line =
                self.line == EmptyLine::OfParagraph && self.text_beside(index).0.is_some();
            let can_start = !is_later_line && table_in(&block.containers).is_none();
            return can_start.then_some(offset..offset);
        }
        let start = self.indent_at(offset)?.start;
        Some(start..start)
    }

    /// Three spaces in a row around a place at the start of a paragraph. Markdown would make code of
    /// one more.
    pub fn three_spaces(&self, offset: usize) -> Option<Range<usize>> {
        let index = self.block_at(offset);
        self.indent(index)
            .or_else(|| self.place_for_indent(offset))?;
        let inline = self.inline(&(index..index + 1))?;
        let atoms = inline.atoms.iter();
        let first = atoms.take_while(|atom| atom.shown == INDENT).count();
        let atoms = inline.atoms.iter().skip(first);
        let count = atoms.take_while(|atom| atom.shown == " ").count();
        let is_inside = (first..=first + count).contains(&inline.index_at(offset));
        let end = first + 2;
        let spaces = inline.source_of(first)?.start..inline.source_of(end)?.end;
        (is_inside && count > 2).then_some(spaces)
    }

    /// Puts an indent in place of a range, and leaves the cursor before the same text.
    pub fn type_indent(
        &self,
        place: Range<usize>,
        cursor: usize,
        formats: Option<Formats>,
    ) -> Replacement {
        let plain = Replacement {
            cursor: cursor.max(place.start) + INDENT.len(),
            edits: vec![(place.clone(), INDENT.into())],
            substitution: None,
            formats,
        };
        let block = self.blocks.get(self.block_at(place.start));
        let is_text = block.is_some_and(|block| block.kind != BlockKind::Blank);
        let kinds = |section: &Self| -> Vec<BlockKind> {
            let blocks = section.blocks.iter();
            blocks.map(|block| block.kind.clone()).collect()
        };
        if is_text && place.is_empty() && kinds(self) == kinds(&self.with_edits(&plain.edits)) {
            return plain;
        }
        let typed = self.replace(
            place,
            Typed::Text(INDENT),
            ViewMode::Hidden,
            Some(Formats::default()),
        );
        Replacement { formats, ..typed }
    }

    /// The indent that Backspace takes off with the cursor at a place, which can be after it.
    pub fn indent_beside(&self, offset: usize, mode: ViewMode) -> Option<Range<usize>> {
        let indent = self.indent_at(offset).filter(|indent| !indent.is_empty())?;
        // The symbols after it are characters of their own there.
        if mode == ViewMode::Faded && indent.end < offset {
            return None;
        }
        let end = offset.clamp(indent.start + INDENT.len(), indent.end);
        Some(end - INDENT.len()..end)
    }

    /// The indents between the start of a paragraph and the cursor, if there's text after them on
    /// the same line.
    pub fn indent_before(&self, offset: usize, mode: ViewMode) -> Option<Range<usize>> {
        if mode == ViewMode::Faded && self.is_inside_symbol(offset) {
            return None;
        }
        let indent = self.indent_at(offset).filter(|indent| !indent.is_empty())?;
        let line = self
            .text
            .get(indent.end..markdown::line_end(&self.text, indent.end))?;
        (indent.start < offset && !markdown::is_blank(line)).then_some(indent.start..offset)
    }

    /// A selection with the indents right below it, if the text after them joins the text above.
    pub fn with_indent_below(&self, range: Range<usize>) -> Range<usize> {
        let blocks = self.blocks_in(&range);
        let indent = || {
            let above = self.blocks.get(blocks.start)?;
            let inline = self.inline(&(blocks.start..blocks.start + 1))?;
            let mut head = inline.atoms.get(..inline.index_at(range.start))?.iter();
            let joins = can_join(above) && head.any(|atom| !atom.is_hidden);
            let indent = self.indent_at(range.end)?;
            (joins && !indent.is_empty()).then_some(indent)
        };
        match (blocks.len() > 1).then(indent).flatten() {
            Some(indent) => range.start..range.end.max(indent.end),
            None => range,
        }
    }

    /// Takes the indents off a paragraph in faded mode if deleting a range joins it to text above.
    pub fn joined_indent(
        &self,
        range: &Range<usize>,
        typed: Typed<'_>,
    ) -> Option<(Range<usize>, String)> {
        if range.is_empty() || matches!(typed, Typed::LineBreak(_)) {
            return None;
        }
        let next = self.next_shown(self.block_at(range.end));
        let indent = self.indent(next)?;
        if indent.is_empty() || indent.end < range.end {
            return None;
        }
        let after = self.with_edits(&vec![(range.clone(), typed.text().into())]);
        let place = indent.start.max(range.end) + typed.text().len() - range.len();
        let block = after.blocks.get(after.block_at(place))?;
        let head = after.text.get(block.content.start..place)?;
        let joins = can_join(block) && !markdown::is_blank(head);
        joins.then(|| (indent.start.max(range.end)..indent.end, String::new()))
    }

    /// Takes an empty item out of the one it's in, if it has a blank line above it only until it has
    /// text, and nothing else is in it.
    pub fn leave_held_item(&self, offset: usize, formats: Option<Formats>) -> Option<Replacement> {
        let index = self.block_at(offset);
        self.held_line(index)?;
        let item = self
            .blocks
            .get(index)?
            .containers
            .iter()
            .rfind(|own| is_item(own))?;
        let below = self.blocks.get(self.next_shown(index + 1));
        if below.is_some_and(|below| below.containers.contains(item)) {
            return None;
        }
        let change = self.move_items(&[index], false)?;
        Some(Replacement {
            cursor: change.place(offset),
            edits: change.edits,
            substitution: None,
            formats,
        })
    }

    /// Whether a selection is only in code, frontmatter, raw source or something else that can't
    /// have formatting.
    pub fn is_in_source(&self, range: &Range<usize>) -> bool {
        let blocks = self.blocks_in(range);
        let block = self.blocks.get(blocks.start);
        blocks.len() == 1 && block.is_some_and(|block| !block.holds_formatting())
    }

    /// Whether Tab types a tab over a selection that's only in source. In front of raw source it
    /// would make code of that.
    pub fn takes_tab(&self, range: &Range<usize>, mode: ViewMode) -> bool {
        let block = self.blocks.get(self.block_at(range.start));
        block.is_some_and(|block| {
            let above = self.text.get(block.content.start..range.start);
            let is_in_front = above.is_none_or(markdown::is_blank);
            let is_inside = block.content.start <= range.start && range.end <= block.content.end;
            match block.kind {
                BlockKind::SceneBreak | BlockKind::TableRule => false,
                BlockKind::Source if is_in_front => false,
                _ => mode == ViewMode::Hidden || is_inside,
            }
        })
    }

    /// What Tab types in source. Markdown leaves as much indentation out of a line of code as its
    /// fence has, and all of a tab that's partly in that.
    pub fn tab_in_source(&self, range: &Range<usize>, mode: ViewMode) -> String {
        let index = self.block_at(range.start);
        let shown = |section: &Self| -> Option<String> {
            let atoms = section.inline(&(index..index + 1))?.atoms;
            Some(atoms.into_iter().map(|atom| atom.shown).collect())
        };
        let block = self.blocks.get(index);
        let spaces = block.map_or("", |block| self.fence_indentation(block));
        let typed = self.replace(range.clone(), Typed::Text("\t"), mode, None);
        let after = self.with_edits(&typed.edits);
        let is_left_out = range.is_empty() && !spaces.is_empty() && shown(&after) == shown(self);
        [if is_left_out { spaces } else { "" }, "\t"].concat()
    }

    /// Moves the list items among some blocks a level in or out, and adds an indent to the
    /// paragraphs or takes one off. One that's selected alone has to be selected from its start.
    ///
    /// `range` is the selection, and `is_beyond` whether it goes on in another section. Returns
    /// `None` if markdown can't say it.
    pub fn change_indents(
        &self,
        blocks: &[usize],
        range: &Range<usize>,
        is_in: bool,
        is_beyond: bool,
    ) -> Option<IndentChange> {
        let block = |index: &usize| self.blocks.get(*index);
        let mut tables = blocks.iter().filter_map(block);
        if tables.all(|block| table_in(&block.containers).is_some()) {
            return None;
        }
        let first = blocks.first().and_then(block)?;
        if first.kind == BlockKind::Blank {
            return None;
        }
        let is_whole = blocks.len() > 1
            || is_beyond
            || range.start < first.source.start
            || self.indent_at(range.start).is_some();
        let indents = blocks.iter().filter_map(|index| self.indent(*index));
        let edits: Edits = indents
            .filter(|_| is_whole)
            .flat_map(|indent| {
                if is_in {
                    vec![(indent.start..indent.start, INDENT.into())]
                } else {
                    self.take_indent(&indent)
                }
            })
            .collect();
        let place = |offset: usize| {
            edits.iter().fold(offset, |place, (range, text)| {
                if range.end <= offset {
                    place + text.len() - range.len()
                } else {
                    place - offset.saturating_sub(range.start)
                }
            })
        };
        let (start, end) = (place(range.start), place(range.end));
        let is_moved =
            |index: &&usize| block(index).is_some_and(|block| block.containers.iter().any(is_item));
        let items: Vec<usize> = blocks.iter().filter(is_moved).copied().collect();
        if items.is_empty() {
            return Some(IndentChange { edits, start, end });
        }
        let indented = (!edits.is_empty()).then(|| self.with_edits(&edits));
        let section = indented.as_ref().unwrap_or(self);
        if let Some(moved) = section.move_items(&items, is_in) {
            return Some(IndentChange {
                start: moved.place(start),
                end: moved.place(end),
                edits: if edits.is_empty() {
                    moved.edits
                } else {
                    vec![smallest_edit(0, &self.text, &moved.after)]
                },
            });
        }
        let lists = section.lists_around(&items)?;
        let (fenced, place) = section.with_fences(lists, true)?;
        let moved = fenced.move_items(&items, is_in)?;
        Some(IndentChange {
            start: moved.place(place(start)),
            end: moved.place(place(end)),
            edits: vec![smallest_edit(0, &self.text, &moved.after)],
        })
    }

    /// The blocks from the first of the lists that some items are in to the one below the last.
    fn lists_around(&self, items: &[usize]) -> Option<Range<usize>> {
        let arrangement = Arrangement::new(self, &[]);
        let list = |index: &usize| arrangement.outermost_list(*index);
        let end = self.next_shown(list(items.last()?).end) + 1;
        Some(list(items.first()?).start..end.min(self.blocks.len()))
    }

    /// Takes one indent off a paragraph. Without it, the text after it could start another block, and
    /// then it needs a backslash.
    fn take_indent(&self, indent: &Range<usize>) -> Edits {
        if indent.is_empty() {
            return Vec::new();
        }
        let first = indent.end - INDENT.len()..indent.end;
        let rest = self.text.get(first.end..).unwrap_or("");
        if rest.starts_with(char::is_alphabetic) || indent.len() > INDENT.len() {
            return vec![(first, String::new())];
        }
        self.replace(first, Typed::Nothing, ViewMode::Hidden, None)
            .edits
    }

    /// The blank line above the first item in another one, if it's only there because that item has
    /// no text yet. The other items around it have none between them.
    pub fn held_line(&self, index: usize) -> Option<usize> {
        let line = index.checked_sub(1)?;
        let above = self.blocks.get(line.checked_sub(1)?)?;
        let own = &self.blocks.get(index)?.containers;
        let is_blank = |index: usize| {
            let block = self.blocks.get(index);
            block.is_some_and(|block| block.kind == BlockKind::Blank)
        };
        let is_first = own.starts_with(&above.containers)
            && own.get(above.containers.len()).is_some_and(is_item)
            && above.containers.last().is_some_and(is_item);
        if !is_first
            || !is_blank(line)
            || !matches!(above.kind, BlockKind::Paragraph | BlockKind::Source)
            || !self.is_empty_marker(index)
        {
            return None;
        }
        let depth = above.containers.len().checked_sub(1)?;
        let list = Arrangement::new(self, &[]).list_around(index, depth);
        let is_loose = list.clone().any(|other| {
            let next = self
                .blocks
                .get(other + 1)
                .filter(|_| list.contains(&(other + 1)));
            let is_item = self.has_marker_at(other + 1) && !self.is_empty_marker(other + 1);
            let is_rest =
                other > index && next.is_some_and(|next| next.containers == above.containers);
            is_blank(other) && next.is_some() && (is_item || is_rest)
        });
        (!is_loose).then_some(line)
    }

    /// Whether a place is in an empty item, and what's above and below that is in two items of one
    /// list, which has no blank lines between its items. The empty item can be in a nested list.
    pub fn is_empty_item_in_tight_list(&self, offset: usize) -> bool {
        let index = self.block_at(offset);
        let arrangement = Arrangement::new(self, &[]);
        let shown_above = |index: usize| (0..index).rfind(|above| !arrangement.is_blank(*above));
        let Some(above) = shown_above(index) else {
            return false;
        };
        let containers = arrangement.containers(above);
        let below = arrangement.containers(self.next_shown(index + 1));
        let depth = shared_depth(containers, below);
        let is_numbered = containers.get(depth).and_then(number_of).is_some();
        let mut list = arrangement.stretch(above, |own| {
            own.get(..depth) == containers.get(..depth)
                && own
                    .get(depth)
                    .is_some_and(|own| is_item_of(own, is_numbered))
        });
        let is_between_items = |line: usize| {
            let above = shown_above(line).map_or(&[][..], |above| arrangement.containers(above));
            let below = arrangement.containers(line + 1);
            shared_depth(above, below) == depth && are_in_one_list(above, below)
        };
        self.is_empty_marker(index)
            && are_in_one_list(containers, below)
            && !list.any(|line| arrangement.is_blank(line) && is_between_items(line))
    }

    /// The same deletion without the blank line that it leaves between two items of one list.
    pub fn without_line_between_items(
        &self,
        deletion: Replacement,
        is_before: bool,
    ) -> Replacement {
        let after = self.with_edits(&deletion.edits);
        let arrangement = Arrangement::new(&after, &[]);
        let own = after.block_at(deletion.cursor);
        let is_between = |line: &usize| {
            let beside = line.checked_sub(1).zip(Some(line + 1));
            arrangement.is_blank(*line)
                && beside.is_some_and(|(above, below)| {
                    let (above, below) = (after.blocks.get(above), after.blocks.get(below));
                    above.zip(below).is_some_and(|(above, below)| {
                        are_in_one_list(&above.containers, &below.containers)
                    })
                })
        };
        let line = if is_before {
            Some(own + 1)
        } else {
            own.checked_sub(1)
        };
        let gone = line.filter(is_between).and_then(|line| {
            Some(after.blocks.get(line)?.source.start..after.blocks.get(line + 1)?.source.start)
        });
        let Some(gone) = gone else {
            return deletion;
        };
        let is_above = gone.end <= deletion.cursor;
        let cursor = deletion.cursor - if is_above { gone.len() } else { 0 };
        let text = after.text_with(&vec![(gone, String::new())]);
        Replacement {
            edits: vec![smallest_edit(0, &self.text, &text)],
            cursor,
            ..deletion
        }
    }

    /// The block format that a space typed at a place gives the paragraph there, because the only
    /// thing before it is a symbol for that. Also returns how long the symbol is, with the indents in
    /// front of it.
    fn typed_symbol(&self, offset: usize) -> Option<(Started, usize)> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let before = self.text.get(block.content.start..offset)?;
        let mut before = before;
        while let Some(rest) = before
            .strip_prefix(INDENT)
            .or_else(|| before.strip_prefix("&emsp;"))
        {
            before = rest;
        }
        if block.kind != BlockKind::Paragraph || before.len() > LONGEST_TYPED_SYMBOL {
            return None;
        }
        let inline = self.inline(&(index..index + 1))?;
        if let Some(typed) = self.typed_box(index, &inline, offset) {
            return Some(typed);
        }
        if !block.containers.iter().all(is_quote) {
            return None;
        }
        let before = inline.atoms.get(..inline.index_at(offset))?;
        let indents = before.iter().take_while(|atom| atom.shown == INDENT);
        let indents = indents.count();
        let before = before.get(indents..)?;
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
        Some((Started::Block(format), indents + before.len()))
    }

    /// A check box typed at the start of a paragraph, or of a list item that has none.
    fn typed_box(&self, index: usize, inline: &Inline, offset: usize) -> Option<(Started, usize)> {
        let block = self.blocks.get(index)?;
        let item = block.containers.iter().rfind(|own| is_item(own));
        let is_open = item.is_none_or(|item| {
            matches!(item.kind, ContainerKind::Item { done: None, .. })
                && self.starts_at(index, item)
        });
        if !is_open
            || block
                .containers
                .iter()
                .any(|own| own.kind == ContainerKind::Table)
        {
            return None;
        }
        let before = inline.atoms.get(..inline.index_at(offset))?;
        let is_text = |atom: &Atom| !atom.is_code() && atom.link.is_none() && !atom.is_hidden;
        if before.len() > 3 || !before.iter().all(is_text) {
            return None;
        }
        let symbol: String = before.iter().map(|atom| atom.shown.as_str()).collect();
        let is_done = match symbol.as_str() {
            "[]" | "[ ]" => false,
            "[x]" | "[X]" => true,
            _ => return None,
        };
        Some((Started::Task(is_done), before.len()))
    }

    /// What a space typed at a place turns the symbol before it into, once it's there as text. Also
    /// returns the cursor.
    ///
    /// If there's only a symbol on the paragraph's first line, the other lines stay a paragraph.
    pub fn start_block(&self, offset: usize, typed: &Replacement) -> Option<(Edits, usize)> {
        let (started, length) = self.typed_symbol(offset)?;
        let after = self.with_edits(&typed.edits);
        let index = after.paragraph_at(typed.cursor)?;
        let is_quote = started == Started::Block(BlockFormat::Quote);
        let indent = after.indent(index).filter(|_| is_quote);
        let indent = indent
            .and_then(|indent| after.text.get(indent))
            .unwrap_or("");
        let start = |section: &Self, symbol: usize| {
            let change = match started {
                Started::Block(format) => {
                    section.change_blocks(&[index], format, true, Some(symbol))?
                }
                Started::Task(is_done) => section.start_tasks(&[index], is_done, symbol)?,
            };
            let cursor = change.place(section.blocks.get(index)?.source.start);
            (!change.edits.is_empty()).then_some((change.edits, cursor))
        };
        let inline = after.inline(&(index..index + 1))?;
        let rest = inline.atoms.get(length..)?;
        let is_space = |atom: &&Atom| atom.is_space() && !atom.is_break();
        let line_break = length + rest.iter().take_while(is_space).count();
        let (edits, cursor) = if inline.atoms.get(line_break).is_some_and(Atom::is_break) {
            let without_symbol = after.with_empty_line(index, &inline, line_break)?;
            let (edits, cursor) = start(&without_symbol, 0)?;
            let text = without_symbol.text_with(&edits);
            (vec![smallest_edit(0, &after.text, &text)], cursor)
        } else {
            start(&after, length + 1)?
        };
        if indent.is_empty() {
            return Some((edits, cursor));
        }
        let started = after.with_edits(&edits);
        let indented = started.with_edits(&vec![(cursor..cursor, indent.into())]);
        let edits = vec![smallest_edit(0, &after.text, &indented.text)];
        Some((edits, cursor + indent.len()))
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
