use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
};

use anyhow::{Context as _, Result, bail, ensure};
use pliny_doc::{
    BlockKind, Command, Container, ContainerKind, Document, Format, Formats, Link, Outcome,
    Position, RunKind, Selection, ViewBlock, ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    lines::{self, Change, Fit, Plan},
    screen::{self, Letter, LetterKind, Miss, Screen},
    search,
};

/// How often commands had to do something other than what the writer asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub format_commands: u64,
    /// Formatting commands that changed nothing because markdown can't say it.
    pub refused: u64,
    /// Typing and deleting in text that can hold formatting.
    pub edits: u64,
    /// Typing and deleting that wrote symbols again.
    pub rewritten: u64,
    /// Typing and deleting that took formatting off punctuation.
    pub punctuation: u64,
    /// Typing that couldn't have the formatting it should.
    pub unformatted: u64,
    /// Typing and deleting that had to change the formatting of other letters.
    pub others: u64,
    /// Typing and deleting that changed what other text means, as when a line turns into code.
    pub reinterpreted: u64,
    /// Typing that finished some formatting.
    pub substitutions: u64,
}

impl Tally {
    pub fn add(&mut self, other: Self) {
        for (count, other) in [
            (&mut self.format_commands, other.format_commands),
            (&mut self.refused, other.refused),
            (&mut self.edits, other.edits),
            (&mut self.rewritten, other.rewritten),
            (&mut self.punctuation, other.punctuation),
            (&mut self.unformatted, other.unformatted),
            (&mut self.others, other.others),
            (&mut self.reinterpreted, other.reinterpreted),
            (&mut self.substitutions, other.substitutions),
        ] {
            *count = count.saturating_add(other);
        }
    }
}

impl fmt::Display for Tally {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "Formatting commands: {}, and markdown couldn't say {}.",
            self.format_commands, self.refused
        )?;
        write!(
            formatter,
            "Edits: {}. {} wrote symbols again and {} finished some formatting. Markdown couldn't \
             format the punctuation in {}, the typed text in {} or other letters in {}, and {} \
             changed what other text means.",
            self.edits,
            self.rewritten,
            self.substitutions,
            self.punctuation,
            self.unformatted,
            self.others,
            self.reinterpreted
        )
    }
}

fn count(tally: &mut u64) {
    *tally = tally.saturating_add(1);
}

/// Runs commands and compares what each does to the screen with what it should do.
///
/// It works out the intended result from the characters and styles on screen before the command,
/// and reads the result by parsing the text again. When some formatting is missing, it looks for
/// markdown that has it.
#[derive(Clone, Default)]
pub struct Checker {
    /// What the next letter should be formatted with, if the text around it doesn't say.
    next: Option<Formats>,
    /// The draft before and after the last command, if that added a line break or a new block.
    line: Option<(Draft, Draft)>,
    /// Whether it's right that the next deletion says no. A script can say so, for text that markdown
    /// can't write.
    pub can_refuse: bool,
    pub tally: Tally,
}

/// The text of each section, and the selection.
type Draft = (Vec<Option<String>>, Selection);

fn draft(document: &Document, selection: Selection) -> Draft {
    let sections = 0..document.section_count();
    let texts = sections.map(|section| document.section_text(section));
    (texts.collect(), selection)
}

/// What a selection in hidden mode should be. One with only one end in a code block or table takes
/// in all of it.
pub fn with_whole_blocks(document: &Document, selection: Selection) -> Result<Selection> {
    if selection.is_cursor() {
        return Ok(selection);
    }
    let text_at = |position: Position| -> Result<Option<Range<usize>>> {
        let screen = Screen::new(document, position.section)?;
        let mut blocks = screen.blocks_in(&(position.offset..position.offset));
        let whole = blocks.next().and_then(|block| screen.whole_block(block));
        Ok(whole.map(|(_, text)| text))
    };
    let (mut start, mut end) = (selection.start(), selection.end());
    let (first, last) = (text_at(start)?, text_at(end)?);
    if start.section == end.section && first == last {
        return Ok(selection);
    }
    let cut = |text: Option<Range<usize>>, offset: usize| {
        text.filter(|text| text.start < offset && offset < text.end)
    };
    start.offset = cut(first, start.offset).map_or(start.offset, |text| text.start);
    end.offset = cut(last, end.offset).map_or(end.offset, |text| text.end);
    let is_backwards = selection.head < selection.anchor;
    let (anchor, head) = if is_backwards {
        (end, start)
    } else {
        (start, end)
    };
    Ok(Selection { anchor, head })
}

/// The text of each section with every line ending as `\n`, and where the cursor is in that.
fn lines_in(document: &Document, cursor: Position) -> Result<(Vec<String>, Position)> {
    let lines = |text: &str| text.replace("\r\n", "\n");
    let text = document.section_text(cursor.section);
    let text = text.context("the cursor is in no section")?;
    let above = text.get(..cursor.offset);
    let above = above.context("the cursor is inside a character")?;
    let sections = (0..document.section_count()).filter_map(|index| document.section_text(index));
    let cursor = Position {
        offset: lines(above).len(),
        ..cursor
    };
    Ok((sections.map(|text| lines(&text)).collect(), cursor))
}

/// `edges` is where the selection starts and ends.
fn check_line_endings(before: &str, after: &str, ending: &str, edges: [usize; 2]) -> Result<()> {
    // Half of a line ending that the selection splits stays.
    let is_split = edges
        .iter()
        .any(|edge| is_inside_line_ending(before, *edge));
    ensure!(
        is_split || keeps_line_endings(before, after, ending),
        "it adds a line ending that doesn't match the draft's, in {after:?}"
    );
    Ok(())
}

fn ends_line(command: &Command) -> bool {
    match command {
        Command::Type(text) => matches!(text.as_str(), "\n" | "\r" | "\r\n"),
        Command::NewLine | Command::LineBreak => true,
        _ => false,
    }
}

impl Checker {
    /// Call this when something other than a command moves the cursor.
    pub fn forget_formats(&mut self) {
        self.next = None;
    }

    /// Call this when something other than a command changes the text.
    pub fn forget(&mut self) {
        self.next = None;
        self.line = None;
    }

    pub fn run(
        &mut self,
        command: &Command,
        document: &mut Document,
        viewpoint: &mut Viewpoint,
    ) -> Result<Outcome> {
        let before = document.clone();
        let from = viewpoint.clone();
        let outcome = command.run(document, viewpoint)?;
        if viewpoint.mode() == ViewMode::Hidden {
            let selection = viewpoint.selection();
            ensure!(
                with_whole_blocks(document, selection)? == selection,
                "the selection has only part of a code block or table"
            );
        }
        let is_edit = outcome != Outcome::CannotDelete;
        if ends_line(command) && !from.selection().is_cursor() && is_edit {
            self.check_line_in_place(command, (before, from), (document, viewpoint))?;
            return Ok(outcome);
        }
        let step = Step {
            before: &before,
            after: document,
            from: from.selection(),
            to: viewpoint.selection(),
            mode: from.mode(),
        };
        let line = self.line.take();
        let (old, new) = (draft(&before, step.from), draft(step.after, step.to));
        let is_text_same = old.0 == new.0;
        match line {
            Some((first, last))
                if *command == Command::Backspace
                    && step.mode == ViewMode::Hidden
                    && last == old =>
            {
                ensure!(
                    new == first,
                    "Backspace right after Enter should give back {first:?}, but it gives {new:?}"
                );
                self.keep_formats(&step)?;
            }
            line => {
                self.check(command, &step, outcome)?;
                self.line = line.filter(|_| is_text_same);
            }
        }
        if ends_line(command) && !is_text_same {
            self.line = Some((old, new));
        }
        ensure!(
            viewpoint.mode() == step.mode || matches!(command, Command::View(_)),
            "it changed the view mode"
        );
        Ok(outcome)
    }

    /// Checks Enter over a selection, which should delete it and then do what Enter does there. The
    /// line ending is the one that the draft had there before.
    fn check_line_in_place(
        &mut self,
        command: &Command,
        (mut document, mut viewpoint): (Document, Viewpoint),
        (after, to): (&Document, &Viewpoint),
    ) -> Result<()> {
        let ending = document.line_ending(viewpoint.selection().start())?;
        for section in 0..document.section_count() {
            let texts = document
                .section_text(section)
                .zip(after.section_text(section));
            let (before, after) = texts.context("a section is gone")?;
            let selected = selected_part(&document, viewpoint.selection(), section)?;
            check_line_endings(&before, &after, ending, [selected.start, selected.end])?;
        }
        let deletion = self.run(&Command::Backspace, &mut document, &mut viewpoint);
        let mut outcome = deletion.context("deleting the selection went wrong")?;
        let cursor = viewpoint.selection().head;
        let screen = Screen::new(&document, cursor.section)?;
        let mut blocks = screen.blocks_in(&(cursor.offset..cursor.offset));
        if !blocks.any(is_in_table) {
            outcome = self.run(command, &mut document, &mut viewpoint)?;
        }
        let intended = lines_in(&document, viewpoint.selection().head)?;
        let actual = lines_in(after, to.selection().head)?;
        ensure!(
            outcome == Outcome::Done && intended == actual,
            "it should do the same as deleting the selection first, which gives {intended:?}, but \
             it gives {actual:?}"
        );
        let line = self.line.take();
        self.line = line.map(|(first, _)| (first, draft(after, to.selection())));
        Ok(())
    }

    fn keep_formats(&mut self, step: &Step<'_>) -> Result<()> {
        let cursor = step.to.head;
        let after = Screen::new(step.after, cursor.section)?;
        let (around, _) = around(&after, cursor.offset, step.mode)?;
        self.next = self.next.filter(|next| *next != around);
        Ok(())
    }

    fn check(&mut self, command: &Command, step: &Step<'_>, outcome: Outcome) -> Result<()> {
        match command {
            Command::Undo | Command::Redo => {
                if !step.changed_nothing() {
                    self.forget_formats();
                }
                Ok(())
            }
            Command::View(mode) => {
                let from = match mode {
                    ViewMode::Hidden => with_whole_blocks(step.before, step.from)?,
                    ViewMode::Faded => step.from,
                };
                let step = Step { from, ..*step };
                ensure!(step.changed_nothing(), "it changed the draft");
                Ok(())
            }
            Command::Format(format) if step.from.is_cursor() => {
                ensure!(step.changed_nothing(), "it changed the draft");
                self.toggle_typing_format(*format, step, outcome)
            }
            Command::Format(format) => self.check_format(*format, step, outcome),
            Command::Type(_)
            | Command::NewLine
            | Command::LineBreak
            | Command::Backspace
            | Command::Delete => {
                if outcome == Outcome::Done {
                    return self.check_edit(command, step);
                }
                ensure!(
                    step.changed_nothing(),
                    "it said no, but it changed the draft"
                );
                ensure!(
                    self.can_refuse || step.leaves_note_before_link(command)?,
                    "it said no, but a deletion should work"
                );
                Ok(())
            }
        }
    }

    fn toggle_typing_format(
        &mut self,
        format: Format,
        step: &Step<'_>,
        outcome: Outcome,
    ) -> Result<()> {
        let screen = Screen::new(step.before, step.from.head.section)?;
        let offset = step.from.head.offset;
        let mut blocks = screen.blocks_in(&(offset..offset));
        let can_format = blocks
            .next()
            .is_some_and(|block| screen::holds_formatting(&block.kind));
        ensure!(
            can_format == (outcome == Outcome::Done),
            "it should work only where text can have formatting"
        );
        if can_format {
            let (around, _) = around(&screen, offset, step.mode)?;
            let next = self.next.unwrap_or(around);
            let next = if next.contains(format) {
                next.without(format)
            } else {
                next.with(format)
            };
            self.next = Some(next).filter(|next| *next != around);
        }
        Ok(())
    }

    fn check_format(&mut self, format: Format, step: &Step<'_>, outcome: Outcome) -> Result<()> {
        count(&mut self.tally.format_commands);
        let sections = step.from.start().section..=step.from.end().section;
        let screens = sections
            .clone()
            .map(|section| {
                let before = Screen::new(step.before, section)?;
                let selected = step.selected(section)?;
                let selected = before.index_at(selected.start)..before.index_at(selected.end);
                Ok((before, Screen::new(step.after, section)?, selected))
            })
            .collect::<Result<Vec<_>>>()?;
        let counts = |letter: &Letter| letter.can_have(format) && !letter.is_space();
        let mut counted = screens
            .iter()
            .flat_map(|(before, _, selected)| {
                before
                    .letters
                    .iter()
                    .skip(selected.start)
                    .take(selected.len())
            })
            .filter(|letter| counts(letter))
            .peekable();
        if counted.peek().is_none() {
            ensure!(
                outcome == Outcome::CannotFormat && step.changed_nothing(),
                "there was nothing to format"
            );
            return Ok(());
        }
        let is_on = counted.any(|letter| !letter.formats.contains(format));
        let intended = |before: &Screen, selected: &Range<usize>| -> Vec<Letter> {
            let letters = before.letters.iter().enumerate();
            let formatted = letters.map(|(index, letter)| {
                let mut letter = letter.clone();
                if selected.contains(&index) && letter.can_have(format) {
                    letter.formats = if is_on {
                        letter.formats.with(format)
                    } else {
                        letter.formats.without(format)
                    };
                }
                letter
            });
            formatted.collect()
        };
        if outcome == Outcome::CannotFormat {
            ensure!(step.changed_nothing(), "it said no but changed the draft");
            count(&mut self.tally.refused);
            for (before, _, selected) in &screens {
                if !can_format(before, &intended(before, selected), selected, counts)? {
                    return Ok(());
                }
            }
            bail!("it said no, but markdown can say it");
        }
        self.forget_formats();
        step.check_other_sections(sections.clone())?;
        for (before, after, selected) in &screens {
            let intended = intended(before, selected);
            let miss_of = |screen: &Screen| {
                let miss = screen::miss(&intended, &(0..0), &screen.letters, false);
                miss.filter(|_| before.kinds().eq(screen.kinds()))
            };
            let miss = miss_of(after).filter(|miss| *miss <= Miss::Space);
            ensure!(miss.is_some(), "{}", difference(&intended, after));
            if miss == Some(Miss::Space) {
                let better =
                    search::find_better(before, after, &intended, selected, miss, miss_of)?;
                ensure!(
                    better.is_none(),
                    "{}\n\nand {better:?} is better",
                    difference(&intended, after)
                );
            }
            check_code_lines(before, after)?;
        }
        let words = |document: &Document, selection: Selection| -> Result<Vec<String>> {
            let mut words = Vec::new();
            for section in sections.clone() {
                let screen = Screen::new(document, section)?;
                let selected = selected_part(document, selection, section)?;
                let selected = screen.index_at(selected.start)..screen.index_at(selected.end);
                let letters = screen
                    .letters
                    .iter()
                    .skip(selected.start)
                    .take(selected.len());
                words.extend(letters.map(|letter| letter.shown.clone()));
                words.push(String::new());
            }
            Ok(words)
        };
        ensure!(
            words(step.before, step.from)? == words(step.after, step.to)?
                && (step.from.anchor < step.from.head) == (step.to.anchor < step.to.head),
            "it selects something else"
        );
        Ok(())
    }

    fn check_edit(&mut self, command: &Command, step: &Step<'_>) -> Result<()> {
        let key = match command {
            Command::Type(text) if !matches!(text.as_str(), "\n" | "\r" | "\r\n") => text.as_str(),
            Command::Type(_) | Command::NewLine | Command::LineBreak => {
                step.before.line_ending(step.from.start())?
            }
            _ => "",
        };
        ensure!(step.to.is_cursor(), "it leaves something selected");
        ensure!(
            step.to.head.section == step.from.start().section,
            "the cursor is in another section"
        );
        let sections = step.from.start().section..=step.from.end().section;
        step.check_other_sections(sections.clone())?;
        for section in sections {
            let before = Screen::new(step.before, section)?;
            let after = Screen::new(step.after, section)?;
            let is_first = section == step.from.start().section;
            let ending = step.before.line_ending(step.from.start())?;
            let selected = step.selected(section)?;
            let edges = [selected.start, selected.end];
            check_line_endings(&before.text, &after.text, ending, edges)?;
            let is_line_break = is_first
                && matches!(key, "\n" | "\r\n")
                && (step.mode == ViewMode::Faded || can_have_break(&before, &selected));
            let mut edit = Edit {
                typed: if is_line_break || is_first && !matches!(key, "\n" | "\r\n") {
                    key
                } else {
                    ""
                },
                is_line_break,
                is_new_block: is_line_break
                    && (*command != Command::LineBreak
                        || step.mode == ViewMode::Hidden && is_empty_item(&before, selected.start))
                    && before.blocks_in(&selected).next().is_some_and(|block| {
                        can_join(block) || block.kind == BlockKind::SceneBreak
                    }),
                is_alone: step.from.start().section == step.from.end().section,
                removed: selected.clone(),
                selected,
                before,
            };
            let state = State {
                screen: &after,
                cursor: is_first.then_some(step.to.head.offset),
            };
            let is_source = matches!(edit.blocks(), Touched::Source);
            let without_links = if step.mode == ViewMode::Hidden && !is_source {
                edit.without_lost_links(&after)?
            } else {
                None
            };
            let original = without_links.map(|without| std::mem::replace(&mut edit, without));
            let check_rest = |edit: &Edit<'_>| {
                let edit = original.as_ref().unwrap_or(edit);
                check_rest_of_source(&edit.before, &edit.selected, &after)
            };
            if step.from.is_cursor() && key.is_empty() {
                let is_backspace = *command == Command::Backspace;
                match beside(&edit.before, edit.removed.start, is_backspace, step.mode)? {
                    Beside::Letter(range) => edit.removed = range,
                    Beside::BlankLine(blank) => {
                        check_blank_line(&edit, &blank, &state)?;
                        check_rest(&edit)?;
                        let is_same = after.text == edit.before.text;
                        self.next = self.next.filter(|_| is_same);
                        continue;
                    }
                    Beside::Block(plan) => {
                        self.check_leaving(&edit, *plan, step, &state)?;
                        check_rest(&edit)?;
                        check_fences(&edit, &after)?;
                        check_code_lines(&edit.before, &after)?;
                        let (around, _) = around(&after, step.to.head.offset, step.mode)?;
                        self.next = self.next.filter(|next| *next != around);
                        continue;
                    }
                }
                edit.selected = edit.removed.clone();
            }
            // Both keys do the same to a selection, so what's on either side of it doesn't join.
            let is_deletion = matches!(command, Command::Backspace | Command::Delete);
            let joined = if is_deletion && step.from.is_cursor() {
                edit.joined(*command == Command::Backspace)?
            } else {
                None
            };
            let formats = match joined {
                Some(joined) => self.check_beside_blank(&edit, &joined, step, &state)?,
                None => self.check_replacement(&edit, step, &state)?,
            };
            check_rest(&edit)?;
            if step.mode == ViewMode::Hidden {
                check_line_symbols(&edit, &state)?;
                check_fences(&edit, &after)?;
                check_code_lines(&edit.before, &after)?;
            }
            if is_first {
                let last = last_formats(&after, step.to.head.offset);
                let next = if !edit.typed.is_empty() || edit.removes_text() {
                    formats
                } else {
                    // Only spaces are gone.
                    let is_same = after.text == edit.before.text;
                    self.next.filter(|next| is_same || last == Some(*next))
                };
                let (around, _) = around(&after, step.to.head.offset, step.mode)?;
                self.next = next.filter(|next| *next != around);
            }
        }
        Ok(())
    }

    /// Checks Delete at the end of some text with a blank line below it, and Backspace at the start of
    /// some with one above. If the blank line can't go, because the text above and below would turn
    /// into something else, the two are joined.
    fn check_beside_blank(
        &mut self,
        edit: &Edit<'_>,
        joined: &Edit<'_>,
        step: &Step<'_>,
        state: &State<'_>,
    ) -> Result<Option<Formats>> {
        let unchanged = State {
            screen: &edit.before,
            cursor: None,
        };
        let tally = self.tally;
        let deleted = self.check_replacement(edit, step, state);
        if deleted.is_ok() && state.screen.text != edit.before.text {
            return deleted;
        }
        self.tally = tally;
        let below = edit
            .before
            .blocks_in(&(joined.removed.end..joined.removed.end));
        // Only an underline makes a heading of several lines, and it would take in the text above.
        let is_long_heading = below.last().is_some_and(|below| {
            let text = edit
                .before
                .text
                .get(edit.before.content_at(below.source.end));
            matches!(below.kind, BlockKind::Heading(_))
                && text.is_some_and(|text| text.contains(['\n', '\r']))
        });
        let can_go = !is_long_heading && self.check_replacement(edit, step, &unchanged).is_err();
        self.tally = tally;
        if can_go {
            deleted
        } else {
            self.check_replacement(joined, step, state)
                .context("the blank line can't go, so the text on both sides should be joined")
        }
    }

    /// Checks Backspace at the start of a heading, list item, quote or footnote.
    fn check_leaving(
        &mut self,
        edit: &Edit<'_>,
        mut plan: Plan,
        step: &Step<'_>,
        state: &State<'_>,
    ) -> Result<()> {
        let mut gone = footnotes(&edit.before);
        gone.retain(|label| !footnotes(state.screen).contains(label));
        plan.spell_references(&gone);
        let (letters, near) = plan.exact().context("the cursor is on no line")?;
        let has_quoted_blanks = plan.has_quoted_blanks(state.screen);
        let intent = Intent {
            letters,
            near,
            plans: vec![plan],
            can_become_literal: false,
        };
        count(&mut self.tally.edits);
        self.check_letters(edit, &intent, &[], state)?;
        let is_different = intent.fit(state).is_some_and(|fit| fit.is_different());
        ensure!(
            is_different || has_quoted_blanks,
            "a blank line should leave the quote or stay in it, but it gives {:?}",
            state.screen.text
        );
        let old = item_markers(&edit.before);
        let new = item_markers(state.screen);
        // Any one of them can be the item that's gone.
        let ways = (0..=old.len()).filter_map(|gone| {
            let kept = old.iter().enumerate();
            let kept = kept.filter(|(index, _)| *index != gone);
            let kept: Vec<&str> = kept.map(|(_, (_, marker))| *marker).collect();
            let pairs = new.iter().zip(&kept);
            let pairs: Vec<_> = pairs
                .map(|((start, marker), old)| (*start, *marker, *old))
                .collect();
            let mut numbers = pairs
                .iter()
                .map(|(_, marker, old)| (marker_number(marker), marker_number(old)));
            let is_right = kept.len() == new.len() && numbers.all(|(new, old)| new == old);
            is_right.then_some(pairs)
        });
        let changes = |pairs: &Vec<(usize, &str, &str)>| {
            let changed = pairs.iter().filter(|(_, marker, old)| marker != old);
            changed.count()
        };
        let is_right = match ways.min_by_key(changes) {
            Some(pairs) => keeps_lists_apart(state.screen, &pairs)?,
            None => false,
        };
        ensure!(
            is_right,
            "the markers of the other items should stay {old:?}, but they are {new:?}"
        );
        let plan = intent.plans.first().context("there should be a plan")?;
        Self::check_empty_line(plan, step)
    }

    /// Checks that what's typed next on an empty line is in the quotes and list items that the line
    /// should be in, and no others.
    fn check_empty_line(plan: &Plan, step: &Step<'_>) -> Result<()> {
        let Some(containers) = plan.empty_line() else {
            return Ok(());
        };
        let mut document = step.after.clone();
        let mut viewpoint = Viewpoint::new(&document, step.to, step.mode);
        let outcome = Command::Type("x".into()).run(&mut document, &mut viewpoint)?;
        let cursor = viewpoint.selection().head;
        let typed = Screen::new(&document, cursor.section)?;
        let block = typed.blocks_in(&(cursor.offset..cursor.offset)).next();
        let actual = block.map(|block| kinds(block).1);
        ensure!(
            outcome == Outcome::Done && actual.as_ref() == Some(&containers),
            "a letter typed there should be in {containers:?}, but it's in {actual:?} in \
             {:?}",
            typed.text
        );
        Ok(())
    }

    /// Returns the formatting of what was typed, or of what would be typed in its place, unless the
    /// text around the cursor decides.
    fn check_replacement(
        &mut self,
        edit: &Edit<'_>,
        step: &Step<'_>,
        state: &State<'_>,
    ) -> Result<Option<Formats>> {
        let before = &edit.before;
        let after = state.screen;
        let removed = edit.removed_letters();
        let mut gone = before
            .letters
            .iter()
            .skip(removed.start)
            .take(removed.len());
        let first = gone.find(|letter| !letter.is_space());
        let (formats_around, link) = around(before, edit.removed.start, step.mode)?;
        let formats = first.map(|letter| letter.formats).or(self.next);
        let formats = formats.unwrap_or(formats_around);
        if step.mode == ViewMode::Faded {
            return self.check_source_edit(edit, state, formats_around, formats);
        }
        let link = match before.letters.get(removed.start) {
            Some(first) if !removed.is_empty() => first.link.clone(),
            _ => link,
        };
        match edit.blocks() {
            Touched::Text => {}
            Touched::Source => {
                let is_changed = edit.is_line_break
                    || edit.is_new_block
                    || !edit.typed.is_empty()
                    || !edit.removed_letters().is_empty();
                let with_fences = is_changed
                    .then(|| edit.with_fences())
                    .transpose()?
                    .flatten();
                let edit = with_fences.as_ref().unwrap_or(edit);
                let with_longer_fence = edit.with_longer_fence()?;
                check_source(with_longer_fence.as_ref().unwrap_or(edit), state)?;
                return Ok(Some(formats));
            }
            Touched::Several => {
                check_several(edit, formats, link, step, state)?;
                return Ok(Some(formats));
            }
        }

        count(&mut self.tally.edits);
        let mut intent = edit.intent(formats, link, false, after)?;
        let raw = edit.raw_results()?;
        intent.can_become_literal = raw.iter().any(|raw| {
            let mut pairs = intent.letters.iter().zip(&raw.screen.letters);
            pairs.any(|(intended, actual)| {
                intended.kind == LetterKind::Text && actual.kind == LetterKind::Literal
            })
        });
        if let Some(plan) = intent.plans.first().filter(|_| edit.is_new_block) {
            Self::check_empty_line(plan, step)?;
        }
        let Err(error) = self.check_letters(edit, &intent, &raw, state) else {
            return Ok(Some(formats));
        };
        // Typing the last symbol of some formatting hides its symbols.
        let Some((typed, selection)) =
            state_before_substitution(step.before, step.after)?.filter(|_| !edit.is_blank())
        else {
            return Err(error);
        };
        let typed = Screen::new(&typed, step.from.start().section)?;
        let shown = State {
            screen: &typed,
            cursor: Some(selection.head.offset),
        };
        self.check_letters(edit, &intent, &raw, &shown)
            .context("undoing the formatting should show the symbols")?;
        check_substitution(&intent, &raw, after, step.to.head)?;
        count(&mut self.tally.substitutions);
        Ok(Some(formats))
    }

    /// Checks an edit in faded mode, where the source only changes as typed. The exceptions are
    /// Enter, a space at the end of some formatting, and the symbols of formatting that waited.
    ///
    /// Returns the formatting that waits now.
    fn check_source_edit(
        &mut self,
        edit: &Edit<'_>,
        state: &State<'_>,
        around: Formats,
        formats: Formats,
    ) -> Result<Option<Formats>> {
        count(&mut self.tally.edits);
        let before = &edit.before.text;
        let after = state.screen;
        let is_text = matches!(edit.blocks(), Touched::Text) && !edit.is_literal(self.next);
        let as_typed = replaced(before, &edit.removed, edit.typed);
        if is_text && !edit.is_blank() {
            if after.text != as_typed {
                edit.check_formatted(state, formats)?;
                return Ok(Some(formats));
            }
            edit.check_unformatted(after, around, formats)?;
        }
        let mut places = edit.places_for_space();
        places.retain(|_| is_text && edit.is_blank());
        let is_there =
            |place: &&usize| after.text == replaced(before, &(**place..**place), edit.typed);
        let place = places.iter().find(is_there).or(places.first()).copied();
        let (range, text) = if let Some(place) = place {
            (place..place, edit.typed.into())
        } else if edit.is_new_block {
            continued_line(&edit.before, edit.removed.start, edit.typed)
        } else {
            (edit.removed.clone(), edit.typed.into())
        };
        let plain = replaced(before, &range, &text);
        ensure!(
            after.text == plain,
            "it should give {plain:?} but it gives {:?}",
            after.text
        );
        ensure_cursor(state.cursor, range.start.saturating_add(text.len()))?;
        let next = self.next.filter(|_| edit.removed.is_empty());
        Ok(next.or(place.map(|_| around)))
    }

    /// Checks that the letters on screen are the intended ones, with the intended formatting if
    /// there is any way to write it.
    fn check_letters(
        &mut self,
        edit: &Edit<'_>,
        intent: &Intent,
        raw: &[Raw],
        state: &State<'_>,
    ) -> Result<()> {
        let after = state.screen;
        let is_raw = raw.iter().any(|raw| raw.screen.text == after.text);
        let miss_of = |screen: &Screen| intent.miss(screen);
        let better = |miss| {
            search::find_better(
                &edit.before,
                after,
                &intent.letters,
                &intent.near,
                miss,
                miss_of,
            )
        };
        let Some(fit) = intent.fit(state) else {
            if is_raw && edit.makes_indented_code(after) {
                let mut raw = raw.iter().filter(|raw| raw.screen.text == after.text);
                ensure!(
                    raw.any(|raw| state.cursor.is_none_or(|cursor| cursor == raw.cursor)),
                    "the cursor should be after what was typed, but it's at {:?} in {:?}",
                    state.cursor,
                    after.text
                );
                count(&mut self.tally.reinterpreted);
                return Ok(());
            }
            let better = better(None)?;
            bail!(
                "{}\n\nand this is better: {better:?}",
                intent.difference(after)
            );
        };
        if fit.is_different() {
            let raw = raw.iter().find(|raw| intent.miss(&raw.screen).is_some());
            let without = raw.map(|raw| raw.screen.text.clone());
            if let Some(without) = without.map_or_else(|| better(None), |raw| Ok(Some(raw)))? {
                bail!("it doesn't need a blank line, because {without:?} is right");
            }
            intent.check_blank_lines(&fit, after, false)?;
        }
        if let Some(cursor) = state.cursor {
            check_cursor(&fit, cursor, after)?;
        }
        intent.check_formatting(edit, &fit, after)?;
        match fit.miss {
            Miss::Nothing | Miss::Space => {}
            Miss::Punctuation => count(&mut self.tally.punctuation),
            Miss::Typed => count(&mut self.tally.unformatted),
            Miss::Letters => count(&mut self.tally.others),
        }
        if !is_raw {
            count(&mut self.tally.rewritten);
            edit.check_backslashes(intent, &fit, after)?;
            edit.check_space_codes(intent, &fit, after)?;
        }
        Ok(())
    }
}

/// Checks that the source is the same as before, except in the blocks that an edit touches. Blank
/// lines beside those don't count.
///
/// What's below can get other indentation if it's now in another list item or footnote, and so can
/// the first block, which could end up in the item above it.
fn check_rest_of_source(before: &Screen, edited: &Range<usize>, after: &Screen) -> Result<()> {
    let blocks = before.faded.blocks();
    let is_shown = |block: &ViewBlock| block.kind != BlockKind::Blank;
    let is_above = |block: &ViewBlock, start: usize| {
        // Only a cell ends where a selection starts, and that one is part of the edit.
        let is_touched = !edited.is_empty() && block.source.end == edited.start;
        is_shown(block) && block.source.end <= start && block.source.start < start && !is_touched
    };
    let is_below = |block: &ViewBlock, end: usize| {
        is_shown(block) && end <= block.source.start && end < block.source.end
    };
    let touched: Vec<&ViewBlock> = before.blocks_in(edited).collect();
    let mut first = touched.first().map_or(0, |first| first.source.start);
    let mut last = touched.last().map_or(0, |last| last.source.end);
    // The line under a table's headings goes with the rest of it.
    let whole = touched.last().and_then(|last| before.whole_block(last));
    if let Some((source, text)) = whole
        && edited.start <= text.start
        && text.end <= edited.end
    {
        last = last.max(source.end);
    }
    // Text on an empty line can go on in the lines beside it, and so can what's left when a line
    // break next to one goes.
    let is_empty =
        |block: &&ViewBlock| !is_shown(block) || before.content_at(block.source.end).is_empty();
    if touched.first().is_some_and(is_empty) {
        let above = blocks.iter().rfind(|block| block.source.end < first);
        first = above.map_or(first, |above| above.source.start);
    }
    if touched.last().is_some_and(is_empty) {
        let below = blocks.iter().find(|block| last < block.source.start);
        last = below.map_or(last, |below| below.source.end);
    }
    let above = blocks.iter().rfind(|block| is_above(block, first));
    let above = above.map_or(0, |above| above.source.end);
    let source = before.text.get(..above).unwrap_or("");
    ensure!(
        after.text.starts_with(source),
        "the source should still start with {source:?}, but it gives {:?}",
        after.text
    );
    let below: Vec<&ViewBlock> = blocks
        .iter()
        .filter(|block| is_below(block, last))
        .collect();
    let start = below
        .first()
        .map_or(before.text.len(), |below| below.source.start);
    let source = before.text.get(start..).unwrap_or("");
    if after.text.ends_with(source) {
        return Ok(());
    }
    let others = after.faded.blocks().iter().filter(|block| is_shown(block));
    let others: Vec<&ViewBlock> = others.collect();
    let count = below.len();
    let pairs = below.iter().rev().zip(others.iter().rev()).zip(1..);
    // The marker of an item can go with what's selected.
    let loses_marker = |block: &ViewBlock| {
        let mut starts = block.containers.iter().map(|item| item.source.start);
        starts.any(|start| first < start && start < last)
    };
    // The list right below an item can move along with it.
    let is_inside = |block: &&&ViewBlock| !block.containers.is_empty();
    let last_edited = others.iter().rev().nth(count);
    let is_in_item = touched
        .iter()
        .chain(last_edited)
        .any(|block| is_inside(&block));
    let nested = below.iter().take_while(is_inside).filter(|_| is_in_item);
    let far = count.saturating_sub(nested.count());
    let is_same = |((old, new), index): ((&&ViewBlock, &&ViewBlock), usize)| {
        let is_moved = index == count || index > far || loses_marker(old);
        is_same_source(before, old, after, new, is_moved)
    };
    let marker = |screen: &Screen, block: &ViewBlock| {
        let markers = item_markers(screen).into_iter();
        let mut markers = markers.map(|(start, marker)| (start, marker.to_string()));
        markers.find(|(start, _)| block.source.contains(start))
    };
    let markers = pairs.clone().filter_map(|((old, new), _)| {
        let is_outwards = new.containers.len() < old.containers.len();
        let markers = marker(before, old).zip(marker(after, new));
        let ((_, old), (start, new)) = markers.filter(|_| is_outwards)?;
        Some((start, new, old))
    });
    let markers: Vec<_> = markers.collect();
    let markers = markers.iter();
    let markers: Vec<_> = markers
        .map(|(start, new, old)| (*start, new.as_str(), old.as_str()))
        .collect();
    ensure!(
        keeps_lists_apart(after, &markers)?,
        "the markers of the lists below should stay, but it gives {:?}",
        after.text
    );
    let is_moved = |((old, new), index): ((&&ViewBlock, &&ViewBlock), usize)| {
        index == count && !is_same_source(before, old, after, new, false)
            || place(before, old) != place(after, new)
    };
    ensure!(
        others.len() >= count && pairs.clone().any(is_moved) && pairs.into_iter().all(is_same),
        "the source should still end with {source:?}, but it gives {:?}",
        after.text
    );
    Ok(())
}

/// Whether a block has the same source as before. If it's moved, its indentation can differ, code
/// that had only that can get fences, and a line can need a backslash to stay text.
fn is_same_source(
    before: &Screen,
    old: &ViewBlock,
    after: &Screen,
    new: &ViewBlock,
    is_moved: bool,
) -> bool {
    let (source, new_source) = (
        before.text.get(old.source.clone()).unwrap_or(""),
        after.text.get(new.source.clone()).unwrap_or(""),
    );
    let without_symbols = |source: &str| -> Vec<String> {
        let source = format!("{source}\n");
        let lines = source.split_inclusive('\n');
        let lines = lines.map(|line| {
            let line = line.trim_start_matches([' ', '\t', '>']);
            line.replace('\\', "")
        });
        lines.collect()
    };
    let shown = |screen: &Screen, block: &ViewBlock| {
        let mut blocks = screen.view.blocks().iter();
        let shown = blocks.find(|shown| shown.source == block.source)?;
        let has_fence = indented_lead(screen, shown).is_none();
        Some((has_fence, shown.kind.clone(), shown.text.clone()))
    };
    let shows_same = || {
        let (old, new) = shown(before, old).zip(shown(after, new))?;
        Some(old.2 == new.2)
    };
    let is_text = !matches!(old.kind, BlockKind::Code { .. } | BlockKind::Source);
    let gets_fences = || {
        let (old, new) = shown(before, old).zip(shown(after, new))?;
        Some(!old.0 && new.0 && (old.1, old.2) == (new.1, new.2))
    };
    let (lines, mut new_lines) = (without_symbols(source), without_symbols(new_source));
    // A list that moves out can need another marker.
    let is_outwards = new.containers.len() < old.containers.len();
    if let Some((line, new_line)) = lines.first().zip(new_lines.first_mut())
        && is_outwards
    {
        let marker = |line: &str| line.split(' ').next().unwrap_or("").to_string();
        let (marker, new_marker) = (marker(line), marker(new_line));
        if marker_number(&marker) == marker_number(&new_marker) && marker != new_marker {
            *new_line = new_line.replacen(&new_marker, &marker, 1);
        }
    }
    // Code in a list item or footnote can end with that instead of a fence.
    let gets_closing_fence = || {
        let lines: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
        let new_lines: Vec<&str> = new_lines.iter().map(|line| line.trim_end()).collect();
        let rest = new_lines.strip_prefix(lines.as_slice())?;
        let is_fence = |line: &str| line.starts_with("```") || line.starts_with("~~~");
        let is_code = matches!(new.kind, BlockKind::Code { .. });
        Some(is_code && matches!(rest, [fence] if is_fence(fence)))
    };
    let backslashes = |source: &str| source.matches('\\').count();
    source == new_source
        || is_moved
            && backslashes(source) <= backslashes(new_source)
            && (lines == new_lines && (is_text || shows_same() == Some(true))
                || gets_fences() == Some(true)
                || gets_closing_fence() == Some(true))
}

/// How many containers a block is in, and how far its lines have to be indented for those.
fn place(screen: &Screen, block: &ViewBlock) -> (usize, usize) {
    let indentation = screen::indentation(&screen.text, block);
    (block.containers.len(), indentation)
}

/// What Backspace or Delete is about to remove.
enum Beside {
    /// A letter, or the line break between two blocks. Empty if there is nothing to delete.
    Letter(Range<usize>),
    /// A blank line next to a block that text can't join.
    BlankLine(Blank),
    /// Nothing, because the text leaves the heading, list item, quote or footnote that it starts.
    Block(Box<Plan>),
}

/// The index of a blank line in the faded view, and its source with one line break.
struct Blank {
    block: usize,
    source: Range<usize>,
}

/// The kinds of blocks an edit touches.
enum Touched {
    Text,
    /// One block of code, frontmatter or raw source.
    Source,
    /// Blocks that can't be joined, or a line that can't have text of its own.
    Several,
}

/// The number and symbol of each list item, as they are in the source.
fn item_markers(screen: &Screen) -> Vec<(usize, &str)> {
    let blocks = screen.view.blocks().iter();
    let containers = blocks.flat_map(|block| &block.containers);
    let items = containers.filter(|container| matches!(container.kind, ContainerKind::Item { .. }));
    let starts: BTreeSet<usize> = items.map(|item| item.source.start).collect();
    let markers = starts.into_iter().filter_map(|start| {
        let marker = screen.text.get(start..)?.split([' ', '\t', '\r', '\n']);
        Some((start, marker.into_iter().next()?))
    });
    markers.collect()
}

fn marker_number(marker: &str) -> &str {
    marker.trim_end_matches(['.', ')', '-', '*', '+'])
}

/// Whether each marker that's another one now has to be, because a list would join the one below it
/// with the old markers. `markers` has the place of each, what it is and what it was.
fn keeps_lists_apart(after: &Screen, markers: &[(usize, &str, &str)]) -> Result<bool> {
    let changed = markers.iter().filter(|(_, marker, old)| marker != old);
    let with_old = changed.fold(after.text.clone(), |text, (start, marker, old)| {
        replaced(&text, &(*start..start.saturating_add(marker.len())), old)
    });
    let numbers = lines::first_numbers(&Screen::of_text(&with_old)?);
    Ok(with_old == after.text || numbers != lines::first_numbers(after))
}

/// Checks that a blank line goes, or that it stays if the blocks beside it need it.
fn check_blank_line(edit: &Edit<'_>, blank: &Blank, state: &State<'_>) -> Result<()> {
    let before = &edit.before;
    let after = state.screen;
    let without = Screen::of_text(&replaced(&before.text, &blank.source, ""))?;
    let blocks = |screen: &Screen, skipped: Option<usize>| -> Vec<_> {
        let blocks = screen.faded.blocks().iter().enumerate();
        let blocks = blocks.filter(|(index, _)| Some(*index) != skipped);
        blocks.map(|(_, block)| described(block)).collect()
    };
    let is_needed = blocks(before, Some(blank.block)) != blocks(&without, None);
    let intended = if is_needed { before } else { &without };
    ensure!(
        blocks(after, None) == blocks(intended, None),
        "it should give {:?}, but it gives {:?}",
        intended.text,
        after.text
    );
    let index = before.index_at(edit.selected.start);
    let letters = before.letters.iter().take(index);
    let is_gone = |letter: &&Letter| !is_needed && blank.source.contains(&letter.source.start);
    let index = index.saturating_sub(letters.filter(is_gone).count());
    let cursor = state.cursor.map(|cursor| after.index_at(cursor));
    ensure!(
        cursor.is_none_or(|cursor| cursor == index),
        "the cursor should be after {index} letters, but it's after {cursor:?}"
    );
    Ok(())
}

/// Checks that no code that an edit changes goes on over a line break. Older code can.
fn check_code_lines(before: &Screen, after: &Screen) -> Result<()> {
    let long_code = |screen: &Screen| -> Vec<String> {
        let letters = screen.letters.iter().filter(|letter| !letter.is_hidden);
        let letters: Vec<&Letter> = letters.collect();
        let code = letters.chunk_by(|first, second| first.is_code() == second.is_code());
        let code = code.filter(|code| code.iter().any(|letter| letter.is_code()));
        let code = code.map(|code| code.iter().map(|letter| letter.shown.as_str()).collect());
        code.filter(|code: &String| code.contains('\n')).collect()
    };
    let mut before = long_code(before).into_iter();
    ensure!(
        long_code(after)
            .iter()
            .all(|code| before.any(|other| other == *code)),
        "code shouldn't go on over a line break, but it does in {:?}",
        after.text
    );
    Ok(())
}

/// Checks that a line break in a quote, list item or footnote gives the new line the quote marks and
/// the indentation that keep it there.
fn check_line_symbols(edit: &Edit<'_>, state: &State<'_>) -> Result<()> {
    let block = edit.before.blocks_in(&edit.selected).next();
    let block = block.filter(|block| edit.is_line_break && !edit.is_new_block && can_join(block));
    let Some((block, cursor)) = block.zip(state.cursor) else {
        return Ok(());
    };
    let line = state.screen.text.get(..cursor).unwrap_or("");
    let line = line.rsplit(['\n', '\r']).next().unwrap_or("");
    let containers = block.containers.iter();
    let quotes = containers.filter(|container| container.kind == ContainerKind::Quote);
    ensure!(
        line.matches('>').count() >= quotes.count()
            && screen::width(line) >= screen::indentation(&edit.before.text, block),
        "the new line should start with the symbols of what it's in, but it gives {:?}",
        state.screen.text
    );
    Ok(())
}

/// Checks that code with only indentation is as it was, because code that an edit changes gets
/// fences. A tab or some spaces can still turn text into such code.
fn check_fences(edit: &Edit<'_>, after: &Screen) -> Result<()> {
    let indented = |screen: &Screen| -> Vec<String> {
        let blocks = screen.view.blocks().iter();
        let blocks = blocks.filter(|block| indented_lead(screen, block).is_some());
        blocks.map(|block| block.text.clone()).collect()
    };
    let mut before = indented(&edit.before).into_iter();
    let is_old = indented(after)
        .iter()
        .all(|code| before.any(|other| other == *code));
    ensure!(
        is_old || edit.makes_indented_code(after),
        "code that changes should have fences, but it gives {:?}",
        after.text
    );
    Ok(())
}

/// The symbols before the first line of some code that has no fences, without the indentation that
/// makes it code.
fn indented_lead<'a>(screen: &'a Screen, block: &ViewBlock) -> Option<&'a str> {
    let is_code = matches!(block.kind, BlockKind::Code { .. });
    let first = block.runs.first().filter(|_| is_code)?;
    let lead = screen.text.get(block.source.start..first.source.start)?;
    // In a list item, a tab can be some of the item's indentation and some of the code's.
    let up_to_tab = Some(lead.trim_end_matches(' ')).filter(|lead| lead.ends_with('\t'));
    let lead = lead.strip_suffix('\t').or(lead.strip_suffix("    "));
    let lead = lead.or(up_to_tab);
    lead.filter(|lead| !lead.contains(['\n', '\r']))
}

/// Checks an edit in code, frontmatter or raw source, which changes only what's selected. What's
/// typed there is source, and can end the block.
fn check_source(edit: &Edit<'_>, state: &State<'_>) -> Result<()> {
    let before = &edit.before;
    let after = state.screen;
    let content = before.content_at(edit.removed.end);
    // The indentation before the first selected letter doesn't show.
    let mut letters = before.letters.iter();
    let first = letters.find(|letter| letter.source.end > edit.removed.start);
    let first = first.filter(|_| !edit.removed.is_empty());
    let start = first.map_or(0, |first| first.source.start);
    let start = edit.removed.start.max(start.min(edit.removed.end));
    let start = start.clamp(content.start, content.end);
    let removed = start..edit.removed.end.clamp(start, content.end);
    let shown = |letters: &mut dyn Iterator<Item = &Letter>| -> String {
        let letters = letters.map(|letter| letter.shown.as_str());
        letters.filter(|shown| *shown != "\n").collect()
    };
    // Not so if a symbol such as a closing fence shows.
    let has_typed = |after: &Screen, typed: &str| {
        let index = before.index_at(edit.removed.start);
        let above = shown(&mut before.letters.iter().take(index));
        let below = shown(&mut before.letters.iter().skip(index));
        shown(&mut after.letters.iter())
            == [&above, typed.trim_end_matches(['\r', '\n']), &below].concat()
    };
    // Where several places look the same, what's typed has to go where it stays in the block.
    let keeps_block = |place: &usize| {
        let place = *place..*place;
        let typed = Screen::of_text(&replaced(&before.text, &place, "x"));
        let block_start = |screen: &Screen| {
            let block = screen.blocks_in(&place).next()?;
            Some(block.source.start)
        };
        typed.is_ok_and(|typed| {
            before.kinds().eq(typed.kinds())
                && has_typed(&typed, "x")
                && block_start(before) == block_start(&typed)
        }) || edit.continues_code(place.start)
    };
    let is_right = |removed: Range<usize>| {
        // A new line needs the symbols and the indentation that the one before it has.
        let line = before.text.get(..removed.start).unwrap_or("");
        let line = line.rsplit(['\n', '\r']).next().unwrap_or("");
        let is_lead =
            |character: &char| ">-+*.) \t".contains(*character) || character.is_ascii_digit();
        let is_prefix = |character: char| matches!(character, '>' | ' ' | '\t');
        let lead: String = line
            .chars()
            .take_while(is_lead)
            .map(|character| if is_prefix(character) { character } else { ' ' })
            .collect();
        let prefixes = lead
            .char_indices()
            .map(|(start, _)| start)
            .chain([lead.len()]);
        let results = prefixes
            .filter(|end| *end == 0 || edit.is_line_break)
            .map(|end| {
                let typed = [edit.typed, lead.get(..end).unwrap_or("")].concat();
                let text = replaced(&before.text, &removed, &typed);
                (text, removed.start.saturating_add(typed.len()))
            });
        let results: Vec<(String, usize)> = results.collect();
        let continues = |(text, place): &&(String, usize)| {
            edit.is_line_break && continues_block(before, &removed, text, *place)
        };
        // Spaces that don't show can be different.
        let is_result = |(text, place): &(String, usize)| {
            after.text == *text && state.cursor.is_none_or(|cursor| cursor == *place)
                || Screen::of_text(text).is_ok_and(|other| {
                    let cursor = state.cursor.unwrap_or(*place);
                    looks_same(&other, after) && other.index_at(*place) == after.index_at(cursor)
                })
        };
        match results.iter().filter(continues).count() {
            0 => results.first().is_some_and(is_result),
            _ => results.iter().filter(continues).any(is_result),
        }
    };
    // What's left of raw source can be a symbol by itself, and a backslash keeps it on screen.
    let shows_rest = |text: &str| -> Result<bool> {
        let below = |screen: &Screen, place: usize| {
            shown(&mut screen.letters.iter().skip(screen.index_at(place)))
        };
        Ok(below(&Screen::of_text(text)?, removed.start) == below(before, removed.end))
    };
    let mut touched = before.blocks_in(&removed);
    let is_raw = touched.any(|block| block.kind == BlockKind::Source);
    if is_raw && !removed.is_empty() && edit.typed.is_empty() {
        let escaped = replaced(&before.text, &removed, "\\");
        if !shows_rest(&replaced(&before.text, &removed, ""))? && shows_rest(&escaped)? {
            ensure!(
                after.text == escaped,
                "it should leave the text that isn't selected, but it gives {:?}",
                after.text
            );
            return ensure_cursor(state.cursor, removed.start);
        }
    }
    let is_right = if removed.is_empty() {
        let places = edit.places();
        let best: Vec<usize> = places.iter().copied().filter(keeps_block).collect();
        // A space on an empty line that isn't indented enough for the code doesn't show.
        let shows_typed = |place: &usize| {
            let typed = Screen::of_text(&replaced(&before.text, &(*place..*place), edit.typed));
            typed.is_ok_and(|typed| has_typed(&typed, edit.typed))
        };
        let is_lost = edit.typed.trim().is_empty() && !best.iter().any(shows_typed);
        if (best.is_empty() || is_lost) && !edit.typed.is_empty() {
            // Code with no line for the text to go on gets one, and an empty line in the middle can
            // have less indentation than code needs.
            let is_lead = |text: &str| {
                let text = text.strip_prefix('\r').unwrap_or(text);
                let text = text.strip_prefix('\n').unwrap_or(text);
                text.chars()
                    .all(|character| matches!(character, ' ' | '\t' | '>'))
            };
            let has_line = |place: &usize| {
                let (above, below) = before.text.split_at_checked(*place).unwrap_or_default();
                let new = after.text.strip_prefix(above);
                let new = new.and_then(|new| new.strip_suffix(below));
                let end = state
                    .cursor
                    .and_then(|cursor| cursor.checked_sub(place.to_owned()));
                let typed = new
                    .zip(end)
                    .and_then(|(new, end)| new.split_at_checked(end));
                typed.is_some_and(|(lead, tail)| {
                    let lead = lead.strip_suffix(edit.typed);
                    lead.is_some_and(is_lead) && is_lead(tail)
                }) && has_typed(after, edit.typed)
                    && before.kinds().eq(after.kinds())
            };
            places.iter().any(|place| {
                // The symbols of a line that shows as it is can be hidden once there is text.
                let is_line = before
                    .blocks_in(&(*place..*place))
                    .any(|block| block.kind == BlockKind::Source);
                has_line(place)
                    || is_right(*place..*place) && (is_line || has_typed(after, edit.typed))
            })
        } else {
            let places = if best.is_empty() { places } else { best };
            places.iter().any(|place| is_right(*place..*place))
        }
    } else {
        // The symbols and the indentation that start the next line go with a line break.
        let gone = before.text.get(removed.clone()).unwrap_or("");
        let mut runs = before.faded.blocks().iter().flat_map(|block| &block.runs);
        let symbols =
            runs.find(|run| run.kind == RunKind::Symbol && run.source.start == removed.end);
        let symbols = symbols.filter(|_| gone.ends_with(['\n', '\r']));
        let symbols = symbols.and_then(|run| before.text.get(run.source.clone()));
        let symbols = symbols.unwrap_or("");
        let rest = symbols.trim_start_matches(['>', ' ', '\t']);
        let lead = symbols.len().saturating_sub(rest.len());
        is_right(removed.start..removed.end.saturating_add(lead))
    };
    ensure!(
        is_right,
        "it should only change the letters, but it gives {:?} with the cursor at {:?}",
        after.text,
        state.cursor
    );
    Ok(())
}

/// Checks an edit of several blocks when some of them can't be joined, or of a line that can't
/// have text of its own.
///
/// The letters that aren't selected have to stay in order, with what was typed between them. A
/// block that text can't join stays what it was unless all of it is selected.
fn check_several(
    edit: &Edit<'_>,
    formats: Formats,
    link: Option<(usize, Link)>,
    step: &Step<'_>,
    state: &State<'_>,
) -> Result<()> {
    let before = &edit.before;
    let after = state.screen;
    let mut touched = before.blocks_in(&edit.removed);
    if touched.any(|block| block.kind == BlockKind::Source && !edit.is_whole(block)) {
        return check_rest_of_raw(edit, state);
    }
    let is_source = before
        .blocks_in(&edit.removed)
        .next()
        .is_some_and(|block| has_own_text(block) && !edit.is_whole(block));
    let intent = edit.intent(formats, link, is_source, after)?;
    let fit = intent.fit(state);
    let can_search = |fit: &Fit| search::can_write(&fit.letters, &fit.near);
    let fit = fit.filter(|fit| fit.miss <= Miss::Typed || can_search(fit));
    let Some(fit) = fit else {
        bail!("{}", intent.difference(after));
    };
    intent.check_formatting(edit, &fit, after)?;
    if let Some(plan) = intent.plans.first().filter(|_| edit.is_new_block) {
        Checker::check_empty_line(plan, step)?;
    }
    intent.check_blank_lines(&fit, after, true)?;
    state
        .cursor
        .map_or(Ok(()), |cursor| check_cursor(&fit, cursor, after))
}

/// Checks an edit that takes part of some raw source. What's left of that can turn into anything,
/// so only its characters count. What's left of the other blocks has to stay as it is.
///
/// If the selection starts or ends on a blank line, what's left can join the text beyond it, as any
/// text there does.
fn check_rest_of_raw(edit: &Edit<'_>, state: &State<'_>) -> Result<()> {
    let apart = check_rest_of_raw_joined(edit, state, [false, false]);
    let ways = [[true, false], [false, true], [true, true]];
    let joins = |joined| check_rest_of_raw_joined(edit, state, joined).is_ok();
    if apart.is_err() && ways.into_iter().any(joins) {
        return Ok(());
    }
    apart
}

/// `joined` says whether the text above and below the blank lines at the ends counts as touched.
fn check_rest_of_raw_joined(edit: &Edit<'_>, state: &State<'_>, joined: [bool; 2]) -> Result<()> {
    let (before, after) = (&edit.before, state.screen);
    let wrong = |what: &str| {
        format!(
            "it should leave only the text that isn't selected, but {what} in {:?}",
            after.text
        )
    };
    let mut touched: Vec<&ViewBlock> = before.blocks_in(&edit.removed).collect();
    let (old, new) = (before.faded.blocks(), after.faded.blocks());
    let [joins_above, joins_below] = joined;
    let ends = touched.first().zip(touched.last());
    let (first, last) = ends.context("the edit is in no block")?;
    let is_blank = |block: &ViewBlock| block.kind == BlockKind::Blank;
    let is_text = |block: &&ViewBlock| !is_blank(block) && can_join(block);
    let above = old
        .iter()
        .rfind(|above| above.source.end < first.source.start);
    let above = above.filter(|above| is_blank(first) && is_text(above));
    let below = old
        .iter()
        .find(|below| last.source.end < below.source.start);
    let below = below.filter(|below| is_blank(last) && is_text(below));
    if joins_above {
        touched.insert(0, above.context("no text is above")?);
    }
    if joins_below {
        touched.push(below.context("no text is below")?);
    }
    let ends = touched.first().zip(touched.last());
    let (first, last) = ends.context("the edit is in no block")?;
    let is_above = |block: &&ViewBlock| block.source.end <= first.source.start && block != first;
    let above = old.iter().take_while(is_above).count();
    let below = old
        .len()
        .saturating_sub(above.saturating_add(touched.len()));
    let end = new.len().checked_sub(below).filter(|end| *end > above);
    let end = end.with_context(|| wrong("other blocks are gone"))?;
    let is_same = |(old, new): (&ViewBlock, &ViewBlock)| {
        is_alike(old, new) && looks(before, &old.source).eq(looks(after, &new.source))
    };
    ensure!(
        old.iter().zip(new).take(above).all(is_same)
            && old
                .iter()
                .rev()
                .zip(new.iter().rev())
                .take(below)
                .all(is_same),
        wrong("other blocks are different")
    );

    // A blank line can be what keeps the text apart from the block below.
    let is_added =
        |block: &&ViewBlock| block.kind == BlockKind::Blank && last.kind != BlockKind::Blank;
    let middle = new.get(above..end).unwrap_or(&[]);
    let added = middle.iter().rev().take_while(is_added).count();
    let middle = middle.get(..middle.len().saturating_sub(added));
    let middle = middle.unwrap_or(&[]);
    let (Some(start), Some(stop)) = (middle.first(), middle.last()) else {
        bail!(wrong("the blocks are gone"));
    };
    let is_raw = |block: &ViewBlock| block.kind == BlockKind::Source;
    let head = first.source.start..edit.removed.start;
    let tail = edit.removed.end..last.source.end;
    let kept: Vec<_> = looks(before, &head).filter(|_| !is_raw(first)).collect();
    let rest: Vec<_> = looks(before, &tail).filter(|_| !is_raw(last)).collect();
    let letters = after.letters.iter().filter(|letter| {
        let is_in =
            start.source.start <= letter.source.start && letter.source.end <= stop.source.end;
        is_in && !letter.is_hidden
    });
    let letters: Vec<&Letter> = letters.collect();
    let split = letters.split_at_checked(kept.len());
    let split = split.and_then(|(head, letters)| {
        let middle = letters.len().checked_sub(rest.len())?;
        let (letters, tail) = letters.split_at_checked(middle)?;
        let is_same = |(letter, kept): (&&Letter, &Look<'_>)| look(letter) == *kept;
        // Markdown can't format a space at the end of some formatting.
        let is_space = |(letter, kept): &(&&Letter, &Look<'_>)| {
            letter.is_space() && letter.shown == kept.0 && look(letter).2 == kept.2
        };
        let mut above = head.iter().zip(&kept).rev().skip_while(is_space);
        let mut below = tail.iter().zip(&rest).skip_while(is_space);
        (above.all(is_same) && below.all(is_same)).then_some((letters, tail))
    });
    let (letters, tail_after) = split.with_context(|| wrong("the text beside it is different"))?;
    // Text can join what's left of the source, if that's text too now.
    let is_joined = is_raw(first) && middle.len() == 1 && stop.kind == BlockKind::Paragraph;
    let is_right = (kept.is_empty() || is_alike(first, start))
        && (rest.is_empty() || is_alike(last, stop) || is_joined);
    ensure!(is_right, wrong("the block beside it is different"));

    // How far a line is indented depends on the block it's in.
    let plain = |text: &str| -> String {
        let lines = text.lines().map(str::trim);
        let lines: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
        lines.join("\n")
    };
    let raw = |block: &ViewBlock, range: &Range<usize>| {
        let raw = before.text.get(range.clone()).filter(|_| is_raw(block));
        raw.unwrap_or("").to_string()
    };
    let is_code = |block: &ViewBlock| matches!(block.kind, BlockKind::Code { .. });
    let joins_code = middle.len() == 1
        && is_code(start)
        && (is_code(first) && !plain(&raw(last, &tail)).is_empty()
            || is_code(last) && !plain(&raw(first, &head)).is_empty());
    ensure!(!joins_code, wrong("the source became part of the code"));
    let above_cursor = [&raw(first, &head), edit.typed].concat();
    let wanted = [above_cursor.as_str(), &raw(last, &tail)].concat();
    let wanted_lines = plain(&wanted);
    let from = letters
        .first()
        .map_or(stop.source.end, |letter| letter.source.start);
    let from = if is_raw(first) {
        start.source.start
    } else {
        from
    };
    let to = tail_after.first().map_or_else(
        || after.content_at(stop.source.end).end,
        |letter| letter.source.start,
    );
    let holds = |range: Range<usize>, wanted: &str| {
        let wanted = plain(wanted);
        let text = plain(after.text.get(range.clone()).unwrap_or(""));
        let inside = letters
            .iter()
            .filter(|letter| range.contains(&letter.source.start));
        let shown: String = inside.map(|letter| letter.shown.as_str()).collect();
        is_escaped(&text, &wanted) || plain(&shown) == wanted
    };
    ensure!(holds(from..to, &wanted), wrong("some of it is different"));
    // What's left can have the symbols of a heading or a list by itself, but not get new ones.
    let is_left = |block: &ViewBlock| {
        let source = after.text.get(block.source.clone()).unwrap_or("");
        let is_plain = matches!(
            block.kind,
            BlockKind::Paragraph | BlockKind::Blank | BlockKind::Source
        );
        is_plain && block.containers.is_empty()
            || is_in_table(block) && (is_in_table(first) || is_in_table(last))
            || is_alike(block, first)
            || is_alike(block, last)
            || wanted_lines.contains(&plain(source))
    };
    ensure!(
        middle.iter().all(is_left),
        wrong("what's left has new symbols")
    );
    let is_right = state
        .cursor
        .is_none_or(|cursor| holds(from.min(cursor)..cursor, &above_cursor));
    ensure!(is_right, wrong("the cursor is in the wrong place"));
    Ok(())
}

/// Whether some markdown is a text with backslashes that keep its characters from being symbols.
fn is_escaped(markdown: &str, text: &str) -> bool {
    let mut markdown = markdown.chars().peekable();
    let is_right = text.chars().all(|character| {
        let mut next = markdown.next();
        while next != Some(character) && next == Some('\\') {
            next = markdown.next_if(char::is_ascii_punctuation);
        }
        next == Some(character)
    });
    is_right && markdown.next().is_none()
}

/// What a letter shows, with its formatting and link.
type Look<'a> = (&'a str, Formats, Option<&'a Link>);

/// The letters in a range of the source that show, as they look.
fn looks<'a>(
    screen: &'a Screen,
    source: &Range<usize>,
) -> impl Iterator<Item = Look<'a>> + use<'a> {
    let source = source.clone();
    let letters = screen.letters.iter();
    let letters = letters.filter(move |letter| {
        let is_in = source.start <= letter.source.start && letter.source.end <= source.end;
        is_in && !letter.is_hidden
    });
    letters.map(look)
}

fn look(letter: &Letter) -> Look<'_> {
    let link = letter.link.as_ref().map(|(_, link)| link);
    (&letter.shown, letter.formats, link)
}

/// Whether two blocks are the same but for the numbers of list items and table rows.
fn is_alike(first: &ViewBlock, second: &ViewBlock) -> bool {
    let without_numbers = |block: &ViewBlock| {
        let (mut kind, mut containers) = kinds(block);
        if let BlockKind::TableCell { row, .. } = &mut kind {
            *row = 0;
        }
        for container in &mut containers {
            if let ContainerKind::Item { number, .. } = container {
                *number = number.map(|_| 0);
            }
        }
        (kind, containers)
    };
    without_numbers(first) == without_numbers(second)
}

fn check_cursor(fit: &Fit, cursor: usize, after: &Screen) -> Result<()> {
    let index = after.index_at(cursor);
    let between = index.min(fit.near.end)..index.max(fit.near.end);
    let between = after.letters.get(between).unwrap_or(&[]);
    ensure!(
        between.iter().all(|letter| letter.is_hidden),
        "the cursor should be after {} letters, but it's after {index}, at {cursor} in {:?}",
        fit.near.end,
        after.text
    );
    Ok(())
}

fn looks_same(first: &Screen, second: &Screen) -> bool {
    let look = |letter: &Letter| (letter.shown.clone(), letter.formats, letter.kind);
    let letters = first.letters.iter().map(look);
    first.kinds().eq(second.kinds()) && letters.eq(second.letters.iter().map(look))
}

/// Whether text typed at a place after an edit is in the block that the edit is in.
fn continues_block(before: &Screen, removed: &Range<usize>, after: &str, place: usize) -> bool {
    let typed = Screen::of_text(&replaced(after, &(place..place), "x"));
    let blocks = before.faded.blocks().iter();
    let count = blocks
        .take_while(|block| block.source.end < removed.start)
        .count();
    typed.is_ok_and(|typed| {
        let blocks = typed.faded.blocks();
        let index = blocks
            .iter()
            .take_while(|block| block.source.end < place)
            .count();
        let block = |screen: &Screen, index| screen.faded.blocks().get(index).map(kinds);
        index >= count && block(before, count) == block(&typed, index)
    })
}

/// What Enter puts where in faded mode. The new line starts with the quote marks and the marker of
/// a list item that the one before it has. If there is nothing else on that one, it loses the last.
fn continued_line(before: &Screen, offset: usize, line_ending: &str) -> (Range<usize>, String) {
    let nothing = (offset..offset, line_ending.to_string());
    let (above, below) = before.text.split_at_checked(offset).unwrap_or_default();
    let start = above
        .rfind(['\n', '\r'])
        .map_or(0, |end| end.saturating_add(1));
    let end = offset.saturating_add(below.find(['\n', '\r']).unwrap_or(below.len()));
    let Some(block) = before.blocks_in(&(offset..offset)).next() else {
        return nothing;
    };
    let mut rest = before.text.get(start..end).unwrap_or("");
    let mut take = |is_taken: &dyn Fn(char) -> bool, most: usize| -> String {
        let taken: String = rest
            .chars()
            .take(most)
            .take_while(|next| is_taken(*next))
            .collect();
        rest = rest.get(taken.len()..).unwrap_or("");
        taken
    };
    let is_space = |character: char| matches!(character, ' ' | '\t');
    // What each container has on the line, and what goes on the next one instead.
    let mut parts: Vec<(String, String)> = Vec::new();
    let mut is_after_marker = false;
    // The last lines of a paragraph can do without the marks of the quote it's in.
    let line = before.text.get(start..end).unwrap_or("");
    let marks = line.trim_start_matches([' ', '\t', '>']);
    let marks = line.len().saturating_sub(marks.len());
    let marks = line.get(..marks).unwrap_or("").matches('>').count();
    let has_marks = |nth| block.source.start >= start || nth < marks;
    let mut quotes = 0_usize..;
    for container in &block.containers {
        if container.kind == ContainerKind::Quote && !quotes.next().is_some_and(has_marks) {
            break;
        }
        let spaces = take(&is_space, usize::MAX);
        match container.kind {
            ContainerKind::Quote => {
                let mark = take(&|next| next == '>', 1);
                let mark = [spaces, mark, take(&is_space, 1)].concat();
                parts.push((mark.clone(), mark));
            }
            ContainerKind::Item { done, .. } if start <= container.source.start => {
                let digits = take(&|next| next.is_ascii_digit(), usize::MAX);
                let number = digits.parse::<u64>().ok();
                let number = number.map(|number| number.saturating_add(1).to_string());
                let symbol = take(&|_| true, 1);
                let gap = done
                    .map(|_| take(&is_space, usize::MAX))
                    .unwrap_or_default();
                let mark = done.map(|_| take(&|_| true, 3)).unwrap_or_default();
                let new_mark = if mark.is_empty() { "" } else { "[ ]" }.to_string();
                let number = number.unwrap_or_default();
                let space = take(&is_space, 1);
                for (_, outer) in &mut parts {
                    let is_kept = |character: char| character == '>' || is_space(character);
                    let kept = outer.chars();
                    *outer = kept
                        .map(|character| if is_kept(character) { character } else { ' ' })
                        .collect();
                }
                parts.push((spaces.clone(), spaces));
                parts.push((
                    format!("{digits}{symbol}{gap}{mark}{space}"),
                    format!("{number}{symbol}{gap}{new_mark}{space}"),
                ));
                is_after_marker = true;
            }
            ContainerKind::Footnote { .. } if start <= container.source.start => {
                let has_item = block.containers.iter().any(|inner| {
                    matches!(inner.kind, ContainerKind::Item { .. })
                        && container.source.start < inner.source.start
                });
                if !has_item {
                    is_after_marker = true;
                    parts.push((spaces.clone(), spaces));
                    break;
                }
                let label = take(&|next| next != ':', usize::MAX);
                let label = [spaces, label, take(&|_| true, 1)].concat();
                parts.push((label.clone(), label));
            }
            _ => parts.push((spaces.clone(), spaces)),
        }
    }
    let is_list = |container: &Container| container.kind != ContainerKind::Quote;
    if !is_after_marker && block.containers.iter().any(is_list) {
        let spaces = take(&is_space, usize::MAX);
        parts.push((spaces.clone(), spaces));
    }
    let length: usize = parts.iter().map(|(old, _)| old.len()).sum();
    if offset < start.saturating_add(length) {
        return nothing;
    }
    let has_symbol = |(old, _): &(String, String)| !old.trim().is_empty();
    let last = parts.iter().rposition(has_symbol);
    if let Some(last) = last.filter(|_| rest.trim().is_empty()) {
        let left = parts.iter().take(last).map(|(old, _)| old.as_str());
        let left: String = left.collect();
        let left = if left.trim().is_empty() {
            String::new()
        } else {
            left
        };
        return (start..end, left);
    }
    let new: String = parts.into_iter().map(|(_, new)| new).collect();
    (offset..offset, [line_ending, &new].concat())
}

fn replaced(text: &str, range: &Range<usize>, new: &str) -> String {
    let (start, end) = (text.get(..range.start), text.get(range.end..));
    [start.unwrap_or(""), new, end.unwrap_or("")].concat()
}

fn kinds(block: &ViewBlock) -> (BlockKind, Vec<ContainerKind>) {
    let containers = block.containers.iter();
    let containers = containers.map(|container| container.kind.clone());
    (block.kind.clone(), containers.collect())
}

fn described(block: &ViewBlock) -> (BlockKind, Vec<ContainerKind>, String) {
    let (kind, containers) = kinds(block);
    (kind, containers, block.text.clone())
}

/// Whether a place is in a list item without text on its first line, or at the start of the line
/// right below that. Such an item can't have a line break there, because markdown would end it.
fn is_empty_item(screen: &Screen, offset: usize) -> bool {
    let place = screen.view.screen_position(offset);
    let blocks = screen.view.blocks();
    let is_empty = |block: &ViewBlock| {
        let starts = |container: &Container| {
            !matches!(container.kind, ContainerKind::Quote | ContainerKind::Table)
                && block.source.start <= container.source.start
        };
        let text = screen.text.get(screen.content_at(block.source.end));
        let is_empty = text.is_some_and(|text| text.trim().is_empty());
        can_join(block) && is_empty && block.containers.iter().any(starts)
    };
    let is_below_marker = |block: &ViewBlock| {
        let above = place
            .block
            .checked_sub(1)
            .and_then(|above| blocks.get(above));
        let above = above.filter(|above| is_empty(above));
        let item = above.and_then(|above| {
            let mut items = above.containers.iter().rev();
            items.find(|item| !matches!(item.kind, ContainerKind::Quote | ContainerKind::Table))
        });
        item.is_some_and(|item| {
            matches!(item.kind, ContainerKind::Item { .. }) && block.containers.contains(item)
        }) && {
            let start = screen.index_at(block.source.start);
            let letters = screen.letters.get(start..screen.index_at(offset));
            letters.is_some_and(|letters| letters.iter().all(|letter| letter.shown == " "))
        }
    };
    let block = blocks.get(place.block);
    block.is_some_and(|block| is_empty(block) || is_below_marker(block))
}

/// The labels of the footnotes that a screen has. Capitals make no difference.
fn footnotes(screen: &Screen) -> BTreeSet<String> {
    let mut labels = BTreeSet::new();
    for container in screen
        .view
        .blocks()
        .iter()
        .flat_map(|block| &block.containers)
    {
        if let ContainerKind::Footnote { label } = &container.kind {
            labels.insert(label.to_lowercase());
        }
    }
    labels
}

fn is_in_table(block: &ViewBlock) -> bool {
    let mut containers = block.containers.iter();
    containers.any(|container| container.kind == ContainerKind::Table)
}

fn is_cell(block: &ViewBlock) -> bool {
    matches!(block.kind, BlockKind::TableCell { .. })
}

/// Whether Enter adds a line. In a table it can only add one above or below.
fn can_have_break(screen: &Screen, selected: &Range<usize>) -> bool {
    let blocks = screen.faded.blocks();
    let Some(block) = screen.blocks_in(selected).next() else {
        return false;
    };
    let mut containers = block.containers.iter();
    if !containers.any(|container| container.kind == ContainerKind::Table) {
        return true;
    }
    let index = blocks.iter().take_while(|other| *other != block).count();
    let above = index.checked_sub(1).and_then(|above| blocks.get(above));
    let below = blocks.get(index.saturating_add(1));
    let is_table = |block: &&ViewBlock| is_in_table(block);
    let content = screen.content_at(block.source.end);
    // Spaces that don't show count as nothing, and so do the ones in an empty cell.
    let text = screen.text.get(content.clone()).unwrap_or("");
    let is_empty = text.trim_matches([' ', '\t']).is_empty();
    let index = |offset: usize| {
        let letters = screen.letters.get(..screen.index_at(offset)).unwrap_or(&[]);
        let is_nothing = |letter: &&Letter| {
            letter.is_hidden || is_empty && block.source.start <= letter.source.start
        };
        letters.iter().filter(|letter| !is_nothing(letter)).count()
    };
    index(selected.start) == index(selected.end)
        && (above.filter(is_table).is_none() && index(selected.start) <= index(content.start)
            || below.filter(is_table).is_none() && index(content.end) <= index(selected.end))
}

fn can_join(block: &ViewBlock) -> bool {
    screen::holds_formatting(&block.kind) && !is_cell(block)
}

/// Whether a block has text on screen that isn't markdown.
fn has_own_text(block: &ViewBlock) -> bool {
    matches!(
        block.kind,
        BlockKind::Code { .. } | BlockKind::Properties | BlockKind::Source
    )
}

/// The formatting of the last letter before a place in the same block, not counting spaces.
fn last_formats(screen: &Screen, offset: usize) -> Option<Formats> {
    let before = screen.letters.get(..screen.index_at(offset))?.iter().rev();
    let mut in_block = before.take_while(|letter| letter.kind != LetterKind::BlockBreak);
    in_block
        .find(|letter| !letter.is_space())
        .map(|letter| letter.formats)
}

/// What the text and the cursor are after an edit.
struct State<'a> {
    screen: &'a Screen,
    /// Not set for a section that the cursor isn't in.
    cursor: Option<usize>,
}

/// What an edit gives if it changes no symbols, or none that aren't selected.
struct Raw {
    screen: Screen,
    cursor: usize,
}

/// What a key press does to one section.
struct Edit<'a> {
    before: Screen,
    typed: &'a str,
    is_line_break: bool,
    is_new_block: bool,
    /// Whether all of the selection is in this section.
    is_alone: bool,
    /// Where the selection is exactly.
    selected: Range<usize>,
    /// The same, or what Backspace or Delete removes.
    removed: Range<usize>,
}

impl Edit<'_> {
    fn is_blank(&self) -> bool {
        self.typed.chars().all(char::is_whitespace)
    }

    /// Whether what's typed in faded mode is only text, without a space or formatting to place.
    fn is_literal(&self, next: Option<Formats>) -> bool {
        let offset = self.removed.start;
        let mut runs = self
            .before
            .faded
            .blocks()
            .iter()
            .flat_map(|block| &block.runs);
        let mut is_inside_symbol = || {
            runs.any(|run| {
                run.kind == RunKind::Symbol && run.source.start < offset && offset < run.source.end
            })
        };
        !self.removed.is_empty()
            || self.typed.is_empty()
            || self.is_line_break
            || self.is_blank() && !self.places_for_space().iter().any(|place| *place > offset)
            || !self.is_blank() && next.is_none()
            || is_inside_symbol()
    }

    /// Whether the draft with something typed in it has the same letters and formatting apart from
    /// that, in the kinds of blocks that any letter typed there would give.
    fn keeps_the_rest(&self, after: &Screen, typed: &Range<usize>) -> bool {
        let letters = |screen: &Screen, typed: &Range<usize>| -> Vec<_> {
            let letters = screen.letters.iter();
            let letters = letters
                .filter(|letter| !letter.is_space() && !typed.contains(&letter.source.start));
            let looks =
                letters.map(|letter| (letter.shown.clone(), letter.formats, letter.link.clone()));
            looks.collect()
        };
        let with_letter = replaced(&self.before.text, &self.removed, "x");
        let Ok(with_letter) = Screen::of_text(&with_letter) else {
            return false;
        };
        let place = self.removed.start;
        let place = place..place.saturating_add(1);
        let after_letters = letters(after, typed);
        with_letter.kinds().eq(after.kinds())
            && (after_letters == letters(&self.before, &(0..0))
                || after_letters == letters(&with_letter, &place))
    }

    fn keeps_formatting(&self, typed: &str, offset: usize) -> bool {
        let text = replaced(&self.before.text, &(offset..offset), typed);
        let typed = offset..offset.saturating_add(typed.len());
        Screen::of_text(&text).is_ok_and(|after| self.keeps_the_rest(&after, &typed))
    }

    /// The places among the symbols at the end of some formatting where a space typed in faded mode
    /// can go, which leave all other text as it was. There are none if it isn't typed at such an end.
    fn places_for_space(&self) -> Vec<usize> {
        let offset = self.removed.start;
        let mut before = self.before.letters.iter().rev();
        let last = before.find(|letter| letter.source.end <= offset);
        let is_formatted = last.is_some_and(|last| {
            let symbols = self.before.text.get(last.source.end..offset).unwrap_or("");
            symbols.chars().all(|symbol| "*_~`".contains(symbol))
                && last.formats.without(Format::Code) != Formats::default()
        });
        let after = self.before.text.get(offset..).filter(|_| is_formatted);
        let symbols = after.unwrap_or("").chars();
        let symbols = symbols.take_while(|symbol| "*_~".contains(*symbol));
        let places = (0..=symbols.count()).map(|length| offset.saturating_add(length));
        places
            .filter(|place| self.keeps_formatting(self.typed, *place))
            .collect()
    }

    /// Checks that a letter typed in faded mode without the formatting that waits for it couldn't
    /// have it.
    fn check_unformatted(&self, after: &Screen, around: Formats, next: Formats) -> Result<()> {
        let symbols = |formats: Formats| {
            let all = [
                (Format::Strikethrough, "~~"),
                (Format::Bold, "**"),
                (Format::Italic, "*"),
                (Format::Code, "`"),
            ];
            let open = all.map(|(format, symbols)| {
                if formats.contains(format) {
                    symbols
                } else {
                    ""
                }
            });
            let mut close = open;
            close.reverse();
            (open.concat(), close.concat())
        };
        let without = |formats: Formats, others: Formats| {
            let shared = Format::ALL
                .into_iter()
                .filter(|format| others.contains(*format));
            shared.fold(formats, Formats::without)
        };
        let (open, close) = symbols(without(next, around));
        let (reopen, end) = symbols(without(around, next));
        let (lead, tail) = (format!("{end}{open}"), format!("{close}{reopen}"));
        let offset = self.removed.start;
        let typed = format!("{lead}{}{tail}", self.typed);
        let formatted = Screen::of_text(&replaced(&self.before.text, &self.removed, &typed))?;
        let place = offset.saturating_add(lead.len());
        let mut letters = formatted.letters.iter();
        let letter = letters.find(|letter| letter.source.start == place);
        ensure!(
            formatted.text == after.text
                || letter.is_none_or(|letter| letter.shown != self.typed || letter.formats != next)
                || !self.keeps_formatting(&typed, offset),
            "it should have formatting, because {:?} is right",
            formatted.text
        );
        Ok(())
    }

    /// Checks a letter typed in faded mode with the formatting that waited for it. Only symbols can
    /// change along with it.
    fn check_formatted(&self, state: &State<'_>, next: Formats) -> Result<()> {
        let after = state.screen;
        let is_symbol = |character| "*_~`".contains(character);
        let is_beside = |character: char| character.is_whitespace() || is_symbol(character);
        let without_symbols = |text: &str| text.replace(is_symbol, "");
        let plain = replaced(&self.before.text, &self.removed, self.typed);
        let above = self.before.text.get(..self.removed.start).unwrap_or("");
        let below = self.before.text.get(self.removed.end..).unwrap_or("");
        ensure!(
            without_symbols(&plain) == without_symbols(&after.text)
                && after.text.starts_with(above.trim_end_matches(is_beside))
                && after.text.ends_with(below.trim_start_matches(is_beside)),
            "only the symbols of the formatting should change from {plain:?}, but it gives {:?}",
            after.text
        );
        let end = state.cursor.unwrap_or(0);
        let typed = end.saturating_sub(self.typed.len())..end;
        let mut letters = after.letters.iter();
        let mut letters = letters
            .by_ref()
            .filter(|letter| typed.contains(&letter.source.start));
        ensure!(
            after.text.get(typed.clone()) == Some(self.typed)
                && letters.all(|letter| letter.formats == next)
                && self.keeps_the_rest(after, &typed),
            "only what was typed should get other formatting, but it gives {:?} with the cursor at \
             {end}",
            after.text
        );
        Ok(())
    }

    /// The same edit in a draft where the links that lose their definition are text, which is what
    /// markdown makes of them. What a selection leaves of a link has no brackets.
    fn without_lost_links(&self, after: &Screen) -> Result<Option<Self>> {
        let before = &self.before;
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        let mut links: BTreeMap<(usize, usize), Range<usize>> = BTreeMap::new();
        for letter in &before.letters {
            if let Some((link, _)) = letter.link {
                let place = links
                    .entry((letter.block, link))
                    .or_insert_with(|| letter.source.clone());
                place.end = letter.source.end;
            }
        }
        for text in links.into_values() {
            let (above, below) = (
                before.text.get(..text.start).unwrap_or(""),
                before.text.get(text.end..).unwrap_or(""),
            );
            let is_symbol = |character| "*_~`\\".contains(character);
            let open = above.trim_end_matches(is_symbol).strip_suffix('[');
            let rest = below.trim_start_matches(is_symbol).strip_prefix(']');
            let Some((open, rest)) = open.zip(rest).filter(|(_, rest)| !rest.starts_with('('))
            else {
                continue;
            };
            let close = before
                .text
                .len()
                .saturating_sub(rest.len())
                .saturating_sub(1);
            let is_defined = |label: &str, text: &str| -> Result<bool> {
                // A label that goes on in the next line of a quote has that line's quote marks in it.
                let is_mark = |character| matches!(character, ' ' | '\t' | '>');
                let lines = label.lines().map(|line| line.trim_start_matches(is_mark));
                let label = lines.collect::<Vec<_>>().join(" ");
                let probe = Screen::of_text(&format!("[{label}]\n\n{text}"))?;
                let first = probe.letters.first();
                Ok(first.is_some_and(|first| first.link.is_some()))
            };
            let label = rest
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .map(|(label, _)| label);
            let label = match label {
                Some(label) if !label.is_empty() && !is_defined(label, &before.text)? => None,
                label => label,
            };
            let end = label.map_or(0, |label| label.len().saturating_add(2));
            let end = close.saturating_add(end).saturating_add(1);
            let open = open.len();
            let own = before.text.get(open.saturating_add(1)..close).unwrap_or("");
            let label = label.filter(|label| !label.is_empty()).unwrap_or(own);
            if is_defined(label, &after.text)? {
                continue;
            }
            let is_cut = self.removed.start < end && open < self.removed.end;
            if is_cut {
                edits.push((open, open.saturating_add(1), String::new()));
                edits.push((close, end, String::new()));
            } else {
                edits.push((open, open, "\\".into()));
                let next = close.saturating_add(1);
                edits.extend((next < end).then(|| (next, next, "\\".into())));
            }
        }
        if edits.is_empty() {
            return Ok(None);
        }
        edits.sort();
        let mut text = before.text.clone();
        for (start, end, new) in edits.iter().rev() {
            text = replaced(&text, &(*start..*end), new);
        }
        let place = |offset: usize| {
            edits.iter().fold(offset, |place, (start, end, new)| {
                let gone = offset.clamp(*start, *end).saturating_sub(*start);
                let added = if *start < offset { new.len() } else { 0 };
                place.saturating_sub(gone).saturating_add(added)
            })
        };
        let part = |range: &Range<usize>| place(range.start)..place(range.end);
        Ok(Some(Self {
            is_alone: self.is_alone,
            typed: self.typed,
            is_line_break: self.is_line_break,
            is_new_block: self.is_new_block,
            selected: part(&self.selected),
            removed: part(&self.removed),
            before: Screen::of_text(&text)?,
        }))
    }

    /// The same edit in a draft that has fences around the code that it's in, if that has only
    /// indentation.
    fn with_fences(&self) -> Result<Option<Self>> {
        let before = &self.before;
        let block = before.view.screen_position(self.removed.start).block;
        let code = before.view.blocks().get(block);
        let Some((code, lead)) = code.and_then(|code| Some((code, indented_lead(before, code)?)))
        else {
            return Ok(None);
        };
        let mut containers = code.containers.iter();
        let starts_footnote = containers.any(|container| {
            matches!(container.kind, ContainerKind::Footnote { .. })
                && code.source.start <= container.source.start
        });
        let is_kept = |character: char| matches!(character, '>' | ' ' | '\t');
        let indentation = lead.chars();
        let indentation = indentation.map(|next| if is_kept(next) { next } else { ' ' });
        let indentation = if starts_footnote {
            "    ".into()
        } else {
            indentation.collect::<String>()
        };
        let runs = code.text.split(|character| character != '`').map(str::len);
        let fence = "`".repeat(runs.max().unwrap_or(0).saturating_add(1).max(3));
        let mut lines = vec![format!("{lead}{fence}")];
        let shown = code.text.split('\n').chain([fence.as_str()]);
        lines.extend(shown.map(|line| format!("{indentation}{line}")));
        let text = replaced(&before.text, &code.source, &lines.join("\n"));
        let with_fences = Screen::of_text(&text)?;
        let place = |offset: usize| {
            let place = before.view.screen_position(offset);
            let place = with_fences.view.source_offset(place);
            place.context("the code isn't the same with fences")
        };
        let part = |range: &Range<usize>| anyhow::Ok(place(range.start)?..place(range.end)?);
        Ok(Some(Self {
            is_alone: self.is_alone,
            typed: self.typed,
            is_line_break: self.is_line_break,
            is_new_block: self.is_new_block,
            selected: part(&self.selected)?,
            removed: part(&self.removed)?,
            before: with_fences,
        }))
    }

    /// The same edit in a draft with a longer fence around the code that it's in, if a line would
    /// close that after the edit.
    fn with_longer_fence(&self) -> Result<Option<Self>> {
        let before = &self.before;
        let block = before.view.screen_position(self.removed.start).block;
        let code = before.view.blocks().get(block);
        let code = code.filter(|code| matches!(code.kind, BlockKind::Code { .. }));
        let Some(code) = code else {
            return Ok(None);
        };
        let content = before.content_at(code.source.end);
        let lead = before.text.get(code.source.start..content.start);
        let Some(open) = lead.and_then(|lead| lead.find(['`', '~'])) else {
            return Ok(None);
        };
        let open = code.source.start.saturating_add(open);
        let run_at = |offset: usize| {
            let run = before.text.get(offset..).unwrap_or("");
            let mark = run.chars().next().unwrap_or('`');
            let rest = run.trim_start_matches(mark);
            (mark, run.len().saturating_sub(rest.len()))
        };
        let (mark, length) = run_at(open);
        let removed = self.removed_letters();
        let letters = before.letters.iter().enumerate();
        let letters = letters.filter(|(_, letter)| letter.block == block);
        let part = |is_in: &dyn Fn(usize) -> bool| -> String {
            let part = letters.clone().filter(|(index, _)| is_in(*index));
            let part = part.filter(|(_, letter)| letter.kind != LetterKind::BlockBreak);
            part.map(|(_, letter)| letter.shown.as_str()).collect()
        };
        let above = part(&|index| index < removed.start);
        let below = part(&|index| index >= removed.end);
        let shown = [above.as_str(), self.typed, &below].concat();
        let closing = shown.split(['\n', '\r']).filter_map(|line| {
            let text = line.trim_start_matches(' ');
            let rest = text.trim_start_matches(mark);
            let is_near = line.len().saturating_sub(text.len()) < 4;
            let length = text.len().saturating_sub(rest.len());
            (is_near && rest.trim().is_empty()).then_some(length)
        });
        let Some(longest) = closing.max().filter(|longest| *longest >= length) else {
            return Ok(None);
        };
        let fence = String::from(mark).repeat(longest.saturating_add(1));
        let own = |start: usize| start..start.saturating_add(length);
        let close = before.text.get(content.end..code.source.end);
        let close = close.and_then(|close| close.find(mark));
        let close = close.map(|close| content.end.saturating_add(close));
        let text = close.map_or_else(
            || before.text.clone(),
            |close| {
                let close = close..close.saturating_add(run_at(close).1);
                replaced(&before.text, &close, &fence)
            },
        );
        let added = fence.len().saturating_sub(length);
        let part = |range: &Range<usize>| {
            range.start.saturating_add(added)..range.end.saturating_add(added)
        };
        Ok(Some(Self {
            is_alone: self.is_alone,
            typed: self.typed,
            is_line_break: self.is_line_break,
            is_new_block: self.is_new_block,
            selected: part(&self.selected),
            removed: part(&self.removed),
            before: Screen::of_text(&replaced(&text, &own(open), &fence))?,
        }))
    }

    fn removes_text(&self) -> bool {
        let removed = self.removed_letters();
        let mut letters = self.before.letters.iter().skip(removed.start);
        letters
            .by_ref()
            .take(removed.len())
            .any(|letter| !letter.is_space())
    }

    /// Whether Backspace or Delete is at the line break between two blocks.
    fn is_break(&self) -> bool {
        let letters = self
            .before
            .letters
            .get(self.removed_letters())
            .unwrap_or(&[]);
        self.typed.is_empty()
            && letters
                .iter()
                .all(|letter| letter.kind == LetterKind::BlockBreak || letter.is_hidden)
    }

    /// The same with the text on the other side of the blank lines joined too, for Delete at the end
    /// of some text and Backspace at the start of some.
    fn joined(&self, is_backspace: bool) -> Result<Option<Self>> {
        let before = &self.before;
        let blocks = before.faded.blocks();
        let is_end = self.selected == self.removed && self.is_break() && !self.removed.is_empty();
        let Some(above) = blocks
            .iter()
            .position(|block| is_end && block.source.end == self.removed.start)
        else {
            return Ok(None);
        };
        let below = above.saturating_add(1);
        let (blank, other) = if is_backspace {
            (above, below)
        } else {
            (below, above)
        };
        let is_blank = |block: &ViewBlock| block.kind == BlockKind::Blank;
        let is_beside = blocks.get(blank).is_some_and(is_blank)
            && blocks.get(other).is_some_and(|other| !is_blank(other));
        let is_text = |block: &&ViewBlock| !is_blank(block);
        let above = blocks.iter().take(below).rfind(is_text);
        let below = blocks.iter().skip(below).find(is_text);
        let sides = above.zip(below).filter(|(above, below)| {
            is_beside && can_join(below) && (!is_backspace || can_join(above))
        });
        let Some((above, below)) = sides else {
            return Ok(None);
        };
        let removed = above.source.end..before.content_at(below.source.end).start;
        Ok(Some(Self {
            is_alone: self.is_alone,
            before: Screen::of_text(&before.text)?,
            typed: self.typed,
            is_line_break: false,
            is_new_block: false,
            selected: removed.clone(),
            removed,
        }))
    }

    /// Whether all of a block is selected, together with something outside it or its symbols.
    fn is_whole(&self, block: &ViewBlock) -> bool {
        let before = &self.before;
        let has_text = has_own_text(block) || is_in_table(block);
        let all = match before.whole_block(block) {
            Some((_, text)) => text,
            None if has_text => before.content_at(block.source.end),
            None => block.source.clone(),
        };
        // In a block without text, every place looks the same.
        if has_own_text(block) && all.is_empty() {
            let touched: Vec<&ViewBlock> = before.blocks_in(&self.removed).collect();
            return (touched.len() > 1 || !self.is_alone) && touched.contains(&block);
        }
        let is_inside = self.is_alone && all == self.removed && has_own_text(block);
        self.removed.start <= all.start && all.end <= self.removed.end && !is_inside
    }

    fn blocks(&self) -> Touched {
        let blocks: Vec<&ViewBlock> = self.before.blocks_in(&self.removed).collect();
        let is_everything =
            self.removed == (0..self.before.text.len()) && self.before.faded.blocks().len() > 1;
        match blocks.as_slice() {
            _ if is_everything => Touched::Several,
            [block] if !self.is_alone && has_own_text(block) && self.is_whole(block) => {
                Touched::Several
            }
            [block] if has_own_text(block) || self.is_in_open_code() => Touched::Source,
            [block] if screen::holds_formatting(&block.kind) => Touched::Text,
            blocks if blocks.iter().all(|block| can_join(block)) => Touched::Text,
            _ => Touched::Several,
        }
    }

    /// Whether the edit is on an empty line that the code above goes on in, because it has no closing
    /// fence or because the line is indented enough.
    fn is_in_open_code(&self) -> bool {
        self.removed.is_empty() && self.continues_code(self.removed.start)
    }

    /// Whether text on an empty line would be part of the code above.
    fn continues_code(&self, offset: usize) -> bool {
        let text = &self.before.text;
        let (above, below) = text.split_at_checked(offset).unwrap_or_default();
        let line_start = above.rfind(['\n', '\r']).map(|end| end.saturating_add(1));
        let line = above.rsplit(['\n', '\r']).next().unwrap_or("");
        let rest = below.split(['\n', '\r']).next().unwrap_or("");
        let is_empty = |line: &str| line.trim_matches([' ', '\t', '>']).is_empty();
        let Some(line_start) = line_start.filter(|_| is_empty(line) && is_empty(rest)) else {
            return false;
        };
        let typed = Screen::of_text(&replaced(text, &(offset..offset), "x"));
        typed.is_ok_and(|typed| {
            let mut blocks = typed.blocks_in(&(offset..offset.saturating_add(1)));
            blocks.next().is_some_and(|block| {
                matches!(block.kind, BlockKind::Code { .. }) && block.source.start < line_start
            })
        })
    }

    /// Checks that each new backslash is there for a reason. Characters that work together count
    /// as one, because in `\*\*` only one of the backslashes may be needed.
    fn check_backslashes(&self, intent: &Intent, fit: &Fit, after: &Screen) -> Result<()> {
        let mut added: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (intended, actual) in fit.letters.iter().zip(&after.letters) {
            let had_escape =
                !intended.source.is_empty() && self.before.is_after_escape(intended.source.start);
            if after.is_after_escape(actual.source.start) && !had_escape && actual.shown != "\n" {
                let offset = actual.source.start.saturating_sub(1);
                let character = match actual.shown.as_str() {
                    "!" | "]" => "[",
                    ">" => "<",
                    character => character,
                };
                added.entry(character).or_default().push(offset);
            }
        }
        let groups = added.into_iter().flat_map(|(character, backslashes)| {
            if "*_~`[<$|".contains(character) {
                return vec![(character, backslashes)];
            }
            let each = backslashes.into_iter();
            each.map(|backslash| (character, vec![backslash])).collect()
        });
        for (character, backslashes) in groups {
            let without = after.text.char_indices();
            let without = without.filter(|(offset, _)| !backslashes.contains(offset));
            let without: String = without.map(|(_, character)| character).collect();
            let without = Screen::of_text(&without)?;
            let is_right = intent.fits(&without).iter().any(|other| {
                (other.added, other.missing, other.miss) == (fit.added, fit.missing, fit.miss)
            });
            ensure!(
                !is_right || without.looks() != after.looks(),
                "{character:?} doesn't need a backslash in {:?}",
                after.text
            );
        }
        Ok(())
    }

    /// Checks that a space is a character code only where a plain one would change the block.
    fn check_space_codes(&self, intent: &Intent, fit: &Fit, after: &Screen) -> Result<()> {
        for (intended, actual) in fit.letters.iter().zip(&after.letters) {
            let code = screen::space_code(&actual.shown);
            if Some(&*actual.markdown) != code || Some(&*intended.markdown) == code {
                continue;
            }
            let without = Screen::of_text(&replaced(&after.text, &actual.source, &actual.shown))?;
            let is_right = intent.fits(&without).iter().any(|other| {
                (other.added, other.missing, other.miss) == (fit.added, fit.missing, fit.miss)
            });
            ensure!(
                !is_right || without.looks() != after.looks(),
                "a space doesn't need a code in {:?}",
                after.text
            );
        }
        Ok(())
    }

    /// Whether the text starts with a tab or four spaces now because of what was typed, a space or
    /// the first character after them. That's code, as in other markdown editors.
    fn makes_indented_code(&self, after: &Screen) -> bool {
        let is_code = |block: &ViewBlock| {
            block.kind
                == BlockKind::Code {
                    language: String::new(),
                }
                && block.runs.first().is_some_and(|run| {
                    let symbols = after.text.get(run.source.clone()).unwrap_or("");
                    symbols.ends_with('\t') || symbols.ends_with("    ")
                })
        };
        let place = self.removed.start.saturating_add(self.typed.len());
        let above = self.before.text.get(..self.removed.start).unwrap_or("");
        let is_space = |text: &str| text.ends_with([' ', '\t']);
        !self.typed.is_empty()
            && (is_space(self.typed) || is_space(above))
            && after.blocks_in(&(place..place)).any(is_code)
    }

    fn removed_letters(&self) -> Range<usize> {
        let letters = &self.before.letters;
        let start = self.before.index_at(self.removed.start);
        let end = self.before.index_at(self.removed.end).max(start);
        if self.is_line_break && self.removed.is_empty() {
            let start = self.above_block(start);
            return start..start;
        }
        // Spaces that don't show go with the line break before them.
        let removed = letters.iter().take(end).skip(start);
        let is_after_break = removed.last().is_some_and(|last| last.shown == "\n");
        let rest = letters.iter().skip(end);
        let hidden = rest.take_while(|letter| is_after_break && letter.is_hidden);
        start..end.saturating_add(hidden.count())
    }

    /// Enter at the start of a block goes above it, and so above the spaces that don't show there.
    fn above_block(&self, index: usize) -> usize {
        let letters = &self.before.letters;
        let before = letters.iter().take(index).rev();
        let hidden = before.take_while(|letter| letter.is_hidden).count();
        let start = index.saturating_sub(hidden);
        let above = start.checked_sub(1).and_then(|above| letters.get(above));
        let is_start = above.is_none_or(|above| above.kind == LetterKind::BlockBreak);
        let rest = letters.iter().skip(index);
        let mut rest = rest.take_while(|letter| letter.kind != LetterKind::BlockBreak);
        let has_text = rest.any(|letter| !letter.is_hidden);
        if is_start && has_text { start } else { index }
    }

    fn plain(&self, removed: Range<usize>) -> String {
        replaced(&self.before.text, &removed, self.typed)
    }

    /// The places in the source that look the same as where the edit starts.
    fn places(&self) -> Vec<usize> {
        let before = &self.before;
        let start = self.removed.start;
        // Enter at the start of a block goes above it, whatever doesn't show there.
        let index_at = |offset: usize| {
            let index = before.index_at(offset);
            let rest = before.letters.iter().skip(index);
            let hidden = rest.take_while(|letter| self.is_line_break && letter.is_hidden);
            index.saturating_add(hidden.count())
        };
        let place = index_at(start);
        let is_source = matches!(self.blocks(), Touched::Source);
        let is_same = |offset: &usize| {
            before.text.is_char_boundary(*offset)
                && !is_inside_line_ending(&before.text, *offset)
                && (is_source || !before.is_after_escape(*offset))
                && index_at(*offset) == place
        };
        (0..=before.text.len()).filter(is_same).collect()
    }

    /// Every result of changing the text without writing symbols.
    fn raw_results(&self) -> Result<Vec<Raw>> {
        let before = &self.before;
        let removed = self.removed_letters();
        let removed: Vec<&Letter> = before
            .letters
            .iter()
            .skip(removed.start)
            .take(removed.len())
            .collect();
        let source_of = |letter: &Letter| {
            if letter.kind == LetterKind::BlockBreak {
                let start = before.content_at(letter.source.start).end;
                return start..before.content_at(letter.source.end).start;
            }
            let start = letter.source.start;
            // The next line's indentation goes with the line break.
            let after = before.text.get(letter.source.end..).unwrap_or("");
            let indentation = after
                .len()
                .saturating_sub(after.trim_start_matches(' ').len());
            let is_shown = |offset: usize| {
                let mut letters = before.letters.iter();
                letters.any(|letter| letter.source.contains(&offset))
            };
            let end = letter.source.end;
            let end = if letter.shown == "\n" && !is_shown(end) {
                end.saturating_add(indentation)
            } else {
                end
            };
            start.saturating_sub(usize::from(before.is_after_escape(start)))..end
        };
        let mut results = Vec::new();
        let mut push = |text: &str, place: usize| -> Result<()> {
            results.push(Raw {
                screen: Screen::of_text(text)?,
                cursor: place.saturating_add(self.typed.len()),
            });
            Ok(())
        };
        if let Some(first) = removed.first() {
            let place = source_of(first).start;
            let mut text = [before.text.get(..place).unwrap_or(""), self.typed].concat();
            let mut end = place;
            for source in removed.iter().map(|letter| source_of(letter)) {
                text.push_str(before.text.get(end..source.start).unwrap_or(""));
                end = source.end.max(end);
            }
            text.push_str(before.text.get(end..).unwrap_or(""));
            push(&text, place)?;
        } else {
            for place in self.places() {
                push(&self.plain(place..place), place)?;
            }
        }
        if !self.selected.is_empty() {
            for removed in [&self.selected, &self.removed] {
                push(&self.plain(removed.clone()), removed.start)?;
            }
        }
        Ok(results)
    }

    /// `is_source` says that what's typed goes into code or something else that can't hold
    /// formatting. References to a footnote that isn't in `after` any more are only text.
    fn intent(
        &self,
        formats: Formats,
        link: Option<(usize, Link)>,
        is_source: bool,
        after: &Screen,
    ) -> Result<Intent> {
        let before = &self.before;
        let removed = self.removed_letters();
        let block = before.view.screen_position(self.removed.start).block;
        let new = |shown: &str, kind| Letter {
            shown: shown.into(),
            formats,
            kind,
            link: link.clone(),
            block,
            run: 0,
            markdown: String::new(),
            is_hidden: false,
            source: 0..0,
        };
        let typed: Vec<Letter> = if self.is_line_break {
            vec![new("\n", LetterKind::BlockBreak)]
        } else {
            let characters = self.typed.chars();
            characters
                .map(|typed| {
                    let typed = &typed.to_string();
                    if is_source {
                        Letter {
                            formats: Formats::default(),
                            ..new(typed, LetterKind::Fixed)
                        }
                    } else {
                        new(typed, LetterKind::Text)
                    }
                })
                .collect()
        };
        // An edit in the middle of raw HTML or an address can stop it from being one.
        let run_of = |letter: &Letter| {
            (letter.kind == LetterKind::Literal).then_some((letter.block, letter.run))
        };
        let run_at = |index: Option<usize>| before.letters.get(index?).and_then(run_of);
        let run_before = run_at(removed.start.checked_sub(1));
        let is_cut = |run: Option<(usize, usize)>| {
            run.is_some()
                && (run_before == run && run_at(Some(removed.start)) == run
                    || removed.clone().any(|index| run_at(Some(index)) == run))
        };
        let is_in_literal = run_before.is_some() && run_at(Some(removed.end)) == run_before;
        let rest = |letter: &Letter| Letter {
            kind: if is_cut(run_of(letter)) {
                LetterKind::Cut
            } else {
                letter.kind
            },
            ..letter.clone()
        };
        let typed = typed.into_iter().map(|letter| Letter {
            kind: if is_in_literal {
                LetterKind::Cut
            } else {
                letter.kind
            },
            ..letter
        });
        let typed: Vec<Letter> = typed.collect();
        let letters: Vec<Letter> = before.letters.iter().map(rest).collect();
        let line_break = typed.first().filter(|_| self.is_line_break);
        let change = Change {
            before,
            letters: &letters,
            removed,
            typed: if self.is_line_break { &[] } else { &typed },
            line_break,
            is_new_block: self.is_new_block,
            symbols_from: None,
        };
        let is_whole = |source: &Range<usize>| {
            let mut blocks = before.faded.blocks().iter();
            blocks
                .find(|block| block.source == *source)
                .is_some_and(|block| self.is_whole(block))
        };
        let first = before.blocks_in(&self.removed).next();
        let has_symbols = first.is_some_and(|first| {
            (can_join(first) || self.is_whole(first))
                && !self.selected.is_empty()
                && self.selected.start <= first.source.start
                && before.content_at(first.source.end) != first.source
        });
        let with_symbols = Change {
            symbols_from: has_symbols.then_some(self.selected.start),
            ..change.clone()
        };
        let mut plans = vec![Plan::new(&change, is_whole).context("the edit is on no line")?];
        if has_symbols {
            plans.extend(Plan::new(&with_symbols, is_whole));
        }
        let mut gone = footnotes(before);
        gone.retain(|label| !footnotes(after).contains(label));
        for plan in &mut plans {
            plan.spell_references(&gone);
        }
        let exact = plans.first().and_then(Plan::exact);
        let (letters, near) = exact.context("the cursor is on no line")?;
        Ok(Intent {
            letters,
            near,
            plans,
            can_become_literal: false,
        })
    }
}

/// What an edit should lead to.
struct Intent {
    letters: Vec<Letter>,
    /// The letters that are new.
    near: Range<usize>,
    /// The lines that are right. There are several if some symbols or spaces don't show.
    plans: Vec<Plan>,
    /// Whether the change alone turns some text into raw HTML or math, which looks the same.
    can_become_literal: bool,
}

impl Intent {
    fn fits(&self, after: &Screen) -> Vec<Fit> {
        let plans = self.plans.iter();
        plans
            .flat_map(|plan| plan.fits(after, self.can_become_literal))
            .collect()
    }

    /// Checks that nothing gives the letters more of their formatting.
    fn check_formatting(&self, edit: &Edit<'_>, fit: &Fit, after: &Screen) -> Result<()> {
        if fit.miss == Miss::Nothing {
            return Ok(());
        }
        let miss_of = |screen: &Screen| {
            let fits = self.fits(screen).into_iter();
            fits.filter(|other| (other.added, other.missing) == (fit.added, fit.missing))
                .map(|fit| fit.miss)
                .min()
        };
        let miss = Some(fit.miss);
        let better =
            search::find_better(&edit.before, after, &fit.letters, &fit.near, miss, miss_of)?;
        if let Some(better) = better {
            bail!(
                "{}\n\nand {better:?} is better",
                difference(&fit.letters, after)
            );
        }
        Ok(())
    }

    fn difference(&self, after: &Screen) -> String {
        let blocks = self.plans.first().map(Plan::describe);
        format!(
            "{}\n\nThe lines should be {}, but they are {}",
            difference(&self.letters, after),
            blocks.unwrap_or_default(),
            lines::describe(after)
        )
    }

    /// The best match, and one that has the cursor in the right place if there is any.
    fn fit(&self, state: &State<'_>) -> Option<Fit> {
        let cursor = state.cursor.map(|cursor| state.screen.index_at(cursor));
        let fits = self.fits(state.screen).into_iter();
        fits.min_by_key(|fit| {
            let is_right = cursor.is_none_or(|cursor| cursor == fit.near.end);
            (!is_right, fit.miss)
        })
    }

    /// How well a screen without any more blank lines than it should have matches.
    fn miss(&self, after: &Screen) -> Option<Miss> {
        let fits = self.fits(after).into_iter();
        fits.filter(|fit| !fit.is_different())
            .map(|fit| fit.miss)
            .min()
    }

    /// Checks that each blank line that was added or left out is one that markdown needs. With
    /// `can_separate`, it can also be there to keep apart lines that could be one paragraph.
    fn check_blank_lines(&self, fit: &Fit, after: &Screen, can_separate: bool) -> Result<()> {
        if !fit.is_different() {
            return Ok(());
        }
        let blocks = after.faded.blocks();
        let ending = if after.text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut others = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            let next = blocks.get(index.saturating_add(1));
            let end = next.map_or(after.text.len(), |next| next.source.start);
            let above = index.checked_sub(1).and_then(|above| blocks.get(above));
            if fit.added > 0 && block.kind == BlockKind::Blank {
                let start = match (above, next) {
                    (Some(above), None) => above.source.end,
                    _ => block.source.start,
                };
                others.push(replaced(&after.text, &(start..end), ""));
            }
            if fit.missing > 0 {
                others.push(replaced(&after.text, &(end..end), ending));
            }
        }
        for other in others {
            let screen = Screen::of_text(&other)?;
            let is_better = |other: &Fit| {
                other.added.saturating_add(other.missing) < fit.added.saturating_add(fit.missing)
                    && (!can_separate || other.joined == fit.joined)
            };
            ensure!(
                !self.fits(&screen).iter().any(is_better),
                "the blank lines aren't needed, because {other:?} is right, but it gives {:?}",
                after.text
            );
        }
        Ok(())
    }
}

/// Whether markdown can give the selected letters of every block their formatting.
fn can_format(
    before: &Screen,
    intended: &[Letter],
    selected: &Range<usize>,
    counts: impl Fn(&Letter) -> bool,
) -> Result<bool> {
    let block_of = |index: &usize| before.letters.get(*index).map(|letter| letter.block);
    let mut blocks: Vec<usize> = selected
        .clone()
        .filter_map(|index| block_of(&index))
        .collect();
    blocks.dedup();
    for block in blocks {
        let mut near = selected.clone().filter(|index| {
            let letter = before.letters.get(*index);
            letter.is_some_and(|letter| letter.block == block && counts(letter))
        });
        let Some(first) = near.next() else {
            continue;
        };
        let near = first..near.last().unwrap_or(first).saturating_add(1);
        // Only this block changes, so that each can be looked at alone.
        let letters = before.letters.iter().zip(intended).enumerate();
        let letters: Vec<Letter> = letters
            .map(|(index, (old, new))| if near.contains(&index) { new } else { old }.clone())
            .collect();
        let is_right = |screen: &Screen| {
            let miss = screen::miss(&letters, &(0..0), &screen.letters, false);
            miss.filter(|_| before.kinds().eq(screen.kinds()))
        };
        if is_right(before).is_some_and(|miss| miss <= Miss::Space) {
            continue;
        }
        let miss = Some(Miss::Punctuation);
        if search::find_better(before, before, &letters, &near, miss, is_right)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether an edit adds no line ending that's neither the draft's own nor in the text already. A
/// carriage return alone can end up beside a line feed.
fn keeps_line_endings(before: &str, after: &str, own: &str) -> bool {
    let has_ending = |text: &str, ending: &str| match ending {
        "\n" => text.replace("\r\n", "").contains('\n'),
        ending => text.contains(ending),
    };
    let has_return = before.replace("\r\n", "").contains('\r');
    ["\n", "\r\n"].iter().all(|ending| {
        has_return || *ending == own || has_ending(before, ending) || !has_ending(after, ending)
    })
}

fn is_inside_line_ending(text: &str, offset: usize) -> bool {
    let halves = text.split_at_checked(offset);
    halves.is_some_and(|(before, after)| before.ends_with('\r') && after.starts_with('\n'))
}

fn ensure_cursor(cursor: Option<usize>, place: usize) -> Result<()> {
    ensure!(
        cursor.is_none_or(|cursor| cursor == place),
        "the cursor should be at {place}, but it's at {cursor:?}"
    );
    Ok(())
}

fn difference(intended: &[Letter], actual: &Screen) -> String {
    format!(
        "it should show\n\n{}\n\nbut it shows\n\n{}\n\nfrom {:?}",
        screen::describe(intended),
        screen::describe(&actual.letters),
        actual.text
    )
}

/// The document as undo leaves it, if the last key press also turned typed symbols into
/// formatting. That is an undo step of its own.
pub fn state_before_substitution(
    before: &Document,
    after: &Document,
) -> Result<Option<(Document, Selection)>> {
    let mut typed = after.clone();
    let changes = typed.undo()?;
    let [change] = changes.as_slice() else {
        return Ok(None);
    };
    let mut sections = 0..before.section_count();
    let is_before = sections.all(|section| before.file_text(section) == typed.file_text(section));
    Ok((!is_before).then_some((typed, change.selection_after)))
}

/// Checks that finishing some formatting only hid symbols that the writer typed.
fn check_substitution(
    intent: &Intent,
    raw: &[Raw],
    after: &Screen,
    cursor: Position,
) -> Result<()> {
    let without_escapes = |text: &str| text.replace('\\', "");
    let is_as_typed = |raw: &Raw| without_escapes(&raw.screen.text) == without_escapes(&after.text);
    ensure!(
        raw.iter().any(is_as_typed),
        "finishing the formatting changed the text to {:?}",
        after.text
    );
    let same = |intended: &Letter, actual: &Letter| {
        intended.shown == actual.shown
            && (intended.is_space() || intended.formats == actual.formats)
            && intended.link.as_ref().map(|(_, link)| link)
                == actual.link.as_ref().map(|(_, link)| link)
    };
    let rest = intent.letters.iter().skip(intent.near.end);
    let index = after.index_at(cursor.offset);
    let rest_after = after.letters.iter().skip(index);
    let is_rest_same = rest.len() == rest_after.len()
        && rest
            .zip(rest_after)
            .all(|(intended, actual)| same(intended, actual));
    ensure!(
        after.letters.len() < intent.letters.len() && is_rest_same,
        "finishing the formatting changed other text: {}",
        difference(&intent.letters, after)
    );
    let pairs = intent.letters.iter().zip(after.letters.iter().take(index));
    let first = pairs
        .take_while(|(intended, actual)| same(intended, actual))
        .count();
    // Whatever is different has to start at a symbol. An entity gives one letter for several.
    let starts_at_symbol = intent.letters.get(first).is_some_and(|letter| {
        letter.is_punctuation() && !letter.is_code() && letter.kind == LetterKind::Text
    });
    ensure!(
        first == index || starts_at_symbol,
        "finishing the formatting changed the text before it: {}",
        difference(&intent.letters, after)
    );
    Ok(())
}

struct Step<'a> {
    before: &'a Document,
    after: &'a Document,
    from: Selection,
    to: Selection,
    mode: ViewMode,
}

impl Step<'_> {
    fn changed_nothing(&self) -> bool {
        self.from == self.to
            && (0..self.before.section_count())
                .all(|section| self.before.file_text(section) == self.after.file_text(section))
    }

    /// Whether a deletion would leave a footnote reference right before a link, which markdown can't
    /// have.
    fn leaves_note_before_link(&self, command: &Command) -> Result<bool> {
        let section = self.from.start().section;
        let screen = Screen::new(self.before, section)?;
        let mut removed = self.selected(section)?;
        if self.from.is_cursor() {
            let is_backspace = *command == Command::Backspace;
            match beside(&screen, removed.start, is_backspace, self.mode)? {
                Beside::Letter(range) => removed = range,
                Beside::BlankLine(_) | Beside::Block(_) => return Ok(false),
            }
        }
        let note = screen.index_at(removed.start).checked_sub(1);
        let note = note.and_then(|note| screen.letters.get(note));
        let next = screen.letters.get(screen.index_at(removed.end));
        let below = screen.letters.iter().skip(screen.index_at(removed.end));
        Ok(note.zip(next).is_some_and(|(note, next)| {
            // Formatting that only one of them has puts symbols between them. Code goes inside the
            // link.
            let linked: Vec<&Letter> = below.take_while(|it| it.link == next.link).collect();
            let has_same = |format: Format| {
                let has_format = linked.iter().all(|letter| letter.formats.contains(format));
                note.formats.contains(format) == has_format
            };
            let mut formats = Format::ALL.into_iter();
            note.kind == LetterKind::Object
                && note.markdown.starts_with("[^")
                && next.link.is_some()
                && next.kind != LetterKind::Literal
                && note.link != next.link
                && formats.all(|format| format == Format::Code || has_same(format))
        }))
    }

    fn check_other_sections(&self, sections: std::ops::RangeInclusive<usize>) -> Result<()> {
        for section in 0..self.before.section_count() {
            ensure!(
                sections.contains(&section)
                    || self.before.file_text(section) == self.after.file_text(section),
                "it changed section {section}, which isn't selected"
            );
        }
        Ok(())
    }

    fn selected(&self, section: usize) -> Result<Range<usize>> {
        selected_part(self.before, self.from, section)
    }
}

fn selected_part(
    document: &Document,
    selection: Selection,
    section: usize,
) -> Result<Range<usize>> {
    let (start, end) = (selection.start(), selection.end());
    let from = if section == start.section {
        start.offset
    } else {
        0
    };
    let to = if section == end.section {
        end.offset
    } else {
        let text = document.section_text(section);
        text.context("the section is gone")?.len()
    };
    Ok(from..to)
}

/// The formatting and the link that typing at a place continues.
fn around(
    screen: &Screen,
    offset: usize,
    mode: ViewMode,
) -> Result<(Formats, Option<(usize, Link)>)> {
    if mode == ViewMode::Faded {
        // The symbols show, so it matters which side of them the cursor is on.
        let block = screen.blocks_in(&(offset..offset)).next();
        let runs = block.map_or(&[][..], |block| &block.runs);
        let run = runs.iter().rfind(|run| run.source.end <= offset);
        let link = block.zip(run).and_then(|(block, run)| {
            let link = run.link?;
            Some((link, block.links.get(link)?.clone()))
        });
        return Ok((run.map_or(Formats::default(), |run| run.formats), link));
    }
    let place = screen.view.screen_position(offset);
    let index = screen.index_at(offset);
    let in_block =
        |letter: &&Letter| letter.block == place.block && letter.kind != LetterKind::BlockBreak;
    let is_shown = |letter: &&Letter| !letter.is_hidden;
    let before = screen.letters.iter().take(index).rfind(is_shown);
    let before = before.filter(in_block);
    let after = screen.letters.iter().skip(index).find(is_shown);
    let after = after.filter(in_block);
    let pair = before.zip(after);
    let beside = index
        .checked_sub(1)
        .and_then(|before| screen.letters.get(before))
        .zip(screen.letters.get(index));
    let is_in_code = beside.is_some_and(|(before, after)| {
        let gap = screen.text.get(before.source.end..after.source.start);
        let is_line_start = before.shown == "\n"
            && gap.is_some_and(|gap| gap.chars().all(|character| "> ".contains(character)));
        after.is_code() && before.is_code() && (gap == Some("") || is_line_start)
    });
    let formats = before
        .or(after)
        .map_or(Formats::default(), |letter| letter.formats);
    let formats = if is_in_code {
        formats
    } else {
        formats.without(Format::Code)
    };
    let link = pair.filter(|(before, after)| before.link == after.link);
    Ok((formats, link.and_then(|(before, _)| before.link.clone())))
}

/// The source of the character before or after a place, with symbols counting as characters.
fn beside_in_source(text: &str, offset: usize, is_before: bool) -> Result<Range<usize>> {
    let (before, after) = text
        .split_at_checked(offset)
        .context("the cursor is inside a character")?;
    let length = |character: Option<&str>| character.map_or(0, str::len);
    Ok(if is_before {
        offset.saturating_sub(length(before.graphemes(true).next_back()))..offset
    } else {
        offset..offset.saturating_add(length(after.graphemes(true).next()))
    })
}

/// What Backspace or Delete should remove with nothing selected.
fn beside(screen: &Screen, offset: usize, is_before: bool, mode: ViewMode) -> Result<Beside> {
    if mode == ViewMode::Faded {
        return beside_in_source(&screen.text, offset, is_before).map(Beside::Letter);
    }
    let nothing = Beside::Letter(offset..offset);
    let blocks = screen.faded.blocks();
    let place = screen.view.screen_position(offset);
    let shown = screen.view.blocks().get(place.block);
    let shown = shown.context("the cursor is in no block")?;
    let (before, after) = shown
        .text
        .split_at_checked(place.offset)
        .context("the cursor is inside a character")?;
    let character = if is_before {
        before.graphemes(true).next_back()
    } else {
        after.graphemes(true).next()
    };
    if let Some(character) = character {
        let index = screen.index_at(offset);
        let mut left = character.len();
        let mut letters: Box<dyn Iterator<Item = &Letter>> = if is_before {
            Box::new(screen.letters.iter().take(index).rev())
        } else {
            Box::new(screen.letters.iter().skip(index))
        };
        let mut range: Option<Range<usize>> = None;
        while left > 0 {
            let letter = letters.next().context("the character isn't on screen")?;
            if letter.is_hidden {
                continue;
            }
            left = left.saturating_sub(letter.shown.len());
            let source = letter.source.clone();
            range = Some(range.map_or(source.clone(), |range| {
                range.start.min(source.start)..range.end.max(source.end)
            }));
        }
        return Ok(range.map_or(nothing, Beside::Letter));
    }
    let index = blocks
        .iter()
        .position(|block| block.source == shown.source)
        .context("the cursor is in no block")?;
    if let Some(plan) = is_before
        .then(|| Plan::leaving(screen, &shown.source))
        .flatten()
    {
        return Ok(Beside::Block(Box::new(plan)));
    }
    let first = if is_before {
        index.checked_sub(1)
    } else {
        Some(index)
    };
    let Some(first) = first else {
        return Ok(nothing);
    };
    let second = first.saturating_add(1);
    let (Some(above), Some(below)) = (blocks.get(first), blocks.get(second)) else {
        return Ok(nothing);
    };
    if is_cell(above) || is_cell(below) {
        return Ok(nothing);
    }
    if can_join(above) && can_join(below) {
        return Ok(Beside::Letter(above.source.end..below.source.start));
    }
    Ok(if above.kind == BlockKind::Blank {
        Beside::BlankLine(Blank {
            block: first,
            source: above.source.start..below.source.start,
        })
    } else if below.kind == BlockKind::Blank {
        Beside::BlankLine(Blank {
            block: second,
            source: above.source.end..below.source.end,
        })
    } else {
        nothing
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script;

    /// Checks a script as if the editor had given what the script says.
    fn check(script: &str, mode: ViewMode) -> Result<()> {
        let script = script::parse(&format!("title\n\n{script}\n"))?.remove(0);
        let mut checker = Checker::default();
        let (mut before, mut from) = script.before.open()?;
        for step in &script.steps {
            let script::Action::Run(command) = &step.action else {
                bail!("the script has to run commands");
            };
            let (after, to) = step.after.open()?;
            let step = Step {
                before: &before,
                after: &after,
                from: from.selection(),
                to: to.selection(),
                mode,
            };
            checker.check(command, &step, Outcome::Done)?;
            (before, from) = (after, to);
        }
        Ok(())
    }

    #[test]
    fn it_accepts_what_the_editor_should_do() {
        for (script, mode) in [
            (
                "**one⟦⟧** two\n> edit.type \"x\"\n**onex⟦⟧** two",
                ViewMode::Hidden,
            ),
            (
                "**one**⟦⟧ two\n> edit.type \"x\"\n**one**x⟦⟧ two",
                ViewMode::Faded,
            ),
            (
                "__a__\n\n⟦b⟧\n> format.bold\n__a__\n\n**⟦b⟧**",
                ViewMode::Hidden,
            ),
            // A quote mark between letters can't be bold.
            (
                "**one⟦⟧**two\n> edit.type \"'\"\n**one**'⟦⟧two",
                ViewMode::Hidden,
            ),
            // The space could only be italic too if that ended inside a word and started again.
            (
                "*one t⟦wo* three⟧\n> format.bold\n*one t**⟦wo*** **three⟧**",
                ViewMode::Hidden,
            ),
            // Symbols without any text left between them can go.
            (
                "- **⟦one⟧**\n  - two\n> edit.backspace\n- ⟦⟧\n  - two",
                ViewMode::Hidden,
            ),
            // Without the blank line, the text would be part of the item above.
            (
                "- one\n- ⟦⟧two\n> edit.backspace\n- one\n\n⟦⟧two",
                ViewMode::Hidden,
            ),
            // A list item without text can't come right under a paragraph.
            (
                "one:\n- ⟦two⟧\n- three\n> edit.backspace\none:\n\n- ⟦⟧\n- three",
                ViewMode::Hidden,
            ),
            // Only the letters and how they look matter, not which symbols do it.
            (
                "one⟦⟧ _two_\n> edit.type \"x\"\nonex⟦⟧ *two*",
                ViewMode::Hidden,
            ),
            (
                "one⟦⟧\n\n_two_\n> edit.type \"x\"\nonex⟦⟧\n\n_two_",
                ViewMode::Hidden,
            ),
            (
                "__a__\n\n⟦b⟧\n> format.bold\n**a**\n\n**⟦b⟧**",
                ViewMode::Hidden,
            ),
            // An empty item and the text below it are separate lines.
            (
                "- one\n- ⟦⟧\n  two\n> edit.type \"x\"\n- one\n- x⟦⟧\n\n  two",
                ViewMode::Hidden,
            ),
            // The blank line can't go, so the text on both sides joins.
            (
                "- one⟦⟧\n\n  two\n> edit.delete\n- one⟦⟧\ntwo",
                ViewMode::Hidden,
            ),
            (
                "- [x] one⟦⟧\n  - two\n> edit.new_line\n- [x] one\n- [ ] ⟦⟧\n  - two",
                ViewMode::Hidden,
            ),
            (
                "> one\n>\n> ⟦⟧\n> edit.new_line\n> one\n\n⟦⟧",
                ViewMode::Hidden,
            ),
            // What's left of raw HTML can be anything.
            (
                "one\n\n**on⟦e**\n\n<div>\ntw⟧o\n> edit.backspace\none\n\n**on⟦⟧**\n\no",
                ViewMode::Hidden,
            ),
            // A list keeps its number, unless it joins another one.
            (
                "1. one\n\n⟦two⟧\n\n5. three\n> edit.backspace\n1. one\n\n⟦⟧\n\n5. three",
                ViewMode::Hidden,
            ),
            (
                "one⟦⟧\n\n3. two\n3. three\n> edit.type \"x\"\nonex⟦⟧\n\n3. two\n3. three",
                ViewMode::Hidden,
            ),
        ] {
            check(script, mode).unwrap();
        }
    }

    #[test]
    fn it_notices_a_wrong_result() {
        for (script, mode, reason) in [
            (
                "one⟦⟧\n\n__two__\n> edit.type \"x\"\nonex⟦⟧\n\n**two**",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "one⟦⟧\n\nTitle\n===\n> edit.type \"x\"\nonex⟦⟧\n\n# Title",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "one⟦⟧\n\n[a][r] b\n\n[r]: u.md\n> edit.type \"x\"\nonex⟦⟧\n\n[a](u.md) b\n\n[r]: u.md",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "one⟦⟧\n\na \\* b\n> edit.type \"x\"\nonex⟦⟧\n\na * b",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "one⟦⟧\n\ntwo\n\n* a\n* b\n> edit.type \"x\"\nonex⟦⟧\n\ntwo\n\n- a\n- b",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "1. one\n\n⟦two⟧\n\n5. three\n> edit.backspace\n1. one\n\n⟦⟧\n\n2. three",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "__one__\n\ntwo⟦⟧\n> edit.type \"x\"\n**one**\n\ntwox⟦⟧",
                ViewMode::Hidden,
                "should still start with",
            ),
            (
                "one ⟦⟧two\n> edit.new_line\none\n\n⟦⟧two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one ⟦two\n\n<div>\nx⟧ keep these words\n</div>\n> edit.backspace\none ⟦⟧keepthesewords\n</div>",
                ViewMode::Hidden,
                "some of it is different",
            ),
            (
                "one ⟦two\n\n<div>\nx⟧ keep these\n</div>\n> edit.backspace\none ⟦⟧ ***keep these\n</div>",
                ViewMode::Hidden,
                "some of it is different",
            ),
            (
                "one ⟦two\n\n<div>\nx⟧ C:\\dir\n</div>\n> edit.backspace\none ⟦⟧ C:dir\n</div>",
                ViewMode::Hidden,
                "some of it is different",
            ),
            (
                "one ⟦two\n\n<div>\nx⟧ keep\nmore\n</div>\n> edit.backspace\none ⟦⟧\n\n# keep\n\nmore\n</div>",
                ViewMode::Hidden,
                "new symbols",
            ),
            (
                "**one⟦⟧** two\n> edit.type \"x\"\n**one⟦⟧x** two",
                ViewMode::Hidden,
                "the cursor should be after 4 letters",
            ),
            (
                "**one⟦⟧** two\n> edit.type \"x\"\n**onex**⟦⟧ two",
                ViewMode::Faded,
                "the cursor should be at 6",
            ),
            (
                "**one⟦⟧** two\n> edit.type \" \"\n**one**⟦⟧  two",
                ViewMode::Faded,
                "the cursor should be at 8",
            ),
            (
                "**one⟦⟧** two\n> edit.type \"x\"\n**one**x⟦⟧ two",
                ViewMode::Hidden,
                "is better",
            ),
            (
                "**one⟦⟧** two\n> edit.type \".\"\n**one**.⟦⟧ two",
                ViewMode::Hidden,
                "is better",
            ),
            (
                "~~one⟦⟧two~~ x\n> edit.type \" \"\n~~one~~ ⟦⟧~~two~~ x",
                ViewMode::Hidden,
                "is better",
            ),
            (
                "[one⟦⟧two](a) x\n> edit.type \" \"\n[one](a) ⟦⟧[two](a) x",
                ViewMode::Hidden,
                "is better",
            ),
            (
                "[one⟦-⟧](a)[two](a) x\n> edit.type \" \"\n[one ⟦⟧two](a) x",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧ two\n> edit.type \"x\"\nonex⟦⟧ too",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧\n⟨section⟩\ntwo\n> edit.type \"x\"\nonex⟦⟧\n⟨section⟩\ntwo\\.",
                ViewMode::Hidden,
                "it changed section 1",
            ),
            (
                "one ⟦two⟧ three\n> format.bold\none **⟦two⟧ three**",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one ⟦two⟧ three\n> format.bold\none ⟦**two** ⟧three",
                ViewMode::Hidden,
                "it selects something else",
            ),
            (
                "- ⟦⟧ text\n> edit.type \"N\"\n- \\*\\*N⟦⟧\\*\\* text",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- ⟦⟧ milk\n> edit.type \"G\"\n-  G⟦⟧milk",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- one **two⟦⟧** three\n> edit.new_line\n- one **two\n⟦⟧** three",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "---\na: b\n---\n⟦⟧Two\n> edit.backspace\n---\na: b\n---⟦⟧Two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "```\none\n```\n⟦⟧Two\n> edit.backspace\n```\none\n```⟦⟧Two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "```\none\n```\n\n⟦⟧Two\n> edit.backspace\n```\none\n```\n\n⟦⟧Two",
                ViewMode::Hidden,
                "it doesn't need a blank line",
            ),
            (
                "on⟦e\n\n```\ntw⟧o\n```\n> edit.backspace\non⟦⟧o\n```",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "⟦one\n\n---⟧\n\ntwo\n> edit.backspace\n⟦⟧\n\n---\n\ntwo",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "<div>\n⟦⟧\n> edit.type \"⟨U+3000⟩\"\n<div>\n⟨U+3000⟩⟦⟧",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one\n⟦⟧\n---\n> edit.type \"x\"\none\nx⟦⟧\n---",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧\n\n---\n> edit.delete\none⟦⟧\n---",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one\n⟦⟧\n[a]: b\n> edit.type \"x\"\none\nx⟦⟧\n[a]: b",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- one\n- ⟦⟧\n  two\n> edit.type \"x\"\n- one\n- x⟦⟧\n  two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one\n⟦⟧\ntwo\n> edit.type \"x\"\none\nx⟦⟧\n\ntwo",
                ViewMode::Hidden,
                "it doesn't need a blank line",
            ),
            (
                "\"One\", two. ⟦⟧---\n> edit.new_line\n\\\"One\\\"\\, two\\. \n⟦⟧\\-\\-\\-",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "> ```\n> one⟦⟧two\n> ```\n> edit.new_line\n> ```\n> one\n⟦⟧two\n> ```",
                ViewMode::Hidden,
                "only change the letters",
            ),
            (
                "&copy; **one⟦⟧**\n> edit.type \".\"\n© **one.⟦⟧**",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n\n## tw⟧o\nthree\n> edit.backspace\non⟦⟧o\nthree",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n\n- tw⟧o\n\n  three\n> edit.backspace\non⟦⟧o\nthree",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n\n## tw⟧o\n- three\n> edit.backspace\non⟦⟧o\nthree",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n\n## tw⟧o\n> three\n> edit.backspace\non⟦⟧o\nthree",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n---\n\ntw⟧o\n> edit.backspace\non⟦⟧o",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧\ntwo\n---\n> edit.new_line\none\n⟦⟧\ntwo\n---",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧\n\ntwo\n> edit.delete\none⟦⟧\n\ntwo",
                ViewMode::Hidden,
                "it doesn't need a blank line",
            ),
            (
                "one\n\n⟦⟧two\n> edit.backspace\none\n\n⟦⟧two",
                ViewMode::Hidden,
                "it doesn't need a blank line",
            ),
            (
                "one⟦⟧\n\n2. two\n> edit.delete\none⟦⟧\n\n2. two",
                ViewMode::Hidden,
                "the blank line can't go",
            ),
            (
                "on⟦e\n\n---\n\ntw⟧o\nthree\n> edit.backspace\non⟦⟧othree",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n\n```\ntw⟧o\nthree\n```\n> edit.backspace\non⟦⟧\n```\nothree\n```",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one\n⟦⟧\n---\n> edit.type \"x\"\none\n\nx⟦⟧\n\n---",
                ViewMode::Hidden,
                "the blank lines aren't needed",
            ),
            (
                "one\n\n---⟦⟧\n> edit.type \"x\"\none\n\n---\n\nx⟦⟧",
                ViewMode::Hidden,
                "the blank lines aren't needed",
            ),
            (
                "```\n⟦⟧```\n> edit.type \"x\"\n```\nx⟦⟧```",
                ViewMode::Hidden,
                "only change the letters",
            ),
            (
                "one⟨cr⟩\n⟦⟧⟨cr⟩\n---\n> edit.type \"x\"\none⟨cr⟩\nx⟦⟧⟨cr⟩\n\n---",
                ViewMode::Hidden,
                "a line ending that doesn't match",
            ),
            (
                "- ⟦⟧one\n> edit.type \"x\"\n- x⟦⟧one&#32;two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧two\n> edit.type \" \"\none&#32;⟦⟧two",
                ViewMode::Hidden,
                "a space doesn't need a code",
            ),
            (
                "- on⟦e\n- tw⟧o\n- three\n> edit.backspace\n-    on⟦⟧o\n- three",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- **⟦one⟧**\n  - two\n> edit.backspace\n- **⟦⟧**\n  - two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one\n\n- ⟦⟧two\n> edit.backspace\none\n\n-⟦⟧two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "## ⟦⟧one\n> edit.backspace\n# ⟦⟧one",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- a\n  - ⟦⟧b\n    - c\n> edit.backspace\n- a\n\n⟦⟧b\n- c",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- a\n  - ⟦⟧b\n    - c\n> edit.backspace\n- a\n\n  ⟦⟧b\n\n  c",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- ⟦⟧one\n- two\n> edit.backspace\n⟦⟧one\n\n- two",
                ViewMode::Hidden,
                "the blank lines aren't needed",
            ),
            (
                "1. a\n2. ⟦⟧b\n3. c\n> edit.backspace\n1. a\n\n⟦⟧b\n1. c",
                ViewMode::Hidden,
                "the markers of the other items",
            ),
            (
                "- one\n- ⟦⟧\n- two\n> edit.backspace\n- one\n\n⟦⟧\n- two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "> ⟦⟧one\n>\n> two\n> edit.backspace\n⟦⟧one\n\ntwo",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "> ⟦⟧one\n>\n> two\n> edit.backspace\n⟦⟧one\n>\n> two",
                ViewMode::Hidden,
                "a blank line should leave the quote",
            ),
            (
                "**on⟦e** [two](a \"b\") three⟧\n> format.bold\n**on⟦e [two](a) three⟧**",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧two\n> edit.new_line\none\n⟦⟧two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "```\n⟦⟧\n```\n\ntwo\n> edit.type \"```\"\n```\n```⟦⟧\n```\n\ntwo",
                ViewMode::Hidden,
                "only change the letters",
            ),
            (
                "- [x] ⟦⟧one\n> edit.new_line\n- [x] \n- [ ] ⟦⟧one",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- [x] one⟦⟧\n> edit.new_line\n- [x] one\n- [x] ⟦⟧",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "> one⟦⟧\n> edit.new_line\n> one\n\n⟦⟧",
                ViewMode::Hidden,
                "a letter typed there should be in",
            ),
            (
                "- one\n- ⟦⟧\n> edit.new_line\n- one\n-\n- ⟦⟧",
                ViewMode::Hidden,
                "a letter typed there should be in",
            ),
            (
                "- o⟦⟧ne\n  - two\n> edit.new_line\n- o\n  - two\n- ⟦⟧ne",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "# o⟦⟧ne\n> edit.new_line\n# o\n\n# ⟦⟧ne",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- one\n  - ⟦two⟧\n  - three\n> edit.backspace\n- one\n- ⟦⟧\n  - three",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "x⟦⟧    one\n> edit.backspace\n    ⟦⟧one",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "on⟦e\n\n<div>\ntw⟧o\n> edit.backspace\non⟦⟧e\n\n<div>\ntwo",
                ViewMode::Hidden,
                "it should leave only the text that isn't selected",
            ),
            (
                "on⟦e\n\n<div>\ntw⟧o\n> edit.type \"x\"\non⟦⟧\n\no",
                ViewMode::Hidden,
                "it should leave only the text that isn't selected",
            ),
            (
                "# one\n\ntwo **three** four\n\n<div>\nfi⟦ve\n\nsi⟧x\n> edit.backspace\none\n\ntwo **three** four\n\n<div>\nfi⟦⟧\n\nx",
                ViewMode::Hidden,
                "other blocks are different",
            ),
            (
                "# one\n\ntwo **three** four\n\n<div>\nfi⟦ve\n\nsi⟧x\n> edit.backspace\n# one\n\ntwo three four\n\n<div>\nfi⟦⟧\n\nx",
                ViewMode::Hidden,
                "other blocks are different",
            ),
            (
                "# one\n\ntwo **three** four\n\n<div>\nfi⟦ve\n\nsi⟧x\n> edit.backspace\n# one\n\ntwo **three**four\n\n<div>\nfi⟦⟧\n\nx",
                ViewMode::Hidden,
                "other blocks are different",
            ),
            (
                "# one\n\ntwo **three** four\n\n<div>\nfi⟦ve\n\nsi⟧x\n> edit.backspace\n# one\n\ntwo⟦⟧ **three** four\n\n<div>\nfi\n\nx",
                ViewMode::Hidden,
                "the cursor is in the wrong place",
            ),
            (
                "# one\n\ntwo **three** four\n\n<div>\nfi⟦ve\n\nsi⟧x\n> edit.backspace\n# one\n\ntwo **three** four\n\n<div>\nf⟦⟧\n\nx",
                ViewMode::Hidden,
                "some of it is different",
            ),
            (
                "# one\n\ntwo **three** four\n\n<div>\nfi⟦ve\n\nsi⟧x\n> edit.backspace\n# one\n\ntwo **three** four\n\n<div>\nfi⟦⟧\n\n- x",
                ViewMode::Hidden,
                "the block beside it is different",
            ),
            (
                "one **two** th⟦ree\n\n<div>\nfo⟧ur\n> edit.backspace\none two th⟦⟧\n\nur",
                ViewMode::Hidden,
                "the text beside it is different",
            ),
            (
                "```\non⟦e\n```\n\n<div⟧ two\n> edit.backspace\n```\non⟦⟧\n two",
                ViewMode::Hidden,
                "the source became part of the code",
            ),
            (
                "one⟦⟧\n\n3. two\n4. three\n> edit.type \"x\"\nonex⟦⟧\n\n1. two\n2. three",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "3. two\n\none⟦⟧\n> edit.type \"x\"\n1. two\n\nonex⟦⟧",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one\n\n1. two\n1) thr⟦ee⟧\n> edit.backspace\none\n\n1. two\n1. thr⟦⟧",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧\n\n1. two\n1) three\n> edit.type \"x\"\nonex⟦⟧\n\n1. two\n1. three",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧\n\n| a |\n| -: |\n> edit.type \"x\"\nonex⟦⟧\n\n| a |\n| - |",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "one⟦⟧<!-- two --> three\n> edit.new_line\none\n\n⟦⟧<!-- two --> three",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "-   one\n-   ⟦⟧two\n> edit.backspace\n-   one\n\n⟦⟧  two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- one\n- ⟦⟧two\n> edit.backspace\n- one\n\n⟦⟧&#32;         two",
                ViewMode::Hidden,
                "it should show",
            ),
            (
                "- [ ]⟦⟧\n> edit.type \" \"\n- \\[ \\] ⟦⟧",
                ViewMode::Faded,
                "it should give",
            ),
            (
                "Shopping:\n-⟦⟧\n> edit.type \" \"\nShopping: ⟦⟧\n-",
                ViewMode::Faded,
                "it should give",
            ),
            (
                "a **⟦⟧one**\n> edit.type \" \"\na  ⟦⟧**one**",
                ViewMode::Faded,
                "it should give",
            ),
            (
                "**one⟦⟧** # two\n> edit.type \" \"\n**one** ⟦⟧ \\# two",
                ViewMode::Faded,
                "it should give",
            ),
            (
                "one⟦⟧\n\n```\ndef a:\n    b\n```\n> edit.type \"x\"\nonex⟦⟧\n\n```\ndef a:\nb\n```",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "one⟦⟧\n\n<div>\n  two\n</div>\n> edit.type \"x\"\nonex⟦⟧\n\n<div>\ntwo\n</div>",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "one⟦⟧\n\ntwo\n\n- a\n- b\n> edit.type \"x\"\nonex⟦⟧\n\ntwo\n\n  - a\n  - b",
                ViewMode::Hidden,
                "should still end with",
            ),
            (
                "a **b⟦⟧** c\n> edit.type \" \"\na **b ⟦⟧** c",
                ViewMode::Faded,
                "it should give",
            ),
            (
                "_a_ b⟦⟧\n> format.bold\n_a_ b⟦⟧\n> edit.type \"x\"\n*a* b**x⟦⟧**",
                ViewMode::Faded,
                "only the symbols of the formatting should change",
            ),
            (
                "> one⟦⟧\n> edit.line_break\n> one\n⟦⟧",
                ViewMode::Hidden,
                "should start with the symbols",
            ),
            (
                "> on⟦⟧e\n> edit.line_break\n> on\n⟦⟧e",
                ViewMode::Hidden,
                "should start with the symbols",
            ),
            (
                "- on⟦⟧e\n> edit.line_break\n- on\n⟦⟧e",
                ViewMode::Hidden,
                "should start with the symbols",
            ),
            (
                "one⟦⟧\n\n- a\n- b\n> edit.type \"x\"\nonex⟦⟧\n\n  - a\n  - b",
                ViewMode::Hidden,
                "should still end with",
            ),
        ] {
            let error = check(script, mode).expect_err(script).to_string();
            assert!(error.contains(reason), "{script}\n\n{error}");
        }
    }

    #[test]
    fn it_notices_a_command_that_should_have_worked() {
        let refuse = |draft: &str| {
            let script = format!("title\n\n{draft}\n> format.bold\n{draft}\n");
            let script = script::parse(&script).unwrap().remove(0);
            let (document, viewpoint) = script.before.open().unwrap();
            let step = Step {
                before: &document,
                after: &document,
                from: viewpoint.selection(),
                to: viewpoint.selection(),
                mode: ViewMode::Hidden,
            };
            let command = Command::Format(Format::Bold);
            Checker::default().check(&command, &step, Outcome::CannotFormat)
        };

        assert!(refuse("one⟦\"two\"⟧three").is_ok());
        let error = refuse("one⟦two⟧three").unwrap_err().to_string();
        assert_eq!(error, "it said no, but markdown can say it");
    }
}
