use std::ops::Range;

use pliny_doc::{BlockKind, Container, ContainerKind};

use crate::screen::{Letter, LetterKind, Miss, Screen, holds_formatting, miss};

/// One line on screen in hidden mode, and what the block it's in is.
#[derive(Clone, Debug)]
pub struct Line {
    pub letters: Vec<Letter>,
    /// The line break before it.
    line_break: Option<Letter>,
    pub kind: BlockKind,
    /// Two lines are in the same container only if the source is the same too.
    containers: Vec<Container>,
    /// The source of its block.
    pub block: Range<usize>,
    /// Whether it's in the same block as the line above.
    continues: bool,
}

impl Line {
    fn is_blank(&self) -> bool {
        self.kind == BlockKind::Blank
    }

    fn has_text(&self) -> bool {
        has_text(&self.letters)
    }

    /// Whether the symbols of a list item or footnote are on it.
    fn has_marker(&self) -> bool {
        !self.continues
            && self.containers.iter().any(|container| {
                starts_with_marker(&container.kind) && self.block.start <= container.source.start
            })
    }

    fn has_only_symbols(&self) -> bool {
        let is_text = matches!(self.kind, BlockKind::Paragraph) || self.continues;
        is_text && self.can_join() && !self.has_text() && !self.has_marker()
    }

    pub fn can_join(&self) -> bool {
        holds_formatting(&self.kind) && !self.is_cell()
    }

    fn is_cell(&self) -> bool {
        matches!(self.kind, BlockKind::TableCell { .. })
    }

    fn table(&self) -> Option<&Container> {
        let mut containers = self.containers.iter();
        containers.find(|container| container.kind == ContainerKind::Table)
    }

    fn describe(&self, is_joined: Option<bool>) -> String {
        let containers = self.containers.iter();
        let containers: String = containers
            .map(|container| match &container.kind {
                ContainerKind::Quote => ">".into(),
                ContainerKind::Item { number: None, .. } => "-".into(),
                ContainerKind::Item {
                    number: Some(number),
                    ..
                } => format!("{number}."),
                ContainerKind::Footnote { .. } => "^".into(),
                ContainerKind::Table => "|".into(),
            })
            .collect();
        let joined = match is_joined {
            Some(true) => "+",
            Some(false) => "",
            None => "?",
        };
        format!("{joined}{containers}{:?}", self.kind)
    }

    fn is_in_block_of(&self, other: &Self) -> bool {
        self.block == other.block || self.table().is_some() && self.table() == other.table()
    }
}

/// Markdown counts only these spaces as nothing.
fn has_text(letters: &[Letter]) -> bool {
    let is_space = |letter: &Letter| matches!(letter.shown.as_str(), " " | "\t");
    !letters.iter().all(is_space)
}

/// The lines on screen, in order.
fn split_lines(screen: &Screen, letters: &[Letter]) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    let mut letters = letters.iter().peekable();
    for (index, block) in screen.view.blocks().iter().enumerate() {
        let line_break = letters.next_if(|letter| letter.kind == LetterKind::BlockBreak);
        let new = |line_break: Option<&Letter>, continues| Line {
            letters: Vec::new(),
            line_break: line_break.cloned(),
            kind: block.kind.clone(),
            containers: block.containers.clone(),
            block: block.source.clone(),
            continues,
        };
        let mut line = new(line_break, false);
        while let Some(letter) =
            letters.next_if(|letter| letter.block == index && letter.kind != LetterKind::BlockBreak)
        {
            if letter.shown == "\n" {
                lines.push(std::mem::replace(&mut line, new(Some(letter), true)));
            } else {
                line.letters.push(letter.clone());
            }
        }
        lines.push(line);
    }
    lines
}

/// How many lines have nothing but the symbols of some formatting on them.
pub fn count_symbol_lines(screen: &Screen) -> usize {
    let lines = split_lines(screen, &screen.letters).into_iter();
    lines.filter(Line::has_only_symbols).count()
}

/// The same, but a line of some text can have only symbols on it, and counts as blank.
fn lines_of(screen: &Screen, letters: &[Letter]) -> Vec<Line> {
    let mut lines = split_lines(screen, letters);
    let mut is_after_empty = false;
    for line in &mut lines {
        let is_empty = line.has_only_symbols();
        line.continues = line.continues && !is_after_empty && !is_empty;
        if is_empty {
            line.kind = BlockKind::Blank;
        }
        is_after_empty = is_empty;
    }
    lines
}

/// What each line on screen is, with `+` for one in the same block as the line above.
pub fn describe(screen: &Screen) -> String {
    let lines = lines_of(screen, &screen.letters).into_iter();
    let lines = lines.map(|line| line.describe(Some(line.continues)));
    lines.collect::<Vec<_>>().join(", ")
}

/// What an edit does to the lines on screen.
#[derive(Clone)]
pub struct Change<'a> {
    pub before: &'a Screen,
    /// The letters on screen, with the ones that the edit turns into something else marked.
    pub letters: &'a [Letter],
    /// The indexes of the ones that go.
    pub removed: Range<usize>,
    pub typed: &'a [Letter],
    /// The line break, if that's what was typed.
    pub line_break: Option<&'a Letter>,
    /// Where the selection starts in the source, if the symbols after it go too. They don't show,
    /// so only a selection of everything is sure to have them.
    pub symbols_from: Option<usize>,
}

/// The lines that an edit should leave on screen.
pub struct Plan {
    lines: Vec<Planned>,
    /// The line that the cursor is on, and how many of its letters are before it.
    cursor: (usize, usize),
    typed: usize,
    /// Which of the lines are different from the ones before the edit.
    changed: Range<usize>,
    /// How much of the source above and below the edit has to stay the same.
    kept: (usize, usize),
}

#[derive(Clone)]
struct Planned {
    line: Line,
    /// Whether it's in the same block as the line above. Not set if both are right.
    is_joined: Option<bool>,
    /// Whether it's text on a line that was blank, which can become part of what's beside it.
    is_new: bool,
    /// Whether it can end up outside the list items and quotes it's in, as when Enter is pressed
    /// twice in one.
    can_leave: bool,
    /// Whether it's a blank line that doesn't have to be there.
    can_go: bool,
}

/// How a screen matches a plan.
pub struct Fit {
    pub letters: Vec<Letter>,
    /// The letters that are new. The cursor belongs after them.
    pub near: Range<usize>,
    pub miss: Miss,
    /// How many blank lines the screen has that aren't in the plan, and the other way around.
    pub added: usize,
    pub missing: usize,
    /// Whether each line with something on it is in the same block as the line above.
    pub joined: Vec<bool>,
}

impl Fit {
    pub fn is_different(&self) -> bool {
        self.added > 0 || self.missing > 0
    }
}

fn starts_with_marker(kind: &ContainerKind) -> bool {
    matches!(
        kind,
        ContainerKind::Item { .. } | ContainerKind::Footnote { .. }
    )
}

/// Whether two kinds of block are the same. The number of a table's row depends on the rows above it.
fn is_same_kind(first: &BlockKind, second: &BlockKind) -> bool {
    match (first, second) {
        (BlockKind::TableCell { column, .. }, BlockKind::TableCell { column: other, .. }) => {
            column == other
        }
        _ => first == second,
    }
}

/// Whether two containers look the same. The number of a list item depends on the items above it.
fn is_alike(first: &ContainerKind, second: &ContainerKind) -> bool {
    match (first, second) {
        (
            ContainerKind::Item { number, done },
            ContainerKind::Item {
                number: other,
                done: other_done,
            },
        ) => number.is_some() == other.is_some() && done == other_done,
        _ => first == second,
    }
}

impl Plan {
    /// `is_whole` says whether all of a block is selected.
    pub fn new(change: &Change<'_>, is_whole: impl Fn(&Range<usize>) -> bool) -> Option<Self> {
        let old = lines_of(change.before, change.letters);
        let mut start = 0_usize;
        let starts: Vec<usize> = old
            .iter()
            .map(|line| {
                let this = start;
                start = start.saturating_add(line.letters.len()).saturating_add(1);
                this
            })
            .collect();
        let line_at = |index: usize| {
            let count = starts.iter().take_while(|start| **start <= index).count();
            let line = count.saturating_sub(1);
            let column = index.saturating_sub(starts.get(line).copied().unwrap_or(0));
            (line, column)
        };
        let (first, start) = line_at(change.removed.start);
        let (last, end) = line_at(change.removed.end);
        let (above, below) = (old.get(first)?, old.get(last)?);
        let without_symbols = change.symbols_from.map(|start| {
            let is_outside = |container: &&Container| container.source.start < start;
            let containers = above.containers.iter().filter(is_outside);
            Line {
                kind: BlockKind::Paragraph,
                containers: containers.cloned().collect(),
                ..above.clone()
            }
        });
        let above = without_symbols.as_ref().unwrap_or(above);
        let mut lines: Vec<Planned> = old
            .iter()
            .take(first)
            .map(|line| Planned {
                line: line.clone(),
                is_joined: Some(line.continues),
                is_new: false,
                can_leave: false,
                can_go: false,
            })
            .collect();

        let with = |line: &Line, letters: Vec<Letter>| Line {
            letters,
            ..line.clone()
        };
        let part = |line: &Line, range: Range<usize>| -> Vec<Letter> {
            line.letters.get(range).unwrap_or(&[]).to_vec()
        };
        let planned = |line: Line, is_joined| Planned {
            line,
            is_joined,
            is_new: false,
            can_leave: false,
            can_go: false,
        };
        let is_selection = first != last;
        let above_goes = !above.can_join() && is_whole(&above.block);
        let below_goes = !below.can_join() && is_whole(&below.block);
        let head = part(above, 0..start);
        let tail = part(below, end..below.letters.len());
        let typed = change.typed.to_vec();
        let paragraph = Line {
            letters: Vec::new(),
            kind: BlockKind::Paragraph,
            continues: false,
            // A block that text can't join has no place inside its own symbols for a new line.
            containers: above
                .containers
                .iter()
                .filter(|container| container.kind != ContainerKind::Table)
                .cloned()
                .collect(),
            ..above.clone()
        };
        let cursor;
        // Set if the text on both sides becomes one line.
        let mut joined: Option<Line> = None;
        let mut takes_place_of_last = false;
        if above.can_join() || above_goes {
            let has_tail = has_text(&tail);
            let has_head = has_text(&head);
            let joins = below.can_join() || below_goes;
            let hidden = below.letters.iter().take_while(|letter| letter.is_hidden);
            let is_whole_line =
                is_selection && end <= hidden.count() && has_tail && below.can_join();
            takes_place_of_last =
                is_whole_line && !has_head && (typed.is_empty() || change.line_break.is_some());
            let mut line = if takes_place_of_last {
                Line {
                    line_break: above.line_break.clone(),
                    ..below.clone()
                }
            } else if above_goes {
                paragraph.clone()
            } else {
                above.clone()
            };
            if takes_place_of_last {
                let before = first.checked_sub(1).and_then(|before| old.get(before));
                let is_inside = before.is_some_and(|line| line.block == above.block);
                let gone = first.saturating_add(usize::from(is_inside));
                renumber(&mut line, old.get(gone..last).unwrap_or(&[]));
            }
            let column = if above_goes { 0 } else { head.len() };
            let mut letters = if above_goes { Vec::new() } else { head };
            if change.line_break.is_none() {
                letters.extend(typed.iter().cloned());
            }
            let index = lines.len();
            let place = letters.len();
            if takes_place_of_last {
                letters.extend(below.letters.iter().cloned());
            } else if joins && below.can_join() {
                letters.extend(tail.iter().cloned());
            }
            line.letters = letters;
            let is_joined = if above.is_blank() {
                None
            } else if takes_place_of_last {
                (!above.continues).then_some(false)
            } else {
                Some(above.continues && !above_goes)
            };
            let is_new = !takes_place_of_last && (above.is_blank() || above_goes);
            joined = Some(line.clone());
            match change.line_break {
                Some(line_break) => {
                    let is_one_block = takes_place_of_last || above.block == below.block;
                    // Spaces that don't show stay with the text after them.
                    let hidden = line.letters.iter().take(column).rev();
                    let hidden = hidden.take_while(|letter| letter.is_hidden).count();
                    let column = if change.removed.is_empty() {
                        column.saturating_sub(hidden)
                    } else {
                        column
                    };
                    let (upper, mut lower) = split(&line, column, line_break, change.before);
                    // The text is still in the block that it was in.
                    let line_above = first.checked_sub(1).and_then(|before| old.get(before));
                    let continues = line_above.is_some_and(|line| line.block == above.block);
                    let can_leave = !upper.is_blank() || continues;
                    if !is_one_block && can_leave {
                        lower.kind = BlockKind::Paragraph;
                    }
                    lines.push(Planned {
                        line: upper,
                        is_joined,
                        is_new,
                        can_leave: false,
                        can_go: false,
                    });
                    lines.push(Planned {
                        can_leave,
                        ..planned(lower, None)
                    });
                    cursor = (index.saturating_add(1), 0);
                }
                None => {
                    lines.push(Planned {
                        line,
                        is_joined,
                        is_new,
                        can_leave: false,
                        can_go: false,
                    });
                    cursor = (index, place);
                }
            }
            if !joins {
                if let Some(line) = lines.last_mut() {
                    line.can_go = true;
                }
                push_cells(&mut lines, &old, first..last, &is_whole, change);
                lines.push(planned(with(below, tail), Some(false)));
            }
        } else {
            let index = lines.len();
            let has_own_text = !matches!(above.kind, BlockKind::SceneBreak | BlockKind::TableRule);
            let mut letters = head;
            let mut takes_tail = first == last;
            if has_own_text {
                let place = letters.len();
                if change.line_break.is_none() {
                    letters.extend(typed.iter().cloned());
                }
                let column = letters.len();
                if takes_tail {
                    letters.extend(tail.iter().cloned());
                }
                let line = with(above, letters);
                if let Some(line_break) = change.line_break {
                    let mut upper = line.clone();
                    let mut lower = Line {
                        letters: upper.letters.split_off(place),
                        line_break: Some(line_break.clone()),
                        ..line
                    };
                    if above.is_cell() {
                        // Enter in a table only adds a line above or below it.
                        let is_first = matches!(
                            above.kind,
                            BlockKind::TableCell {
                                row: 0,
                                column: 0,
                                ..
                            }
                        );
                        let is_above = place == 0 && (is_first || lower.has_text());
                        let blank = if is_above { &mut upper } else { &mut lower };
                        blank.kind = BlockKind::Blank;
                        blank.containers.clear();
                    }
                    let is_joined = Some(lower.can_join() == above.can_join() && !above.is_cell());
                    lines.push(planned(upper, Some(above.continues)));
                    lines.push(planned(lower, is_joined));
                    cursor = (index.saturating_add(1), 0);
                } else {
                    lines.push(planned(line, Some(above.continues)));
                    cursor = (index, column);
                }
            } else {
                lines.push(planned(above.clone(), Some(false)));
                if typed.is_empty() && change.line_break.is_none() {
                    cursor = (index, 0);
                } else {
                    let place = if change.line_break.is_some() {
                        0
                    } else {
                        typed.len()
                    };
                    let mut letters = typed.clone();
                    if change.line_break.is_some() {
                        letters.clear();
                    }
                    if is_selection && below.can_join() {
                        letters.extend(tail.iter().cloned());
                        takes_tail = true;
                    }
                    let line_break = change.line_break.or(typed.first()).map(|letter| Letter {
                        shown: "\n".into(),
                        kind: LetterKind::BlockBreak,
                        ..letter.clone()
                    });
                    let line = Line {
                        letters,
                        line_break,
                        ..paragraph
                    };
                    lines.push(Planned {
                        line,
                        is_joined: Some(false),
                        is_new: true,
                        can_leave: false,
                        can_go: false,
                    });
                    cursor = (index.saturating_add(1), place);
                }
            }
            if !takes_tail && !below_goes {
                push_cells(&mut lines, &old, first..last, &is_whole, change);
                lines.push(Planned {
                    can_go: true,
                    ..planned(with(below, tail), Some(false))
                });
            }
        }

        for planned in lines.iter_mut().skip(first) {
            let line = &mut planned.line;
            if is_row_of_text(line, change.before) && !line.has_text() {
                line.kind = BlockKind::Blank;
                line.containers.clear();
                planned.can_go = is_selection;
            }
        }
        let changed = first..lines.len();
        let is_filled = first == last && above.is_blank();
        let joined = joined.filter(|_| !takes_place_of_last && first != last && below.can_join());
        let (source, kind) = joined.map(|line| (line.containers, line.kind)).unzip();
        let mut is_under = true;
        let mut rest = old.iter().skip(last.saturating_add(1)).peekable();
        let is_next_joined = match rest.peek() {
            _ if below.is_blank() || is_filled => None,
            Some(next) => Some(next.continues && !below_goes),
            None => Some(false),
        };
        let mut is_joined = Some(is_next_joined);
        let mut kept_from = change.before.text.len();
        let mut is_kept = false;
        for next in rest {
            let mut line = next.clone();
            let is_moved = source
                .as_ref()
                .is_some_and(|source| move_containers(&mut line, below, source));
            if !is_kept
                && !is_moved
                && !next.is_blank()
                && !next.is_in_block_of(below)
                && !next.is_in_block_of(above)
            {
                is_kept = true;
                let text = change.before.text.get(..next.block.start).unwrap_or("");
                kept_from = text
                    .rfind(['\n', '\r'])
                    .map_or(0, |end| end.saturating_add(1));
            }
            let is_same_block = next.block == below.block && !next.is_blank();
            let mut is_joined = is_joined.take().unwrap_or(Some(next.continues));
            let is_below_other = is_same_block && above.block != below.block;
            if let Some(kind) = kind.as_ref().filter(|_| is_below_other) {
                let is_heading = matches!(kind, BlockKind::Heading(_));
                if is_heading && is_under {
                    is_joined = change.line_break.is_none().then_some(false);
                }
                line.kind = if is_heading || *kind == BlockKind::Blank {
                    BlockKind::Paragraph
                } else {
                    kind.clone()
                };
            }
            is_under = false;
            lines.push(Planned {
                can_leave: change.line_break.is_some() && next.block == above.block,
                ..planned(line, is_joined)
            });
        }
        let kept_to = old
            .iter()
            .take(first)
            .rfind(|line| !line.is_blank() && !line.is_in_block_of(above));
        let kept_to = kept_to.map_or(0, |line| line.block.end);
        let mut plan = Self {
            lines,
            cursor,
            typed: if change.line_break.is_some() {
                1
            } else {
                change.typed.len()
            },
            changed,
            kept: (kept_to, kept_from),
        };
        plan.settle();
        Some(plan)
    }

    /// Works out which lines are blank now, and which of the ones below them can't be joined to
    /// anything.
    fn settle(&mut self) {
        let mut seen: Vec<Container> = Vec::new();
        let mut above: Option<Line> = None;
        let below = self.lines.iter().skip(1).map(Some).chain([None]);
        let has_more: Vec<bool> = self
            .lines
            .iter()
            .zip(below)
            .map(|(planned, below)| {
                below.is_some_and(|below| {
                    below.line.continues && below.line.block == planned.line.block
                })
            })
            .collect();
        for ((index, planned), has_more) in self.lines.iter_mut().enumerate().zip(has_more) {
            let line = &mut planned.line;
            if self.changed.contains(&index) && line.can_join() {
                let starts = |container: &&Container| {
                    starts_with_marker(&container.kind) && !seen.contains(container)
                };
                let is_first = line.containers.iter().any(|container| starts(&container));
                let is_text = matches!(line.kind, BlockKind::Paragraph | BlockKind::Blank);
                let is_blank = (is_text || planned.is_joined == Some(true) || has_more)
                    && !line.has_text()
                    && !is_first;
                if is_blank {
                    line.kind = BlockKind::Blank;
                } else if line.is_blank() {
                    line.kind = BlockKind::Paragraph;
                }
            }
            if above.as_ref().is_some_and(Line::is_blank) {
                planned.is_joined = Some(false);
            } else if above.as_ref().is_some_and(|above| !above.has_text())
                && planned.is_joined == Some(true)
                && line.can_join()
            {
                planned.is_joined = None;
            }
            if !line.is_blank() {
                seen.extend(line.containers.iter().cloned());
            }
            above = Some(line.clone());
        }
    }

    /// Every way to match the lines on screen with the planned ones. There can be one blank line
    /// more in each place beside the edit, and one less after a list item without text.
    pub fn fits(&self, before: &Screen, after: &Screen, can_become_literal: bool) -> Vec<Fit> {
        self.try_fits(before, after, can_become_literal)
            .unwrap_or_default()
    }

    fn try_fits(
        &self,
        before: &Screen,
        after: &Screen,
        can_become_literal: bool,
    ) -> Option<Vec<Fit>> {
        let (kept_to, kept_from) = self.kept;
        let rest = after.text.strip_prefix(before.text.get(..kept_to)?)?;
        rest.strip_suffix(before.text.get(kept_from..)?)?;
        let actual = lines_of(after, &after.letters);
        let actual = groups(&actual, |line| line.is_blank());
        let planned = groups(&self.lines, |planned| planned.line.is_blank());
        if actual.len() != planned.len() {
            return None;
        }
        let joined = self.match_lines(&planned, &actual)?;

        let place_of = |index: usize| {
            let lines = self.lines.iter().take(index);
            lines.filter(|planned| !planned.line.is_blank()).count()
        };
        let below = self.lines.iter().skip(self.changed.end);
        let below = below.take_while(|planned| planned.is_joined == Some(true));
        let end = self.changed.end.saturating_add(below.count());
        let near = place_of(self.changed.start)..=place_of(end);
        let (mut added, mut missing) = (0_usize, 0_usize);
        // Each way to add or leave out blank lines: the places of the added ones, and the lines
        // left out.
        let mut ways: Vec<(Vec<usize>, Vec<usize>)> = vec![(Vec::new(), Vec::new())];
        let mut start = 0_usize;
        for (index, ((blanks, _), (others, _))) in planned.iter().zip(&actual).enumerate() {
            let places = start..=start.saturating_add(blanks.len());
            let length = blanks.len();
            let mut blanks = blanks.iter();
            let going = blanks.position(|blank| blank.can_go);
            start = start.saturating_add(length).saturating_add(1);
            if others.len() == length {
                continue;
            }
            if !near.contains(&index) {
                return None;
            }
            let combine = |ways: &[(Vec<usize>, Vec<usize>)], is_added: bool| {
                let mut combined = Vec::new();
                for (more, less) in ways {
                    for place in places
                        .clone()
                        .take(length.saturating_add(usize::from(is_added)))
                    {
                        let (mut more, mut less) = (more.clone(), less.clone());
                        if is_added {
                            more.push(place);
                        } else {
                            less.push(place);
                        }
                        combined.push((more, less));
                    }
                }
                combined
            };
            let is_shorter = others.len().saturating_add(1) == length;
            if let Some(going) = going.filter(|_| is_shorter) {
                let going = places.start().saturating_add(going);
                ways.iter_mut().for_each(|(_, less)| less.push(going));
            } else if others.len() == length.saturating_add(1) {
                added = added.saturating_add(1);
                ways = combine(&ways, true);
            } else if is_shorter {
                let above = index.checked_sub(1).and_then(|above| planned.get(above));
                let is_empty = above
                    .and_then(|(_, line)| *line)
                    .is_some_and(|above| !above.line.has_text());
                if !is_empty {
                    return None;
                }
                missing = missing.saturating_add(1);
                ways = combine(&ways, false);
            } else {
                return None;
            }
        }
        let fits = ways.iter().filter_map(|(more, less)| {
            let (letters, near) = self.letters(more, less)?;
            Some(Fit {
                miss: miss(&letters, &near, &after.letters, can_become_literal)?,
                letters,
                near,
                added,
                missing,
                joined: joined.clone(),
            })
        });
        Some(fits.collect())
    }

    /// Compares the lines that have something on them, and returns which of them are joined.
    fn match_lines(
        &self,
        planned: &[(Vec<&Planned>, Option<&Planned>)],
        actual: &[(Vec<&Line>, Option<&Line>)],
    ) -> Option<Vec<bool>> {
        let mut seen: Vec<&Container> = Vec::new();
        let mut seen_actual: Vec<&Container> = Vec::new();
        let mut above: Option<(&Planned, &Line)> = None;
        let mut joined = Vec::new();
        for (index, ((_, new), (blanks, line))) in planned.iter().zip(actual).enumerate() {
            let (Some(new), Some(line)) = (new, line) else {
                return (new.is_none() && line.is_none()).then_some(joined);
            };
            let next = planned
                .get(index.saturating_add(1))
                .and_then(|(_, next)| *next);
            let is_joined = line.continues && blanks.is_empty();
            if new.is_joined.is_some_and(|expected| expected != is_joined) {
                return None;
            }
            let is_part_of_above = new.is_new
                && is_joined
                && above.is_some_and(|(_, above)| is_same_kind(&line.kind, &above.kind));
            if !is_same_kind(&line.kind, &new.line.kind) && !is_part_of_above {
                return None;
            }
            // An item that takes the place of another has a different number.
            let is_in = |seen: &[&Container], container: &Container| {
                let mut seen = seen.iter();
                seen.any(|seen| {
                    seen.source == container.source && is_same_variant(&seen.kind, &container.kind)
                })
            };
            let planned_starts = |container: &Container| !is_in(&seen, container);
            let starts = |container: &Container| !is_in(&seen_actual, container);
            let looks = |containers: &[Container], others: &[Container]| {
                containers.len() == others.len()
                    && containers
                        .iter()
                        .zip(others)
                        .all(|(container, other)| is_alike(&container.kind, &other.kind))
            };
            let containers = &new.line.containers;
            if new.is_new {
                let is_part = |containers: &[Container]| {
                    containers
                        .get(..line.containers.len())
                        .is_some_and(|part| looks(part, &line.containers))
                };
                let beside = [above.map(|(_, line)| line), next.map(|next| &next.line)];
                let mut beside = beside.into_iter().flatten();
                let is_right = is_part(containers) || beside.any(|line| is_part(&line.containers));
                let has_marker = line
                    .containers
                    .iter()
                    .any(|container| starts_with_marker(&container.kind) && starts(container));
                if !is_right || has_marker {
                    return None;
                }
            } else if is_joined && !new.is_joined.unwrap_or(false) {
                let mut markers = containers.iter();
                if markers.any(|container| {
                    starts_with_marker(&container.kind) && planned_starts(container)
                }) {
                    return None;
                }
                if !looks(containers, &line.containers) {
                    return None;
                }
            } else if !is_joined {
                let containers = match containers.get(..line.containers.len()) {
                    Some(part) if new.can_leave => part,
                    _ => containers,
                };
                let is_same = looks(containers, &line.containers)
                    && containers
                        .iter()
                        .zip(&line.containers)
                        .all(|(container, other)| {
                            planned_starts(container) == starts(other)
                                || new.is_joined.is_none() && container.kind == ContainerKind::Quote
                        });
                let is_changed = self
                    .changed_lines()
                    .any(|changed| std::ptr::eq(changed, *new));
                if !is_same || is_changed && !has_same_numbers(containers, &line.containers) {
                    return None;
                }
            }
            // A joined line can be in what the line above is in instead.
            if !is_joined || looks(containers, &line.containers) {
                seen.extend(containers);
                seen_actual.extend(&line.containers);
            }
            joined.push(is_joined);
            above = Some((new, line));
        }
        Some(joined)
    }

    /// The same as [`describe`], with `?` for a line that can be in the same block as the one above.
    pub fn describe(&self) -> String {
        let lines = self.lines.iter();
        let lines = lines.map(|planned| planned.line.describe(planned.is_joined));
        lines.collect::<Vec<_>>().join(", ")
    }

    fn changed_lines(&self) -> impl Iterator<Item = &Planned> {
        let changed = &self.changed;
        self.lines.iter().skip(changed.start).take(changed.len())
    }

    /// The letters with some blank lines added and some left out, and which of them are new.
    fn letters(&self, added: &[usize], missing: &[usize]) -> Option<(Vec<Letter>, Range<usize>)> {
        let mut letters: Vec<Letter> = Vec::new();
        let mut near = None;
        let mut is_cursor = false;
        let mut first_break = self
            .lines
            .iter()
            .find_map(|new| new.line.line_break.clone());
        let mut is_first = true;
        for (index, new) in self.lines.iter().enumerate() {
            let line_break = new.line.line_break.clone().or_else(|| first_break.clone());
            for _ in added.iter().filter(|place| **place == index) {
                if !std::mem::take(&mut is_first) {
                    letters.extend(line_break.clone());
                }
            }
            let (line, column) = self.cursor;
            is_cursor = is_cursor || index == line;
            if missing.contains(&index) {
                continue;
            }
            if !std::mem::take(&mut is_first) {
                letters.extend(line_break);
            }
            if std::mem::take(&mut is_cursor) {
                let end = letters.len();
                let end = if index == line {
                    end.saturating_add(column)
                } else {
                    end
                };
                near = Some(end.saturating_sub(self.typed)..end);
            }
            letters.extend(new.line.letters.iter().cloned());
        }
        for _ in added.iter().filter(|place| **place == self.lines.len()) {
            letters.extend(first_break.take());
        }
        Some((letters, near?))
    }

    /// The planned letters without any other blank lines, and which of them are new.
    pub fn exact(&self) -> Option<(Vec<Letter>, Range<usize>)> {
        self.letters(&[], &[])
    }
}

/// Splits lines into the blank ones and the one after them that isn't blank.
fn groups<T>(lines: &[T], is_blank: impl Fn(&T) -> bool) -> Vec<(Vec<&T>, Option<&T>)> {
    let mut groups = Vec::new();
    let mut blanks = Vec::new();
    for line in lines {
        if is_blank(line) {
            blanks.push(line);
        } else {
            groups.push((std::mem::take(&mut blanks), Some(line)));
        }
    }
    groups.push((blanks, None));
    groups
}

/// Splits a line in two, as Enter does. At the start of a block the symbols stay with the text, and
/// a blank line goes above it.
fn split(line: &Line, column: usize, line_break: &Letter, before: &Screen) -> (Line, Line) {
    let mut upper = line.clone();
    let rest = upper.letters.split_off(column.min(upper.letters.len()));
    let has_rest = has_text(&rest);
    if !upper.has_text() && has_rest {
        let lower = Line {
            letters: rest,
            line_break: Some(line_break.clone()),
            continues: false,
            ..line.clone()
        };
        upper.kind = BlockKind::Blank;
        upper.containers.clear();
        return (upper, lower);
    }
    let mut source = before
        .text
        .get(line.block.clone())
        .unwrap_or("")
        .trim_end()
        .lines();
    let underline = source.next().and(source.last()).unwrap_or("");
    let is_underlined =
        matches!(line.kind, BlockKind::Heading(_)) && underline.ends_with(['-', '=']);
    let lower = Line {
        letters: rest,
        line_break: Some(line_break.clone()),
        kind: if is_underlined && has_rest {
            line.kind.clone()
        } else {
            BlockKind::Paragraph
        },
        ..line.clone()
    };
    (upper, lower)
}

/// Adds what's left of the table cells between the two ends of a selection, which is their
/// symbols.
fn push_cells(
    lines: &mut Vec<Planned>,
    old: &[Line],
    selected: Range<usize>,
    is_whole: impl Fn(&Range<usize>) -> bool,
    change: &Change<'_>,
) {
    let between = old.get(selected.start.saturating_add(1)..selected.end);
    for line in between.unwrap_or(&[]) {
        if line.is_cell() && !is_whole(&line.block) && !is_row_of_text(line, change.before) {
            lines.push(Planned {
                line: Line {
                    letters: Vec::new(),
                    ..line.clone()
                },
                is_joined: Some(false),
                is_new: false,
                can_leave: false,
                can_go: false,
            });
        }
    }
}

/// Whether a line is a row of a table that has no pipes, and so goes away with its text.
fn is_row_of_text(line: &Line, before: &Screen) -> bool {
    let above = before.text.get(..line.block.start).unwrap_or("");
    let below = before.text.get(line.block.start..).unwrap_or("");
    let row = [
        above.rsplit(['\n', '\r']).next(),
        below.split(['\n', '\r']).next(),
    ];
    line.is_cell() && !row.into_iter().flatten().any(|part| part.contains('|'))
}

/// Gives a numbered item the number of the first one in its list that goes.
fn renumber(line: &mut Line, gone: &[Line]) {
    let parents = line.containers.len().saturating_sub(1);
    let Some(last) = line.containers.last_mut() else {
        return;
    };
    let ContainerKind::Item {
        number: Some(number),
        ..
    } = &mut last.kind
    else {
        return;
    };
    for gone in gone {
        if let Some(Container {
            kind:
                ContainerKind::Item {
                    number: Some(first),
                    ..
                },
            source,
        }) = gone.containers.get(parents)
            && !gone.continues
            && gone.block.start <= source.start
            && first < number
        {
            *number = *first;
            return;
        }
    }
}

fn has_same_numbers(planned: &[Container], actual: &[Container]) -> bool {
    planned.iter().zip(actual).all(|(planned, actual)| {
        !matches!(planned.kind, ContainerKind::Item { .. }) || planned.kind == actual.kind
    })
}

/// Puts a line in the containers that the text above it is in now, in place of the list items it was
/// in together with the last selected line. Returns whether that changes them.
fn move_containers(line: &mut Line, last: &Line, joined: &[Container]) -> bool {
    let mut moved = Vec::new();
    let mut is_moved = false;
    let mut is_shared = true;
    for (depth, container) in line.containers.iter().enumerate() {
        is_shared = is_shared && last.containers.get(depth) == Some(container);
        let other = joined.get(depth);
        if !is_shared || other == Some(container) {
            moved.push(container.clone());
            continue;
        }
        match other.filter(|other| is_same_variant(&other.kind, &container.kind)) {
            Some(other) => moved.push(other.clone()),
            None if starts_with_marker(&container.kind) => {}
            None => moved.push(container.clone()),
        }
        is_moved = true;
    }
    line.containers = moved;
    is_moved
}

fn is_same_variant(first: &ContainerKind, second: &ContainerKind) -> bool {
    std::mem::discriminant(first) == std::mem::discriminant(second)
}
