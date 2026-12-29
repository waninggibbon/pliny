use std::{iter, ops::Range};

use pliny_doc::{RunKind, ScreenPosition, View, ViewBlock};

use crate::types::{
    BlockChange, Container, DraftError, StyledBlock, StyledRun, TextChange, TextRange,
};

/// Goes between blocks, so a text view makes a paragraph of each.
const BLOCK_BREAK: char = '\n';

/// Stands for a line break inside a block, where a text view starts a line in the same paragraph.
pub(crate) const LINE_BREAK: char = '\u{2028}';

/// A view as one string, with positions in UTF-16 units.
///
/// It keeps only where the blocks start. The string itself would be as long as the draft, and is
/// needed only when a text view starts from nothing.
pub(crate) struct Joined {
    view: View,
    /// There is one for each block.
    starts: Vec<usize>,
    length: usize,
}

/// How a character looks, whichever one it is.
#[derive(PartialEq)]
struct Look<'a> {
    kind: &'a RunKind,
    formats: pliny_doc::Formats,
    link: Option<&'a pliny_doc::Link>,
}

impl Joined {
    pub fn new(view: View) -> Self {
        let mut starts = Vec::with_capacity(view.blocks().len());
        let mut next = 0;
        for block in view.blocks() {
            starts.push(next);
            next += units(&block.text) + BLOCK_BREAK.len_utf16();
        }
        Self {
            view,
            starts,
            length: next.saturating_sub(BLOCK_BREAK.len_utf16()),
        }
    }

    pub fn length(&self) -> usize {
        self.length
    }

    pub fn text(&self) -> String {
        self.blocks_text(0..self.block_count())
    }

    pub fn styled_blocks(&self) -> Vec<StyledBlock> {
        self.styled(0..self.block_count())
    }

    pub fn screen_offset(&self, source: usize) -> usize {
        let position = self.view.screen_position(source);
        let block = self.view.blocks().get(position.block);
        let into = block.map_or(0, |block| units_before(&block.text, position.offset));
        self.start(position.block) + into
    }

    /// The place in the source that [`View::source_offset`] gives.
    pub fn source_offset(&self, offset: usize) -> Result<usize, DraftError> {
        let position = self.position(offset)?;
        let source = self.view.source_offset(position);
        source.ok_or(DraftError::NoSuchPosition)
    }

    /// Whether a block starts at a place on the page, and that is this place in the source.
    pub fn starts_block_at(&self, offset: usize, source: usize) -> bool {
        self.starts.binary_search(&offset).is_ok() && self.source_offset(offset) == Ok(source)
    }

    /// Where the source starts of something that stands for other text, such as a footnote's label,
    /// if the place is inside it.
    pub fn label_start(&self, offset: usize) -> Result<Option<usize>, DraftError> {
        let position = self.position(offset)?;
        let block = self.view.blocks().get(position.block);
        let run = block.into_iter().flat_map(|block| &block.runs).find(|run| {
            run.screen.start < position.offset
                && position.offset < run.screen.end
                && run.screen.len() != run.source.len()
        });
        Ok(run.map(|run| run.source.start))
    }

    /// The visible text in a range, with a line feed for every line break.
    pub fn plain_text(&self, range: &Range<usize>) -> Result<String, DraftError> {
        let (start, end) = (self.position(range.start)?, self.position(range.end)?);
        let blocks = self.view.blocks().range(start.block..=end.block);
        let blocks = blocks.ok_or(DraftError::NoSuchPosition)?;
        let parts = blocks.zip(start.block..).map(|(block, index)| {
            let from = if index == start.block {
                start.offset
            } else {
                0
            };
            let to = if index == end.block {
                end.offset
            } else {
                block.text.len()
            };
            let part = block.text.get(from..to).unwrap_or_default();
            part.replace("\r\n", "\n").replace('\r', "\n")
        });
        Ok(parts.collect::<Vec<_>>().join("\n"))
    }

    /// Whether a range is in one block and has nothing in it but prose. Prose on one side is
    /// enough for an empty range.
    pub fn is_prose(&self, range: &Range<usize>) -> Result<bool, DraftError> {
        let (start, end) = (self.position(range.start)?, self.position(range.end)?);
        let Some(block) = self.view.blocks().get(start.block) else {
            return Err(DraftError::NoSuchPosition);
        };
        if start.block != end.block {
            return Ok(false);
        }
        let runs = block.runs.iter();
        let is_prose = |run: &pliny_doc::Run| run.kind == RunKind::Prose;
        Ok(if range.is_empty() {
            let is_beside = |run: &&pliny_doc::Run| {
                run.screen.start <= start.offset && start.offset <= run.screen.end
            };
            block.text.is_empty() && !is_literal(block) || runs.filter(is_beside).any(is_prose)
        } else {
            let is_in_range = |run: &&pliny_doc::Run| {
                run.screen.start < end.offset && start.offset < run.screen.end
            };
            runs.filter(is_in_range).all(is_prose)
        })
    }

    /// Whether another view is the same one with other text in a range of one block. The new text
    /// has to start with the look that the old one started with.
    pub fn differs_only_in(
        &self,
        range: &Range<usize>,
        text: &str,
        other: &Self,
    ) -> Result<bool, DraftError> {
        let (start, end) = (self.position(range.start)?, self.position(range.end)?);
        let here = start.block..start.block + 1;
        let blocks = (self.view.blocks(), other.view.blocks());
        let Some((old, new)) = blocks.0.get(start.block).zip(blocks.1.get(start.block)) else {
            return Ok(false);
        };
        let is_same_elsewhere = self.block_count() == other.block_count()
            && self
                .changed_blocks(other)
                .is_none_or(|(old, new)| old == here && new == here);
        let (old_range, new_range) = (
            start.offset..end.offset,
            start.offset..start.offset + text.len(),
        );
        let before = old.text.get(..old_range.start).unwrap_or_default();
        let after = old.text.get(old_range.end..).unwrap_or_default();
        let is_start_same = old_range.is_empty()
            || new_range.is_empty()
            || look_at(old, start.offset) == look_at(new, start.offset);
        Ok(is_same_elsewhere
            && old.kind == new.kind
            && old
                .containers
                .iter()
                .map(|container| &container.kind)
                .eq(new.containers.iter().map(|container| &container.kind))
            && self.shared_containers(start.block) == other.shared_containers(start.block)
            && new.text == [before, text, after].concat()
            && is_start_same
            && looks_outside(old, &old_range).eq(looks_outside(new, &new_range)))
    }

    /// The same for a later view, and what changed in between, if anything did.
    pub fn after(&self, view: View) -> (Self, Option<(Option<TextChange>, BlockChange)>) {
        let mut next = Self {
            view,
            starts: Vec::new(),
            length: 0,
        };
        let Some((old, new)) = self.changed_blocks(&next) else {
            next.starts.clone_from(&self.starts);
            next.length = self.length;
            return (next, None);
        };
        next.place_blocks(self, &old, &new);

        let (old_text, new_text) = (self.blocks_text(old.clone()), next.blocks_text(new.clone()));
        let (above, below) = common_ends(&old_text, &new_text);
        let part = |text: &str| {
            let end = text.len().saturating_sub(below);
            text.get(above..end).unwrap_or_default().to_string()
        };
        let (gone, added) = (part(&old_text), part(&new_text));
        let start = self.start(old.start) + units(old_text.get(..above).unwrap_or_default());
        let text = (old_text != new_text).then(|| TextChange {
            range: TextRange {
                location: start.into(),
                length: units(&gone).into(),
            },
            text: added,
        });
        let blocks = BlockChange {
            first: old.start.into(),
            removed: old.len().into(),
            start: next.start(new.start).into(),
            blocks: next.styled(new),
        };
        (next, Some((text, blocks)))
    }

    /// Fills in where the blocks start, from what's known about the ones that are the same.
    fn place_blocks(&mut self, before: &Self, old: &Range<usize>, new: &Range<usize>) {
        let above = before.starts.get(..old.start).unwrap_or_default();
        self.starts = Vec::with_capacity(self.block_count());
        self.starts.extend_from_slice(above);
        let mut next = before.start(old.start);
        for block in self.view.blocks().range(new.clone()).into_iter().flatten() {
            self.starts.push(next);
            next += units(&block.text) + BLOCK_BREAK.len_utf16();
        }
        let old_next = before.start(old.end);
        let below = before.starts.get(old.end..).unwrap_or_default();
        let moved = below.iter().map(|start| start - old_next + next);
        self.starts.extend(moved);
        self.length = before.length + next - old_next;
    }

    /// The blocks from the first to the last that differ, here and in another view. If only one of
    /// them has blocks there and there's nothing below, both start one block further up, because
    /// the break between blocks goes or comes with them.
    fn changed_blocks(&self, other: &Self) -> Option<(Range<usize>, Range<usize>)> {
        let (old, new) = (self.block_count(), other.block_count());
        let is_same = |old: usize, new: usize| {
            let blocks = (self.view.blocks().get(old), other.view.blocks().get(new));
            matches!(blocks, (Some(old), Some(new)) if looks_same(old, new))
                && self.shared_containers(old) == other.shared_containers(new)
        };
        let shorter = old.min(new);
        let mut above = (0..shorter)
            .take_while(|index| is_same(*index, *index))
            .count();
        if above == old && above == new {
            return None;
        }
        let below = (1..=shorter - above)
            .take_while(|count| is_same(old - count, new - count))
            .count();
        if below == 0 && above == shorter {
            above = above.saturating_sub(1);
        }
        Some((above..old - below, above..new - below))
    }

    /// How many of a block's containers the block above is in too.
    fn shared_containers(&self, index: usize) -> usize {
        let block = self.view.blocks().get(index);
        let Some(block) = block.filter(|block| !block.containers.is_empty()) else {
            return 0;
        };
        let above = index.checked_sub(1);
        let above = above.and_then(|above| self.view.blocks().get(above));
        above.map_or(0, |above| {
            let pairs = above.containers.iter().zip(&block.containers);
            pairs.take_while(|(above, here)| above == here).count()
        })
    }

    fn block_count(&self) -> usize {
        self.view.blocks().len()
    }

    /// Where a block starts, or where one after the last would.
    fn start(&self, index: usize) -> usize {
        let after = self.length + BLOCK_BREAK.len_utf16();
        self.starts.get(index).copied().unwrap_or(after)
    }

    /// An offset inside a character gives its start.
    fn position(&self, offset: usize) -> Result<ScreenPosition, DraftError> {
        if offset > self.length {
            return Err(DraftError::NoSuchPosition);
        }
        let after = self.starts.partition_point(|start| *start <= offset);
        let block = after.saturating_sub(1);
        let text = self.view.blocks().get(block).map(|block| &block.text);
        let text = text.ok_or(DraftError::NoSuchPosition)?;
        Ok(ScreenPosition {
            block,
            offset: bytes_before(text, offset - self.start(block)),
        })
    }

    /// The text of some blocks, with the break after the last of them if there are more.
    fn blocks_text(&self, blocks: Range<usize>) -> String {
        let mut text = String::new();
        let range = self.view.blocks().range(blocks.clone());
        for (block, index) in range.into_iter().flatten().zip(blocks) {
            text.extend(crossing(&block.text).map(|(character, _)| character));
            if index + 1 < self.block_count() {
                text.push(BLOCK_BREAK);
            }
        }
        text
    }

    fn styled(&self, blocks: Range<usize>) -> Vec<StyledBlock> {
        let range = self.view.blocks().range(blocks.clone());
        let range = range.into_iter().flatten().zip(blocks);
        let styled = range.map(|(block, index)| {
            let shared = self.shared_containers(index);
            let containers = block.containers.iter().enumerate();
            let containers = containers.map(|(depth, container)| Container {
                kind: (&container.kind).into(),
                continues: depth < shared,
            });
            let mut start = 0;
            let runs = block.runs.iter().filter_map(|run| {
                let length = run_units(block, run);
                let location = start;
                start += length;
                (length > 0).then(|| StyledRun {
                    range: TextRange {
                        location: location.into(),
                        length: length.into(),
                    },
                    kind: (&run.kind).into(),
                    formats: run.formats.into(),
                    link: link_of(block, run).map(Into::into),
                })
            });
            let runs = runs.collect();
            StyledBlock {
                length: start.into(),
                kind: (&block.kind).into(),
                containers: containers.collect(),
                runs,
            }
        });
        styled.collect()
    }
}

fn link_of<'a>(block: &'a ViewBlock, run: &pliny_doc::Run) -> Option<&'a pliny_doc::Link> {
    block.links.get(run.link?)
}

fn look_at(block: &ViewBlock, offset: usize) -> Option<Look<'_>> {
    let run = block.runs.iter().find(|run| offset < run.screen.end)?;
    Some(look_of(block, run))
}

fn look_of<'a>(block: &'a ViewBlock, run: &'a pliny_doc::Run) -> Look<'a> {
    Look {
        kind: &run.kind,
        formats: run.formats,
        link: link_of(block, run),
    }
}

/// How each character looks that isn't in a range of the block's text.
fn looks_outside<'a>(block: &'a ViewBlock, range: &Range<usize>) -> impl Iterator<Item = Look<'a>> {
    block.runs.iter().flat_map(move |run| {
        let text = block.text.get(run.screen.clone()).unwrap_or_default();
        let places = text
            .char_indices()
            .map(|(index, _)| run.screen.start + index);
        let places = places.filter(|place| !range.contains(place));
        places.map(|_| look_of(block, run))
    })
}

/// Whether two blocks have the same text and style, wherever they are.
fn looks_same(one: &ViewBlock, other: &ViewBlock) -> bool {
    let is_same_container =
        |(one, other): (&pliny_doc::Container, &pliny_doc::Container)| one.kind == other.kind;
    let is_same_run = |(one, other): (&pliny_doc::Run, &pliny_doc::Run)| {
        one.screen == other.screen
            && one.kind == other.kind
            && one.formats == other.formats
            && one.link == other.link
    };
    std::ptr::eq(one, other)
        || one.kind == other.kind
            && one.text == other.text
            && one.links == other.links
            && one.containers.len() == other.containers.len()
            && one
                .containers
                .iter()
                .zip(&other.containers)
                .all(is_same_container)
            && one.runs.len() == other.runs.len()
            && one.runs.iter().zip(&other.runs).all(is_same_run)
}

fn is_literal(block: &ViewBlock) -> bool {
    use pliny_doc::BlockKind;
    matches!(
        block.kind,
        BlockKind::Code { .. } | BlockKind::Properties | BlockKind::Source
    )
}

/// The characters that a block's text crosses to Swift as, each with its length in the block in
/// bytes. All that `NSString` would start a paragraph at is a line break here.
fn crossing(text: &str) -> impl Iterator<Item = (char, usize)> {
    let mut characters = text.chars().peekable();
    iter::from_fn(move || {
        Some(match characters.next()? {
            '\r' if characters.next_if_eq(&'\n').is_some() => (LINE_BREAK, "\r\n".len()),
            character @ ('\r' | '\n' | '\u{2029}') => (LINE_BREAK, character.len_utf8()),
            character => (character, character.len_utf8()),
        })
    })
}

fn units(text: &str) -> usize {
    crossing(text)
        .map(|(character, _)| character.len_utf16())
        .sum()
}

/// In hidden mode, code can have a run that ends in a carriage return right before one for a line
/// break, which is a line feed. That's one line break to [`crossing`], and the first run has it.
fn run_units(block: &ViewBlock, run: &pliny_doc::Run) -> usize {
    let (above, rest) = block
        .text
        .split_at_checked(run.screen.start)
        .unwrap_or_default();
    let text = rest.get(..run.screen.len()).unwrap_or_default();
    let is_cut = above.ends_with('\r') && text.starts_with('\n');
    units(text) - usize::from(is_cut)
}

fn units_before(text: &str, bytes: usize) -> usize {
    units(text.get(..bytes).unwrap_or(text))
}

fn bytes_before(text: &str, units: usize) -> usize {
    let mut left = units;
    let fits = |(character, _): &(char, usize)| match left.checked_sub(character.len_utf16()) {
        Some(rest) => {
            left = rest;
            true
        }
        None => false,
    };
    crossing(text)
        .take_while(fits)
        .map(|(_, bytes)| bytes)
        .sum()
}

/// How many bytes two texts have in common at their start, and at their end after that. Neither
/// cuts a character.
pub(crate) fn common_ends(one: &str, other: &str) -> (usize, usize) {
    fn common(pairs: impl Iterator<Item = (char, char)>) -> usize {
        let same = pairs.take_while(|(one, other)| one == other);
        same.map(|(character, _)| character.len_utf8()).sum()
    }
    let above = common(one.chars().zip(other.chars()));
    let one = one.get(above..).unwrap_or_default();
    let other = other.get(above..).unwrap_or_default();
    (above, common(one.chars().rev().zip(other.chars().rev())))
}
