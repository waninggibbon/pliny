use std::{
    fmt::Debug,
    ops::{Bound, Range, RangeBounds},
    sync::{Arc, OnceLock},
};

/// A block that knows its place in the text.
pub trait Placed: Clone + Debug {
    /// What else a group of these blocks holds.
    type About: Debug;

    /// The same block that many bytes further on. The number wraps around for one further back.
    #[must_use]
    fn moved(&self, by: usize) -> Self;
}

/// Some blocks that stay the same for as long as their own text does, whatever changes above or
/// below it.
#[derive(Debug)]
pub struct Group<T: Placed> {
    /// Where the blocks' text started when they were made. Their places count from the start of the
    /// section at that time.
    pub(crate) start: usize,
    pub(crate) blocks: Vec<T>,
    pub(crate) about: T::About,
}

/// The blocks of a section in order.
///
/// Most of the blocks are the same after an edit, but not their places. So this shares groups of
/// blocks with the list from before, and works out the places in a group when something asks for one
/// of its blocks.
#[derive(Clone, Debug)]
pub struct BlockList<T: Placed> {
    groups: Vec<PlacedGroup<T>>,
    count: usize,
}

#[derive(Debug)]
struct PlacedGroup<T: Placed> {
    /// Where its text starts now.
    start: usize,
    /// How many blocks are above it.
    above: usize,
    group: Arc<Group<T>>,
    /// The blocks with their places as they are now, unless the group has them.
    moved: OnceLock<Arc<[T]>>,
}

impl<T: Placed> Clone for PlacedGroup<T> {
    fn clone(&self) -> Self {
        Self {
            group: Arc::clone(&self.group),
            moved: self.moved.clone(),
            ..*self
        }
    }
}

impl<T: Placed> PlacedGroup<T> {
    /// The number wraps around if the group is further up now.
    fn moved_by(&self) -> usize {
        self.start.wrapping_sub(self.group.start)
    }

    fn blocks(&self) -> &[T] {
        let by = self.moved_by();
        if by == 0 {
            return &self.group.blocks;
        }
        self.moved.get_or_init(|| {
            self.group
                .blocks
                .iter()
                .map(|block| block.moved(by))
                .collect()
        })
    }
}

impl<T: Placed> FromIterator<(usize, Arc<Group<T>>)> for BlockList<T> {
    /// Each group comes with the place where its text starts.
    fn from_iter<I: IntoIterator<Item = (usize, Arc<Group<T>>)>>(groups: I) -> Self {
        let mut list = Self {
            groups: Vec::new(),
            count: 0,
        };
        list.extend(groups);
        list
    }
}

impl<T: Placed> Extend<(usize, Arc<Group<T>>)> for BlockList<T> {
    fn extend<I: IntoIterator<Item = (usize, Arc<Group<T>>)>>(&mut self, groups: I) {
        for (start, group) in groups {
            let above = self.count;
            self.count += group.blocks.len();
            self.groups.push(PlacedGroup {
                start,
                above,
                group,
                moved: OnceLock::new(),
            });
        }
    }
}

impl<T: Placed> BlockList<T> {
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        let after = self.groups.partition_point(|group| group.above <= index);
        let group = self.groups.get(after.checked_sub(1)?)?;
        group.blocks().get(index - group.above)
    }

    pub fn first(&self) -> Option<&T> {
        self.get(0)
    }

    pub fn last(&self) -> Option<&T> {
        self.get(self.count.checked_sub(1)?)
    }

    pub fn iter(&self) -> Blocks<'_, T> {
        Blocks {
            list: self,
            indexes: 0..self.count,
        }
    }

    /// Some of the blocks, or `None` if the range goes past the last one.
    pub fn range(&self, range: impl RangeBounds<usize>) -> Option<Blocks<'_, T>> {
        let start = match range.start_bound() {
            Bound::Included(start) => *start,
            Bound::Excluded(before) => before.checked_add(1)?,
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(last) => last.checked_add(1)?,
            Bound::Excluded(end) => *end,
            Bound::Unbounded => self.count,
        };
        (start <= end && end <= self.count).then_some(Blocks {
            list: self,
            indexes: start..end,
        })
    }

    /// How many blocks at the start something is true of. It can't be true of any block after one
    /// that it isn't true of.
    pub fn partition_point(&self, is_before: impl Fn(&T) -> bool) -> usize {
        let is_all_before = |group: &PlacedGroup<T>| group.blocks().last().is_none_or(&is_before);
        let index = self.groups.partition_point(is_all_before);
        self.groups.get(index).map_or(self.count, |group| {
            group.above + group.blocks().partition_point(&is_before)
        })
    }

    /// Every block with its place when it was made, and how far it is from there now.
    pub(crate) fn unmoved(&self) -> impl Iterator<Item = (usize, &T)> + Clone {
        self.groups.iter().flat_map(|placed| {
            let by = placed.moved_by();
            placed.group.blocks.iter().map(move |block| (by, block))
        })
    }

    /// The groups in order, with the place where the text of each starts.
    pub(crate) fn groups(&self) -> impl ExactSizeIterator<Item = (usize, &Arc<Group<T>>)> {
        self.groups.iter().map(|group| (group.start, &group.group))
    }

    /// The index of the group with a place in it.
    pub(crate) fn group_at(&self, offset: usize) -> usize {
        let after = self.groups.partition_point(|group| group.start <= offset);
        after.saturating_sub(1)
    }

    /// Where the text of a group starts. There is none for an index past the last one.
    pub(crate) fn group_start(&self, index: usize) -> Option<usize> {
        self.groups.get(index).map(|group| group.start)
    }

    /// The same list with other groups in place of some. The ones after them start `by` bytes
    /// further on, which wraps around.
    pub(crate) fn with_groups(
        &self,
        gone: Range<usize>,
        new: impl IntoIterator<Item = (usize, Arc<Group<T>>)>,
        by: usize,
    ) -> Self {
        let above = self.groups.get(..gone.start).unwrap_or_default();
        let mut list = Self {
            count: above
                .last()
                .map_or(0, |last| last.above + last.group.blocks.len()),
            groups: Vec::with_capacity(self.groups.len() + 1),
        };
        list.groups.extend_from_slice(above);
        list.extend(new);
        let below = self.groups.get(gone.end..).unwrap_or_default().iter();
        list.extend(below.map(|below| (below.start.wrapping_add(by), Arc::clone(&below.group))));
        list
    }

    /// How many blocks at the start and at the end of two lists are the same ones.
    pub(crate) fn shared_with(&self, other: &Self) -> (usize, usize) {
        let is_same = |(one, other): &(&PlacedGroup<T>, &PlacedGroup<T>)| {
            Arc::ptr_eq(&one.group, &other.group)
        };
        let count = |(one, _): (&PlacedGroup<T>, &PlacedGroup<T>)| one.group.blocks.len();
        let pairs = self.groups.iter().zip(&other.groups);
        let above = pairs.take_while(is_same).map(count).sum();
        let pairs = self.groups.iter().rev().zip(other.groups.iter().rev());
        let below = pairs.take_while(is_same).map(count).sum();
        (above, below)
    }
}

impl<T: Placed + PartialEq> PartialEq for BlockList<T> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other)
    }
}

impl<T: Placed + Eq> Eq for BlockList<T> {}

impl<'a, T: Placed> IntoIterator for &'a BlockList<T> {
    type Item = &'a T;
    type IntoIter = Blocks<'a, T>;

    fn into_iter(self) -> Blocks<'a, T> {
        self.iter()
    }
}

/// Some of the blocks in a list.
#[derive(Debug)]
pub struct Blocks<'a, T: Placed> {
    list: &'a BlockList<T>,
    indexes: Range<usize>,
}

impl<T: Placed> Clone for Blocks<'_, T> {
    fn clone(&self) -> Self {
        Self {
            list: self.list,
            indexes: self.indexes.clone(),
        }
    }
}

impl<'a, T: Placed> Iterator for Blocks<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<&'a T> {
        self.nth(0)
    }

    fn nth(&mut self, count: usize) -> Option<&'a T> {
        self.list.get(self.indexes.nth(count)?)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.indexes.size_hint()
    }
}

impl<T: Placed> DoubleEndedIterator for Blocks<'_, T> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, count: usize) -> Option<Self::Item> {
        self.list.get(self.indexes.nth_back(count)?)
    }
}

impl<T: Placed> ExactSizeIterator for Blocks<'_, T> {}
