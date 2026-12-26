use std::{collections::BTreeSet, ops::Range};

use pliny_doc::{BlockKind, Container, ContainerKind};

use crate::screen::{self, Letter, LetterKind, Miss, Screen, holds_formatting, miss};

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
    /// The number of each list that starts on it.
    first_numbers: Vec<u64>,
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
}

/// Markdown counts only these spaces as nothing.
fn has_text(letters: &[Letter]) -> bool {
    let is_space = |letter: &Letter| matches!(letter.shown.as_str(), " " | "\t");
    !letters.iter().all(is_space)
}

/// The line that a letter is on, and how many letters are before it there.
fn line_at(lines: &[Line], index: usize) -> (usize, usize) {
    let mut column = index;
    for (line, letters) in lines.iter().map(|line| line.letters.len()).enumerate() {
        match column.checked_sub(letters.saturating_add(1)) {
            Some(rest) if line.saturating_add(1) < lines.len() => column = rest,
            _ => return (line, column),
        }
    }
    (0, column)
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
            first_numbers: Vec::new(),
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
    let mut above: Option<&Line> = None;
    let mut first_numbers = Vec::new();
    for line in &lines {
        let numbers = first_numbers_on(line, above, Some(&screen.text));
        first_numbers.push(numbers);
        above = Some(line).filter(|line| !line.is_blank()).or(above);
    }
    for (line, numbers) in lines.iter_mut().zip(first_numbers) {
        line.first_numbers = numbers;
    }
    lines
}

/// The number of each list that starts on each line of a screen.
pub fn first_numbers(screen: &Screen) -> Vec<Vec<u64>> {
    let lines = lines_of(screen, &screen.letters).into_iter();
    lines.map(|line| line.first_numbers).collect()
}

/// The number of each list that starts on a line. `above` is the last line before it that isn't
/// blank. Items with different markers in `text` are in different lists.
fn first_numbers_on(line: &Line, above: Option<&Line>, text: Option<&str>) -> Vec<u64> {
    let number_of = |container: &Container| match container.kind {
        ContainerKind::Item { number, .. } => number,
        _ => None,
    };
    let symbol_of = |container: &Container| {
        let marker = text?.get(container.source.start..)?;
        marker.chars().find(|character| !character.is_ascii_digit())
    };
    let numbers = line.containers.iter().enumerate();
    let numbers = numbers.filter_map(|(depth, container)| {
        let number = number_of(container)?;
        let is_on_line = !line.continues && line.block.start <= container.source.start;
        let above = above
            .map(|above| above.containers.as_slice())
            .unwrap_or(&[]);
        let is_next = above.get(..depth) == line.containers.get(..depth)
            && above.get(depth).and_then(number_of) == number.checked_sub(1)
            && above.get(depth).and_then(symbol_of) == symbol_of(container);
        (is_on_line && !is_next).then_some(number)
    });
    numbers.collect()
}

/// The same, but a line of some text can have only symbols on it, and counts as blank. So does an
/// empty line at the end of the draft, which is only part of code if that has no closing fence.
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
    let is_after_code = |line: &&mut Line| {
        let is_code = matches!(line.kind, BlockKind::Code { .. });
        let start = line.line_break.as_ref();
        let rest = start.and_then(|line_break| screen.text.get(line_break.source.end..));
        // Quotes have their symbols on every line.
        let is_rest_empty =
            rest.is_some_and(|rest| !rest.contains(|other| !"> \t\r\n".contains(other)));
        is_code && line.continues && line.letters.is_empty() && is_rest_empty
    };
    for line in lines.iter_mut().rev().take_while(is_after_code) {
        line.kind = BlockKind::Blank;
        line.continues = false;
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
    /// Whether that's Enter, which starts a paragraph or a list item, and not only a line break.
    pub is_new_block: bool,
    /// Where the selection starts in the source, if the symbols after it go too. They don't show,
    /// so only a selection of everything is sure to have them.
    pub symbols_from: Option<usize>,
}

/// The lines that an edit should leave on screen.
#[derive(Clone)]
pub struct Plan {
    lines: Vec<Planned>,
    /// The line that the cursor is on, and how many of its letters are before it.
    cursor: (usize, usize),
    typed: usize,
    /// Which of the lines are different from the ones before the edit.
    changed: Range<usize>,
    /// Whether the edit deletes a line break, which can make two lists one.
    joins_lines: bool,
}

#[derive(Clone)]
struct Planned {
    line: Line,
    /// Whether it's in the same block as the line above. Not set if both are right.
    is_joined: Option<bool>,
    /// Whether it's text on a line that was blank, which can become part of what's beside it.
    is_new: bool,
    /// Whether it can end up outside the list items and quotes it's in, as when Enter is pressed
    /// twice in one. Only an empty line can.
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
        (
            BlockKind::TableCell {
                column, alignment, ..
            },
            BlockKind::TableCell {
                column: other,
                alignment: other_alignment,
                ..
            },
        ) => (column, alignment) == (other, other_alignment),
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
        let (first, start) = line_at(&old, change.removed.start);
        let (last, end) = line_at(&old, change.removed.end);
        if let Some(line_break) = change.line_break.filter(|_| change.is_new_block) {
            return Self::with_new_block(&old, (first, start), line_break);
        }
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
        // The last line, if it stays apart from the first.
        let line_below = |mut line: Line| {
            let gone = old.get(first.saturating_add(1)..last).unwrap_or(&[]);
            leave_items(&mut line, gone);
            renumber(&mut line, gone);
            remove_check_box(&mut line, gone);
            line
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
        // The containers of the last line, if it stays apart.
        let mut kept: Option<Vec<Container>> = None;
        let mut takes_place_of_last = false;
        if above.can_join() || above_goes {
            let has_tail = has_text(&tail);
            let has_head = has_text(&head);
            let joins = below.can_join() || below_goes;
            let hidden = below.letters.iter().take_while(|letter| letter.is_hidden);
            let is_whole_line =
                is_selection && end <= hidden.count() && has_tail && below.can_join();
            takes_place_of_last = is_whole_line && !has_head && typed.is_empty();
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
                let gone = old.get(gone..last).unwrap_or(&[]);
                leave_items(&mut line, gone);
                renumber(&mut line, gone);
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
            let is_new =
                !takes_place_of_last && !line.has_marker() && (above.is_blank() || above_goes);
            joined = Some(line.clone());
            match change.line_break {
                Some(line_break) => {
                    // Spaces that don't show stay with the text after them.
                    let hidden = line.letters.iter().take(column).rev();
                    let hidden = hidden.take_while(|letter| letter.is_hidden).count();
                    let has_rest = line.letters.get(column..).is_some_and(has_text);
                    let column = column.saturating_sub(if has_rest { hidden } else { 0 });
                    let (upper, lower) = split(&line, column, line_break, change.before);
                    // The text is still in the block that it was in.
                    let line_above = first.checked_sub(1).and_then(|before| old.get(before));
                    let continues = line_above.is_some_and(|line| line.block == above.block);
                    let can_leave = (!upper.is_blank() || continues) && !lower.has_text();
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
                push_cells(&mut lines, &old, first..last, &is_whole);
                let line = line_below(with(below, tail));
                kept = Some(line.containers.clone());
                lines.push(planned(line, Some(false)));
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
                    let is_first = matches!(
                        above.kind,
                        BlockKind::TableCell {
                            row: 0,
                            column: 0,
                            ..
                        }
                    );
                    let is_empty = is_first && !line.has_text();
                    let place = if is_empty { 0 } else { place };
                    let mut upper = line.clone();
                    let mut lower = Line {
                        letters: upper.letters.split_off(place),
                        line_break: Some(line_break.clone()),
                        ..line
                    };
                    if above.is_cell() {
                        // Enter in a table only adds a line above or below it.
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
            if !takes_tail {
                push_cells(&mut lines, &old, first..last, &is_whole);
            }
            if !takes_tail && !below_goes {
                let line = line_below(with(below, tail));
                kept = Some(line.containers.clone());
                lines.push(Planned {
                    can_go: true,
                    ..planned(line, Some(false))
                });
            }
        }

        let changed = first..lines.len();
        let is_empty = above.can_join() && !above.has_text() && !above.continues;
        let is_filled = first == last && is_empty && has_text(&typed);
        let joins = first != last && (below.can_join() || below_goes);
        let joined = joined.filter(|_| joins);
        let (source, kind) = joined.map(|line| (line.containers, line.kind)).unzip();
        let source = source.or(kept);
        let mut is_under = true;
        let mut rest = old.iter().skip(last.saturating_add(1)).peekable();
        let is_next_joined = match rest.peek() {
            _ if below.is_blank() || is_filled => None,
            Some(next) => Some(next.continues && !below_goes),
            None => Some(false),
        };
        let mut is_joined = Some(is_next_joined);
        for next in rest {
            let mut line = next.clone();
            let is_same_block = next.block == below.block && !next.is_blank();
            match &source {
                Some(source) if is_same_block => line.containers.clone_from(source),
                Some(source) => move_containers(&mut line, below, source),
                None => {}
            }
            let mut is_joined = is_joined.take().unwrap_or(Some(next.continues));
            let is_below_other =
                is_same_block && above.block != below.block && !takes_place_of_last;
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
            lines.push(planned(line, is_joined));
        }
        let mut plan = Self {
            lines,
            cursor,
            typed: if change.line_break.is_some() {
                1
            } else {
                change.typed.len()
            },
            changed,
            joins_lines: first != last,
        };
        plan.settle();
        Some(plan)
    }

    /// The lines after Enter. A list item makes another one, and takes what's below the cursor
    /// along. Other text makes a paragraph in the same quotes, with a blank line between, and one
    /// more past an empty paragraph. An empty line leaves the quote or list item it's in.
    fn with_new_block(
        old: &[Line],
        (index, column): (usize, usize),
        line_break: &Letter,
    ) -> Option<Self> {
        let line = old.get(index)?;
        let (above, below) = (old.get(..index)?, old.get(index.saturating_add(1)..)?);
        let is_filled = |line: Option<&Line>| line.is_some_and(|line| !line.is_blank());
        let (_, tail) = line.letters.split_at_checked(column)?;
        // Spaces that don't show would on an empty line of their own.
        let hidden = tail.iter().take_while(|letter| letter.is_hidden).count();
        let is_empty_text = line.can_join() && !has_text(tail);
        let hidden = if is_empty_text { hidden } else { 0 };
        let (head, tail) = line
            .letters
            .split_at_checked(column.saturating_add(hidden))?;
        let is_heading = matches!(line.kind, BlockKind::Heading(_));
        let is_in_block =
            |other: Option<&Line>| other.is_some_and(|other| other.block == line.block);
        let goes_on = is_in_block(below.first());
        // A line of some text can have only the symbols of its formatting.
        let continues = is_in_block(above.last());
        let is_empty = !has_text(&line.letters) && !continues && !goes_on && line.can_join();
        let is_at_end = !has_text(tail);
        let is_at_start = line.can_join()
            && !continues
            && !has_text(head)
            && !(is_heading && is_at_end && !goes_on);

        let starts = |container: &Container| line.block.start <= container.source.start;
        let is_last = |container: &Container| {
            let mut below = below.iter().filter(|below| !below.is_blank());
            !below.any(|below| below.containers.contains(container))
        };
        let is_alone = |container: &Container| match container.kind {
            ContainerKind::Quote => true,
            ContainerKind::Item { .. } => starts(container) && is_last(container),
            ContainerKind::Footnote { .. } => !starts(container) && is_last(container),
            ContainerKind::Table => false,
        };
        let mut containers = line.containers.clone();
        let leaves = is_empty && !is_heading && containers.last().is_some_and(is_alone);
        // The spaces after the last symbol go with it.
        let tail = if leaves { &[] } else { tail };
        if leaves {
            containers.pop();
        }
        let is_item = |container: &&Container| matches!(container.kind, ContainerKind::Item { .. });
        let item = containers.last().filter(is_item).cloned();
        // Out of an item on the first line of another one, the line is still in that.
        let going = item.as_ref().filter(|item| !(leaves && starts(item)));
        // At the start of a task, the text and its check box move down together.
        let is_above = is_at_start && !(is_at_end && !goes_on);
        let next = going.map(|item| {
            let mut next = item.clone();
            next.source.end = next.source.start;
            if let ContainerKind::Item { number, done } = &mut next.kind {
                *number = number.map(|number| number.saturating_add(1));
                *done = done.map(|done| done && is_above);
            }
            next
        });
        let after = |containers: &[Container]| -> Vec<Container> {
            let containers = containers.iter();
            let containers = containers.map(|container| match &next {
                Some(next) if Some(container) == item.as_ref() => next.clone(),
                _ => container.clone(),
            });
            containers.collect()
        };

        let planned = |line: Line, is_joined| Planned {
            line,
            is_joined,
            is_new: false,
            can_leave: false,
            can_go: false,
        };
        let new = |kind: &BlockKind, containers: Vec<Container>, letters: &[Letter]| {
            let line = Line {
                letters: letters.to_vec(),
                line_break: Some(line_break.clone()),
                kind: kind.clone(),
                containers,
                block: line.block.clone(),
                continues: false,
                first_numbers: Vec::new(),
            };
            planned(line, Some(false))
        };
        let blank = || new(&BlockKind::Blank, containers.clone(), &[]);
        let is_under_text = is_filled(above.last());
        let mut lines: Vec<Planned> = above
            .iter()
            .map(|line| planned(line.clone(), Some(line.continues)))
            .collect();
        if !is_at_start {
            let line = Line {
                letters: head.to_vec(),
                ..line.clone()
            };
            let is_joined = Some(line.continues);
            lines.push(planned(line, is_joined));
        } else if leaves {
        } else if let Some(item) = &item {
            let mut containers = line.containers.clone();
            if let Some(ContainerKind::Item { done, .. }) =
                containers.last_mut().map(|item| &mut item.kind)
            {
                *done = done.map(|done| done && !is_above);
            }
            // The spaces before the cursor stay behind it.
            let empty = new(&BlockKind::Paragraph, containers, head);
            lines.extend(starts(item).then_some(empty));
        } else {
            let is_apart = line.is_blank() || line.has_marker();
            lines.extend((is_under_text && !is_apart).then(blank));
            let letters = if line.has_marker() { head } else { &[] };
            lines.push(new(&BlockKind::Blank, containers.clone(), letters));
        }
        let has_blank = if leaves {
            is_under_text
        } else {
            !line.is_blank() || continues
        };
        lines.extend((item.is_none() && has_blank).then(blank));

        let cursor = (lines.len(), 0);
        let kind = if is_above {
            &line.kind
        } else {
            &BlockKind::Paragraph
        };
        lines.push(new(kind, after(&containers), tail));
        if item.is_none() && is_at_end && !goes_on {
            lines.extend(is_filled(below.first()).then(blank));
        }
        let changed = above.len()..lines.len();
        for (index, old) in below.iter().enumerate() {
            let is_rest = old.block == line.block && !old.is_blank();
            let line = Line {
                kind: if is_rest { kind } else { &old.kind }.clone(),
                containers: after(&old.containers),
                ..old.clone()
            };
            // Markdown ends a list item at a blank line right after an empty first one.
            let mut between = below.iter().take(index.saturating_add(1));
            let is_gone = is_at_end && between.all(Line::is_blank) && {
                let next = below.iter().find(|below| !below.is_blank());
                next.is_some_and(|next| {
                    item.as_ref()
                        .is_some_and(|item| next.containers.contains(item))
                })
            };
            if !is_gone {
                lines.push(planned(line, Some(old.continues)));
            }
        }
        let mut plan = Self {
            lines,
            cursor,
            typed: 1,
            changed,
            joins_lines: false,
        };
        plan.settle();
        Some(plan)
    }

    /// The lines after Backspace at the start of a block, or `None` if there's nothing for it to
    /// leave.
    ///
    /// A heading becomes a paragraph. Other text leaves the innermost list item or footnote it's in,
    /// and what's below it there does too. The first paragraph of a quote leaves that alone.
    /// An empty line can't be the last thing in a list item, so it leaves the ones that end there too.
    pub fn leaving(before: &Screen, block: &Range<usize>) -> Option<Self> {
        let mut old = lines_of(before, &before.letters);
        let first = old.iter().position(|line| line.block == *block)?;
        let line = old.get(first).filter(|line| line.can_join())?.clone();
        let is_first = |container: &Container| {
            let mut above = old.iter().take(first);
            !above.any(|above| above.containers.contains(container))
        };
        let own = old.iter().skip(first);
        let own = own.take_while(|line| line.block == *block).count();
        let end = first.saturating_add(own);
        let is_heading = matches!(line.kind, BlockKind::Heading(_));
        let gone = line.containers.last().filter(|_| !is_heading);
        let moved = match gone {
            None if is_heading => 0,
            Some(gone) if gone.kind == ContainerKind::Quote && is_first(gone) => {
                let below = old.iter().skip(end);
                below.take_while(|line| line.is_blank()).count()
            }
            Some(gone)
                if starts_with_marker(&gone.kind) && (!line.is_blank() || is_first(gone)) =>
            {
                old.len().saturating_sub(end)
            }
            _ => return None,
        };
        let starts_other = line.containers.iter().any(|container| {
            starts_with_marker(&container.kind) && Some(container) != gone && is_first(container)
        });
        let is_empty = !has_text(&line.letters) && own == 1 && !starts_other;
        let below = old.iter().skip(end).find(|line| !line.is_blank());
        let ends = |container: &Container| {
            starts_with_marker(&container.kind)
                && below.is_none_or(|below| !below.containers.contains(container))
        };
        let mut left = line.containers.clone();
        left.retain(|container| Some(container) != gone);
        while is_empty && left.pop_if(|last| ends(last)).is_some() {}
        // Markdown ends an item whose first two lines are empty, so the line can only go.
        let above = first.checked_sub(1).and_then(|above| old.get(above));
        let is_below_marker = above.is_some_and(|above| {
            let mut own = above.containers.iter().rev();
            let item = own.find(|own| starts_with_marker(&own.kind));
            above.has_marker()
                && !has_text(&above.letters)
                && item.is_some_and(|item| {
                    matches!(item.kind, ContainerKind::Item { .. }) && left.contains(item)
                })
        });
        if is_empty && is_below_marker {
            return None;
        }
        let has_blank = |line: Option<&Line>| line.is_some_and(|line| !line.is_blank());
        let has_above =
            is_empty && has_blank(first.checked_sub(1).and_then(|above| old.get(above)));
        let has_below = is_empty && has_blank(old.get(end));
        for (index, line) in old.iter_mut().enumerate().skip(first) {
            if index < end {
                line.kind = BlockKind::Paragraph;
                line.containers.clone_from(&left);
            } else if index < end.saturating_add(moved) {
                line.containers.retain(|container| Some(container) != gone);
            }
        }

        let blank = Line {
            letters: Vec::new(),
            line_break: old.iter().find_map(|line| line.line_break.clone()),
            kind: BlockKind::Blank,
            ..old.get(first)?.clone()
        };
        let mut lines = Vec::new();
        for (index, mut line) in old.into_iter().enumerate() {
            if index == first {
                let hidden = line.letters.iter().take_while(|letter| letter.is_hidden);
                line.letters.drain(..hidden.count());
            }
            let is_above = has_above && index == first;
            let is_below = has_below && index.checked_add(1) == Some(end);
            lines.extend(is_above.then(|| blank.clone()));
            lines.push(line);
            lines.extend(is_below.then(|| blank.clone()));
        }
        let lines = lines.into_iter().map(|line| Planned {
            is_joined: Some(line.continues),
            line,
            is_new: false,
            can_leave: false,
            can_go: false,
        });
        let added = usize::from(has_above).saturating_add(usize::from(has_below));
        let mut plan = Self {
            lines: lines.collect(),
            cursor: (first.saturating_add(usize::from(has_above)), 0),
            typed: 0,
            changed: first..end.saturating_add(added),
            joins_lines: false,
        };
        plan.settle();
        Some(plan)
    }

    /// Whether the blank lines on screen are in as many quotes as the planned ones.
    pub fn has_quoted_blanks(&self, after: &Screen) -> bool {
        let quotes = |line: &Line| {
            let containers = line.containers.iter();
            let quotes = containers.filter(|container| container.kind == ContainerKind::Quote);
            line.is_blank().then(|| quotes.count())
        };
        let lines = lines_of(after, &after.letters);
        let planned = self.lines.iter().map(|planned| quotes(&planned.line));
        lines.iter().map(quotes).eq(planned)
    }

    /// Writes the references to some footnotes as text, which is what markdown makes of them without
    /// the footnote.
    pub fn spell_references(&mut self, labels: &BTreeSet<String>) {
        let is_gone = |letter: &Letter| {
            let label = letter.markdown.strip_prefix("[^");
            let label = label.and_then(|label| label.strip_suffix(']'));
            label.is_some_and(|label| labels.contains(&label.to_lowercase()))
        };
        let spelled = |letters: &[Letter]| -> Vec<Letter> {
            let letters = letters.iter().flat_map(|letter| {
                let spelled = is_gone(letter).then(|| {
                    let characters = letter.markdown.chars().map(|character| Letter {
                        shown: character.into(),
                        kind: LetterKind::Text,
                        markdown: String::new(),
                        ..letter.clone()
                    });
                    characters.collect()
                });
                spelled.unwrap_or_else(|| vec![letter.clone()])
            });
            letters.collect()
        };
        let (line, column) = self.cursor;
        for (index, planned) in self.lines.iter_mut().enumerate() {
            let letters = &mut planned.line.letters;
            if index == line {
                self.cursor.1 = spelled(letters.get(..column).unwrap_or(&[])).len();
            }
            *letters = spelled(letters);
        }
    }

    /// The same with the indentation that each line has on screen now. It doesn't show, and how
    /// much a line needs depends on the list item it's in.
    fn with_indentation(&self, after: &Screen, actual: &[Line]) -> Self {
        let mut plan = self.clone();
        let cursor = plan.cursor.0;
        // How far a line is indented without showing it, past what its list item needs.
        let own_indentation = |line: &Line| {
            let first = line.letters.iter().find(|letter| !letter.is_hidden)?;
            let mut blocks = after.faded.blocks().iter();
            let block = blocks.find(|block| block.source == line.block)?;
            let above = after.text.get(..first.source.start)?;
            let lead = above.rsplit(['\n', '\r']).next()?;
            screen::width(lead).checked_sub(screen::indentation(&after.text, block))
        };
        let old_blanks = groups(&self.lines, |planned| planned.line.is_blank());
        let new_blanks = groups(actual, Line::is_blank);
        let pairs = old_blanks.iter().zip(&new_blanks);
        let has_only_hidden = |line: &Line| {
            !line.letters.is_empty() && line.letters.iter().all(|letter| letter.is_hidden)
        };
        let mut blanks = pairs.flat_map(|((old, _), (new, _))| {
            let new = new.iter().copied().map(Some);
            new.chain(std::iter::repeat(None)).take(old.len())
        });
        for (index, planned) in plan.lines.iter_mut().enumerate() {
            if !planned.line.is_blank() {
                continue;
            }
            let letters = &mut planned.line.letters;
            match blanks.next().flatten() {
                Some(line) if index != cursor => letters.clone_from(&line.letters),
                Some(line)
                    if (self.typed == 0 || has_only_hidden(line))
                        && line.letters.len() != letters.len() =>
                {
                    let below = letters.len().saturating_sub(plan.cursor.1);
                    letters.clone_from(&line.letters);
                    plan.cursor.1 = letters.len().saturating_sub(below);
                }
                _ => {}
            }
        }
        let (cursor, column) = plan.cursor;
        let lines = plan.lines.iter_mut().enumerate();
        let lines = lines.filter(|(_, planned)| !planned.line.is_blank());
        let actual = actual.iter().filter(|line| !line.is_blank());
        let above = [None].into_iter().chain(actual.clone().map(Some));
        for (((index, planned), line), above) in lines.zip(actual).zip(above) {
            let letters = &mut planned.line.letters;
            // A space that starts some code has the backtick before it, so it isn't indentation.
            let first = line.letters.iter().find(|letter| !letter.is_hidden);
            let starts_with_code = first.is_some_and(Letter::is_code);
            let is_space = |letter: &&Letter| {
                matches!(letter.shown.as_str(), " " | "\t")
                    && (letter.is_hidden || !letter.is_code() || !starts_with_code)
            };
            let spaces = |letters: &[Letter]| letters.iter().take_while(is_space).count();
            let hidden = |letters: &[Letter]| letters.iter().take_while(|it| it.is_hidden).count();
            let is_changed = self.changed.contains(&index);
            let shown = spaces(letters);
            // Spaces on an empty line show, and with text after them they're indentation.
            let is_indentation = is_changed
                && !line.has_marker()
                && shown > hidden(letters)
                && own_indentation(line).is_some_and(|own| own >= shown);
            // More text than a list item shows its indentation.
            let old = if is_changed && !is_indentation {
                hidden(letters)
            } else {
                spaces(letters)
            };
            let new = hidden(&line.letters);
            let is_same = shown == spaces(&line.letters) || shown > old;
            // After a marker, the spaces can be what the writer typed.
            let is_left_out = new < old && is_changed;
            // A list item can have as many after its marker as the one above.
            let is_like_above = is_changed
                && line.has_marker()
                && above.is_some_and(|above| above.has_marker() && hidden(&above.letters) == new);
            let is_first = line.has_marker() || index == 0;
            if is_same || is_first && !is_left_out && !is_like_above {
                continue;
            }
            letters.splice(..old, line.letters.iter().take(new).cloned());
            if index == cursor {
                plan.cursor.1 = column.saturating_sub(old).saturating_add(new);
            }
        }
        plan
    }

    /// The containers of the line that the cursor should be on, if nothing is on it.
    pub fn empty_line(&self) -> Option<Vec<ContainerKind>> {
        let planned = self.lines.get(self.cursor.0)?;
        let containers = planned.line.containers.iter();
        let containers = containers.map(|container| container.kind.clone()).collect();
        planned.line.is_blank().then_some(containers)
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
                // The text right after a check box can't be in anything else, such as a quote.
                let task = line.containers.iter().position(|container| {
                    let is_task =
                        matches!(container.kind, ContainerKind::Item { done: Some(_), .. });
                    is_task && starts(&container)
                });
                if let Some(task) = task {
                    line.containers.truncate(task.saturating_add(1));
                }
                let is_first = line.containers.iter().any(|container| starts(&container));
                let is_text = matches!(line.kind, BlockKind::Paragraph | BlockKind::Blank);
                let is_blank = (is_text || planned.is_joined == Some(true) || has_more)
                    && !line.has_text()
                    && !is_first;
                // Markdown only has underlined headings at the start of a task, and those need
                // text.
                let is_task = |container: &&Container| {
                    matches!(container.kind, ContainerKind::Item { done: Some(_), .. })
                };
                let task = line.containers.last().filter(is_task);
                let is_heading = matches!(line.kind, BlockKind::Heading(_));
                let is_emptied_task = is_heading
                    && !has_more
                    && !line.has_text()
                    && task.as_ref().is_some_and(starts);
                if is_blank {
                    line.kind = BlockKind::Blank;
                } else if line.is_blank() || is_emptied_task {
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

    /// Every way to match the lines on screen with the planned ones. There can be one more blank
    /// line between any two lines with text, and none after a list item without text.
    pub fn fits(&self, after: &Screen, can_become_literal: bool) -> Vec<Fit> {
        self.try_fits(after, can_become_literal).unwrap_or_default()
    }

    fn try_fits(&self, after: &Screen, can_become_literal: bool) -> Option<Vec<Fit>> {
        let lines = lines_of(after, &after.letters);
        let actual = groups(&lines, |line| line.is_blank());
        let planned = groups(&self.lines, |planned| planned.line.is_blank());
        if actual.len() != planned.len() {
            return None;
        }
        let joined = self.match_lines(&planned, &actual)?;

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
            let is_shorter = others.len().saturating_add(1) == length;
            if let Some(going) = going.filter(|_| is_shorter) {
                let going = places.start().saturating_add(going);
                ways.iter_mut().for_each(|(_, less)| less.push(going));
            } else if others.len() == length.saturating_add(1) {
                added = added.saturating_add(1);
                let all = std::mem::take(&mut ways).into_iter();
                let all = all.flat_map(|(more, less)| {
                    places.clone().map(move |place| {
                        let mut more = more.clone();
                        more.push(place);
                        (more, less.clone())
                    })
                });
                ways = all.collect();
            } else {
                let above = index.checked_sub(1).and_then(|above| planned.get(above));
                let is_empty = above
                    .and_then(|(_, line)| *line)
                    .is_some_and(|above| !above.line.has_text());
                if !is_empty || !others.is_empty() || length == 0 {
                    return None;
                }
                missing = missing.saturating_add(length);
                let all = places.take(length);
                ways.iter_mut()
                    .for_each(|(_, less)| less.extend(all.clone()));
            }
        }
        let indented = self.with_indentation(after, &lines);
        let fits = ways.iter().filter_map(|(more, less)| {
            let (letters, near) = indented.letters(more, less)?;
            if letters.len() != after.letters.len() {
                return None;
            }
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
        // Whether the block above has a line that changed.
        let mut is_block_changed = false;
        let mut joined = Vec::new();
        let is_changed = |line: &Planned| {
            let mut changed = self.changed_lines();
            changed.any(|changed| std::ptr::eq(changed, line))
        };
        for (index, ((old_blanks, new), (blanks, line))) in planned.iter().zip(actual).enumerate() {
            let (Some(new), Some(line)) = (new, line) else {
                return (new.is_none() && line.is_none()).then_some(joined);
            };
            if !is_changed(new) {
                let numbers = &new.line.first_numbers;
                let is_right = if numbers.is_empty() {
                    // The list can have lost the items above.
                    let above = above.map(|(above, _)| &above.line);
                    line.first_numbers.is_empty()
                        || !first_numbers_on(&new.line, above, None).is_empty()
                } else {
                    let is_beside = is_block_changed || old_blanks.iter().copied().any(is_changed);
                    let can_join = line.first_numbers.is_empty() && is_beside;
                    can_join || *numbers == line.first_numbers
                };
                if !is_right {
                    return None;
                }
            }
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
            // Raw HTML that's alone in a paragraph is a block of its own in markdown.
            let mut letters = new.line.letters.iter();
            let becomes_raw = line.kind == BlockKind::Source
                && new.line.kind == BlockKind::Paragraph
                && letters.all(|letter| letter.kind == LetterKind::Literal);
            if !is_same_kind(&line.kind, &new.line.kind) && !is_part_of_above && !becomes_raw {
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
                            // Quotes beside each other look like one.
                            planned_starts(container) == starts(other)
                                || container.kind == ContainerKind::Quote
                        });
                // Markdown counts the items below the first one of a list itself.
                let is_counted = self.joins_lines && line.first_numbers.is_empty();
                let has_same_numbers =
                    || is_counted || has_same_numbers(containers, &line.containers);
                if !is_same || is_changed(new) && !has_same_numbers() {
                    return None;
                }
            }
            // A joined line can be in what the line above is in instead.
            if !is_joined || looks(containers, &line.containers) {
                seen.extend(containers);
                seen_actual.extend(&line.containers);
            }
            joined.push(is_joined);
            is_block_changed = is_changed(new) || is_joined && is_block_changed;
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
) {
    let between = old.get(selected.start.saturating_add(1)..selected.end);
    for line in between.unwrap_or(&[]) {
        if line.is_cell() && !is_whole(&line.block) {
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

/// Takes a line that starts an item out of the items around it that lose their first line.
fn leave_items(line: &mut Line, gone: &[Line]) {
    let is_marker = |container: &Container| starts_with_marker(&container.kind);
    let Some(own) = line.containers.iter().rfind(|own| is_marker(own)).cloned() else {
        return;
    };
    line.containers.retain(|container| {
        let mut gone = gone.iter();
        let is_gone = gone.any(|gone| {
            gone.containers.contains(container)
                && gone.has_marker()
                && gone.block.start <= container.source.start
        });
        *container == own || !is_marker(container) || !is_gone
    });
}

/// Takes the check box from the item of some code if the text after it goes. Markdown only has one
/// before text.
fn remove_check_box(line: &mut Line, gone: &[Line]) {
    let last = line.containers.last_mut();
    let is_start = |item: &Container| {
        let mut gone = gone.iter();
        gone.any(|gone| gone.containers.contains(item) && gone.has_marker())
    };
    if let Some(item) = last.filter(|item| is_start(item))
        && let ContainerKind::Item { done, .. } = &mut item.kind
    {
        *done = None;
    }
}

/// Gives a numbered item the number of the first one in its list that goes.
fn renumber(line: &mut Line, gone: &[Line]) {
    let is_marker = |container: &Container| starts_with_marker(&container.kind);
    let parents = line.containers.iter().rposition(is_marker).unwrap_or(0);
    let Some(last) = line.containers.get_mut(parents) else {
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
/// in together with the last selected line.
fn move_containers(line: &mut Line, last: &Line, joined: &[Container]) {
    let mut moved = Vec::new();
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
    }
    line.containers = moved;
}

fn is_same_variant(first: &ContainerKind, second: &ContainerKind) -> bool {
    std::mem::discriminant(first) == std::mem::discriminant(second)
}
