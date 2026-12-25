use std::{fmt, ops::Range};

use anyhow::{Context as _, Result, bail, ensure};
use pliny_doc::{
    BlockKind, Command, ContainerKind, Document, Format, Formats, Link, Outcome, Position, RunKind,
    Selection, ViewBlock, ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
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
#[derive(Default)]
pub struct Checker {
    /// What the next letter should be formatted with, if the text around it doesn't say.
    next: Option<Formats>,
    pub tally: Tally,
}

impl Checker {
    /// Call this when something other than a command moves the cursor.
    pub fn forget_formats(&mut self) {
        self.next = None;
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
        let step = Step {
            before: &before,
            after: document,
            from: from.selection(),
            to: viewpoint.selection(),
            mode: from.mode(),
        };
        self.check(command, &step, outcome)?;
        ensure!(
            viewpoint.mode() == step.mode || matches!(command, Command::View(_)),
            "it changed the view mode"
        );
        Ok(outcome)
    }

    fn check(&mut self, command: &Command, step: &Step<'_>, outcome: Outcome) -> Result<()> {
        match command {
            Command::Undo | Command::Redo => {
                if !step.changed_nothing() {
                    self.forget_formats();
                }
                Ok(())
            }
            Command::View(_) => {
                ensure!(step.changed_nothing(), "it changed the draft");
                Ok(())
            }
            Command::Format(format) if step.from.is_cursor() => {
                ensure!(step.changed_nothing(), "it changed the draft");
                self.toggle_typing_format(*format, step, outcome)
            }
            Command::Format(format) => self.check_format(*format, step, outcome),
            Command::Type(_) | Command::NewLine | Command::Backspace | Command::Delete => {
                self.check_edit(command, step)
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
        let mut blocks = screen.blocks_in(&(offset..offset))?;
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
            let is_right = screen::miss(&intended, &(0..0), &after.letters, false)
                == Some(Miss::Nothing)
                && before.kinds().eq(after.kinds());
            ensure!(is_right, "{}", difference(&intended, after));
            let blocks = before.faded()?.blocks().iter();
            let has_change = |block: &&ViewBlock| {
                let mut letters = before.letters.iter().enumerate();
                letters.any(|(index, letter)| {
                    selected.contains(&index)
                        && counts(letter)
                        && block.source.start <= letter.source.start
                        && letter.source.end <= block.source.end
                })
            };
            let changed: Vec<bool> = blocks.clone().map(|block| has_change(&block)).collect();
            let blocks_after = after.faded()?.blocks().iter();
            for ((old, new), has_changed) in blocks.zip(blocks_after).zip(changed) {
                ensure!(
                    has_changed || old.text == new.text,
                    "it changed a block that isn't selected, from {:?} to {:?}",
                    old.text,
                    new.text
                );
            }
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
            Command::Type(_) | Command::NewLine => step.before.line_ending(step.from.start())?,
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
            let is_first = section == step.from.start().section;
            let mut removed = step.selected(section)?;
            let mut mode = step.mode;
            if step.from.is_cursor() && key.is_empty() {
                let is_backspace = *command == Command::Backspace;
                match character_beside(&before, removed.start, is_backspace, mode)? {
                    Some(beside) => removed = beside,
                    None => {
                        // The symbols that start a block go like other text.
                        removed = beside_in_source(&before.text, removed.start, is_backspace)?;
                        mode = ViewMode::Faded;
                    }
                }
            }
            let mut edit = Edit {
                typed: if is_first { key } else { "" },
                is_line_break: is_first && matches!(key, "\n" | "\r\n"),
                removed,
                mode,
                is_plain: false,
                selected: 0..0,
                before,
            };
            edit.selected = edit.removed.clone();
            edit.is_plain = edit.is_plain()?;
            if mode == ViewMode::Hidden && !edit.is_plain {
                edit.leave_line_endings_whole();
            }
            let to = is_first.then_some(step.to.head.offset);
            let next = self.check_replacement(&edit, step, section, to)?;
            if is_first {
                let after = Screen::new(step.after, section)?;
                let (around, _) = around(&after, step.to.head.offset, step.mode)?;
                self.next = next.filter(|next| *next != around);
            }
        }
        Ok(())
    }

    /// Returns what to type with next, unless the text around the cursor decides.
    fn check_replacement(
        &mut self,
        edit: &Edit<'_>,
        step: &Step<'_>,
        section: usize,
        cursor: Option<usize>,
    ) -> Result<Option<Formats>> {
        let after = Screen::new(step.after, section)?;
        let before = &edit.before;
        let removed = edit.removed_letters();
        let mut replaced = before
            .letters
            .iter()
            .skip(removed.start)
            .take(removed.len());
        let replaced = replaced.find(|letter| !letter.is_space());
        let (formats_around, link) = around(before, edit.removed.start, edit.mode)?;
        let formats = replaced.map(|letter| letter.formats).or(self.next);
        let formats = formats.unwrap_or(formats_around);
        if edit.is_literal(self.next)? {
            let plain = edit.plain(edit.removed.clone());
            ensure!(
                after.text == plain,
                "it should give {plain:?} but it gives {:?}",
                after.text
            );
            let place = edit.removed.start.saturating_add(edit.typed.len());
            ensure_cursor(cursor, place)?;
            let removed = before.text.get(edit.removed.clone()).unwrap_or("");
            let keeps_formats = removed.is_empty()
                || edit.typed.is_empty() && removed.chars().all(char::is_whitespace);
            return Ok(self.next.filter(|_| keeps_formats));
        }
        if edit.is_plain {
            let is_right = |removed: Range<usize>| {
                let place = removed.start.saturating_add(edit.typed.len());
                after.text == edit.plain(removed) && cursor.is_none_or(|cursor| cursor == place)
            };
            let is_right = if edit.removed.is_empty() {
                let mut places = edit.places()?.into_iter();
                places.any(|place| is_right(place..place))
            } else {
                is_right(edit.removed.clone())
            };
            ensure!(
                is_right,
                "it should only change the letters, but it gives {:?} with the cursor at {cursor:?}",
                after.text
            );
            return Ok(Some(formats));
        }

        count(&mut self.tally.edits);
        let link = match before.letters.get(removed.start) {
            Some(first) if !removed.is_empty() => first.link.clone(),
            _ => link,
        };
        let mut intent = edit.intent(formats, link)?;
        let raw = edit.raw_results()?;
        intent.can_become_literal = raw.iter().any(|raw| {
            let mut pairs = intent.letters.iter().zip(&raw.screen.letters);
            pairs.any(|(intended, actual)| {
                intended.kind == LetterKind::Text && actual.kind == LetterKind::Literal
            })
        });
        let state = State {
            screen: &after,
            cursor,
        };
        let Err(error) = self.check_letters(edit, &intent, &raw, &state) else {
            return Ok(Some(formats));
        };
        // Typing the last symbol of some formatting hides its symbols.
        let Some((typed, selection)) = state_before_substitution(step.before, step.after)?
            .filter(|_| cursor.is_some() && step.mode == ViewMode::Hidden)
        else {
            return Err(error);
        };
        let typed = Screen::new(&typed, section)?;
        let state = State {
            screen: &typed,
            cursor: Some(selection.head.offset),
        };
        self.check_letters(edit, &intent, &raw, &state)
            .context("undoing the formatting should show the symbols")?;
        check_substitution(&intent, &raw, &after, step.to.head)?;
        count(&mut self.tally.substitutions);
        Ok(Some(formats))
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
        let miss = intent.miss(edit, after);
        let is_raw = raw.iter().any(|raw| raw.screen.text == after.text);
        let works: Vec<&str> = raw
            .iter()
            .filter(|raw| raw.only_letters)
            .filter(|raw| intent.miss(edit, &raw.screen) == Some(Miss::Nothing))
            .map(|raw| raw.screen.text.as_str())
            .collect();
        ensure!(
            works.is_empty() || is_raw,
            "it should only change the letters, which gives {works:?}, but it gives {:?}",
            after.text
        );
        if miss.is_none() {
            let is_right = |raw: &&Raw| {
                raw.screen.text == after.text
                    && state.cursor.is_none_or(|cursor| cursor == raw.cursor)
            };
            ensure!(
                raw.iter().any(|raw| is_right(&raw)),
                "{}",
                difference(&intent.letters, after)
            );
        } else if let Some(cursor) = state.cursor {
            let typed = intent.near.end.checked_sub(1);
            let typed = typed.filter(|_| !edit.typed.is_empty());
            let typed = typed.and_then(|typed| after.letters.get(typed));
            match typed.filter(|_| edit.mode == ViewMode::Faded) {
                Some(typed) => ensure_cursor(state.cursor, typed.source.end)?,
                None => {
                    let index = after.index_at(cursor);
                    ensure!(
                        index == intent.near.end,
                        "the cursor should be after {} letters, but it's after {index}, at \
                         {cursor} in {:?}",
                        intent.near.end,
                        after.text
                    );
                }
            }
        }
        if miss != Some(Miss::Nothing) {
            let miss_of = |screen: &Screen| intent.miss(edit, screen);
            let letters = &intent.letters;
            let better = search::find_better(&edit.before, letters, &intent.near, miss, miss_of)?;
            if let Some(better) = better {
                bail!("{}\n\nand {better:?} is better", difference(letters, after));
            }
        }
        match miss {
            Some(Miss::Nothing) => {}
            Some(Miss::Punctuation) => count(&mut self.tally.punctuation),
            Some(Miss::Typed) => count(&mut self.tally.unformatted),
            Some(Miss::Letters) => count(&mut self.tally.others),
            None => count(&mut self.tally.reinterpreted),
        }
        if !is_raw {
            count(&mut self.tally.rewritten);
        }
        Ok(())
    }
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
    /// Whether the selected symbols stay too.
    only_letters: bool,
}

/// What a key press does to one section.
struct Edit<'a> {
    before: Screen,
    typed: &'a str,
    is_line_break: bool,
    /// Where the selection is exactly.
    selected: Range<usize>,
    /// The same, without splitting Windows line endings in hidden mode.
    removed: Range<usize>,
    mode: ViewMode,
    /// Whether the text around can't hold formatting, as in a code block.
    is_plain: bool,
}

impl Edit<'_> {
    fn is_blank(&self) -> bool {
        self.typed.chars().all(char::is_whitespace)
    }

    /// Whether the writer edits the source itself, as in faded mode, where the symbols show.
    fn is_literal(&self, next: Option<Formats>) -> Result<bool> {
        let offset = self.removed.start;
        let is_inside_symbol = || -> Result<bool> {
            let mut runs = self
                .before
                .faded()?
                .blocks()
                .iter()
                .flat_map(|block| &block.runs);
            Ok(runs.any(|run| {
                run.kind == RunKind::Symbol && run.source.start < offset && offset < run.source.end
            }))
        };
        Ok(self.mode == ViewMode::Faded
            && (!self.removed.is_empty()
                || self.typed.is_empty()
                || self.is_line_break
                || next.is_none() && !self.is_blank()
                || is_inside_symbol()?))
    }

    fn is_plain(&self) -> Result<bool> {
        let blocks: Vec<&ViewBlock> = self.before.blocks_in(&self.removed)?.collect();
        let count = self.before.faded()?.blocks().len();
        let is_everything = self.removed == (0..self.before.text.len()) && count > 1;
        let is_cell = |block: &&ViewBlock| matches!(block.kind, BlockKind::TableCell { .. });
        Ok(is_everything
            || blocks.len() > 1 && blocks.iter().any(is_cell)
            || blocks
                .iter()
                .any(|block| !screen::holds_formatting(&block.kind)))
    }

    /// A Windows line ending is one character on screen, so nothing can start or end inside it.
    fn leave_line_endings_whole(&mut self) {
        for offset in [&mut self.removed.start, &mut self.removed.end] {
            if is_inside_line_ending(&self.before.text, *offset) {
                *offset = offset.saturating_add(1);
            }
        }
    }

    fn removed_letters(&self) -> Range<usize> {
        let start = self.before.index_at(self.removed.start);
        start..self.before.index_at(self.removed.end).max(start)
    }

    fn plain(&self, removed: Range<usize>) -> String {
        let text = &self.before.text;
        let (start, end) = (text.get(..removed.start), text.get(removed.end..));
        [start.unwrap_or(""), self.typed, end.unwrap_or("")].concat()
    }

    /// The places in the source that look the same as where the edit starts.
    fn places(&self) -> Result<Vec<usize>> {
        let before = &self.before;
        let start = self.removed.start;
        let is_in_table_rule = before
            .blocks_in(&(start..start))?
            .any(|block| block.kind == BlockKind::TableRule);
        if self.mode == ViewMode::Faded || is_in_table_rule {
            return Ok(vec![start]);
        }
        let place = before.view.screen_position(start);
        let is_same = |offset: &usize| {
            before.text.is_char_boundary(*offset)
                && !is_inside_line_ending(&before.text, *offset)
                && (self.is_plain || !before.is_after_escape(*offset))
                && before.view.screen_position(*offset) == place
        };
        Ok((0..=before.text.len()).filter(is_same).collect())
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
        let faded = before.faded()?;
        let source_of = |letter: &Letter| {
            if letter.kind == LetterKind::BlockBreak {
                let start = before.content_at(faded, letter.source.start).end;
                return start..before.content_at(faded, letter.source.end).start;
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
        let mut push = |text: &str, place: usize, only_letters: bool| -> Result<()> {
            results.push(Raw {
                screen: Screen::of_text(text)?,
                cursor: place.saturating_add(self.typed.len()),
                only_letters,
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
            push(&text, place, true)?;
        } else {
            for place in self.places()? {
                push(&self.plain(place..place), place, true)?;
            }
        }
        if !self.selected.is_empty() {
            for removed in [&self.selected, &self.removed] {
                push(&self.plain(removed.clone()), removed.start, false)?;
            }
        }
        Ok(results)
    }

    fn intent(&self, formats: Formats, link: Option<(usize, Link)>) -> Result<Intent> {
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
            source: 0..0,
        };
        let typed: Vec<Letter> = if self.is_line_break {
            vec![new("\n", LetterKind::BlockBreak)]
        } else {
            let characters = self.typed.chars();
            characters
                .map(|typed| new(typed.encode_utf8(&mut [0; 4]), LetterKind::Text))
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
        let near = removed.start..removed.start.saturating_add(typed.len());
        let typed = typed.into_iter().map(|letter| Letter {
            kind: if is_in_literal {
                LetterKind::Cut
            } else {
                letter.kind
            },
            ..letter
        });
        let letters: Vec<Letter> = before
            .letters
            .iter()
            .take(removed.start)
            .map(rest)
            .chain(typed)
            .chain(before.letters.iter().skip(removed.end).map(rest))
            .collect();

        let blocks: Vec<&ViewBlock> = before.blocks_in(&self.removed)?.collect();
        let all = before.faded()?.blocks();
        let removes_break = before
            .letters
            .iter()
            .skip(removed.start)
            .take(removed.len())
            .any(|letter| letter.shown == "\n");
        let was_blank = is_on_blank_line(&before.letters, removed.start);
        let is_blank = is_on_blank_line(&letters, near.start);
        let first = blocks.first().context("the edit is in no block")?;
        let last = blocks.last().context("the edit is in no block")?;
        let first = all
            .iter()
            .take_while(|block| block.source.end < first.source.end)
            .count();
        let last = all
            .iter()
            .take_while(|block| block.source.end < last.source.end)
            .count();
        // Text can join the paragraphs above and below when it's no longer apart from them.
        let is_cell = all
            .get(first)
            .is_some_and(|first| matches!(first.kind, BlockKind::TableCell { .. }));
        let is_apart = !is_cell && (was_blank || self.is_line_break);
        let beside = usize::from(removes_break || is_apart);
        let first = first.saturating_sub(beside);
        let last = last.saturating_add(beside).min(all.len().saturating_sub(1));
        let source = |index: usize| all.get(index).map(|block| block.source.clone());
        let touched = source(first).context("the edit is in no block")?.start
            ..source(last).context("the edit is in no block")?.end;
        let kinds = |blocks: &[ViewBlock]| -> usize {
            blocks
                .iter()
                .filter(|block| block.kind != BlockKind::TableRule)
                .count()
        };
        Ok(Intent {
            letters,
            near,
            touched,
            blocks_before: kinds(all.get(..first).unwrap_or(&[])),
            blocks_after: kinds(all.get(last.saturating_add(1)..).unwrap_or(&[])),
            can_become_literal: false,
            keeps_blocks: !self.is_line_break && !removes_break && !was_blank && !is_blank,
        })
    }
}

/// What an edit should lead to.
struct Intent {
    letters: Vec<Letter>,
    /// The letters that are new.
    near: Range<usize>,
    /// The blocks that may change, in the source before the edit.
    touched: Range<usize>,
    blocks_before: usize,
    blocks_after: usize,
    keeps_blocks: bool,
    /// Whether the change alone turns some text into raw HTML or math, which looks the same.
    can_become_literal: bool,
}

impl Intent {
    /// Whether an edit that adds or removes blocks can leave this one.
    fn can_have(&self, before: &Screen, block: &ViewBlock) -> bool {
        let kinds = |block: &ViewBlock| -> Vec<ContainerKind> {
            let containers = block.containers.iter();
            containers.map(|container| container.kind.clone()).collect()
        };
        let containers = kinds(block);
        let is_plain = matches!(block.kind, BlockKind::Paragraph | BlockKind::Blank);
        // Text right under a table becomes a row of it.
        let above = self.blocks_before.checked_sub(1);
        let above = above.and_then(|above| before.view.blocks().get(above));
        let is_table = |block: &&ViewBlock| matches!(block.kind, BlockKind::TableCell { .. });
        if let Some(cell) = above.filter(is_table)
            && is_table(&block)
            && kinds(cell) == containers
        {
            return true;
        }
        let mut changed = before.view.blocks().iter().filter(|block| {
            self.touched.start <= block.source.start && block.source.end <= self.touched.end
        });
        changed
            .any(|old| (is_plain || old.kind == block.kind) && kinds(old).starts_with(&containers))
    }

    fn miss(&self, edit: &Edit<'_>, after: &Screen) -> Option<Miss> {
        let before = &edit.before;
        let start = before.text.get(..self.touched.start)?;
        let end = before.text.get(self.touched.end..)?;
        let rest = after.text.strip_prefix(start)?;
        rest.strip_suffix(end)?;
        let (old, new) = (before.view.blocks().len(), after.view.blocks().len());
        let scene_breaks = |screen: &Screen| {
            let kinds = screen.kinds();
            kinds
                .filter(|(kind, _)| **kind == BlockKind::SceneBreak)
                .count()
        };
        let is_same = if self.keeps_blocks {
            before.kinds().eq(after.kinds())
        } else if scene_breaks(after) > scene_breaks(before) {
            false
        } else {
            let (first, last) = (self.blocks_before, self.blocks_after);
            let count = new.saturating_sub(first).saturating_sub(last);
            let mut changed = after.view.blocks().iter().skip(first).take(count);
            first.saturating_add(last) <= old.min(new)
                && changed.all(|block| self.can_have(before, block))
                && before.kinds().take(first).eq(after.kinds().take(first))
                && before
                    .kinds()
                    .rev()
                    .take(last)
                    .eq(after.kinds().rev().take(last))
        };
        let miss = screen::miss(
            &self.letters,
            &self.near,
            &after.letters,
            self.can_become_literal,
        );
        miss.filter(|_| is_same)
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
        if is_right(before) == Some(Miss::Nothing) {
            continue;
        }
        let miss = Some(Miss::Punctuation);
        if search::find_better(before, &letters, &near, miss, is_right)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_on_blank_line(letters: &[Letter], index: usize) -> bool {
    let (before, after) = letters.split_at_checked(index).unwrap_or((letters, &[]));
    let is_in_line = |letter: &&Letter| letter.shown != "\n";
    let line = before.iter().rev().take_while(is_in_line);
    line.chain(after.iter().take_while(is_in_line))
        .all(Letter::is_space)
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
        let block = screen.blocks_in(&(offset..offset))?.next();
        let runs = block.map_or(&[][..], |block| &block.runs);
        let run = runs.iter().rfind(|run| run.source.end <= offset);
        let link = block.zip(run).and_then(|(block, run)| {
            let link = run.link?;
            Some((link, block.links.get(link)?.clone()))
        });
        return Ok((run.map_or(Formats::default(), |run| run.formats), link));
    }
    let is_table_rule = screen
        .blocks_in(&(offset..offset))?
        .next()
        .is_some_and(|block| block.kind == BlockKind::TableRule);
    if is_table_rule {
        return Ok((Formats::default(), None));
    }
    let place = screen.view.screen_position(offset);
    let index = screen.index_at(offset);
    let in_block =
        |letter: &&Letter| letter.block == place.block && letter.kind != LetterKind::BlockBreak;
    let before = index
        .checked_sub(1)
        .and_then(|index| screen.letters.get(index));
    let before = before.filter(in_block);
    let after = screen.letters.get(index).filter(in_block);
    let pair = before.zip(after);
    let is_in_code = pair.is_some_and(|(before, after)| {
        after.is_code() && before.is_code() && before.source.end == after.source.start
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

/// What Backspace or Delete should remove with nothing selected, as a range of the source.
///
/// Returns `None` where symbols that start a block are in the way, and in blocks that can't hold
/// formatting.
fn character_beside(
    screen: &Screen,
    offset: usize,
    is_before: bool,
    mode: ViewMode,
) -> Result<Option<Range<usize>>> {
    if mode == ViewMode::Faded {
        return beside_in_source(&screen.text, offset, is_before).map(Some);
    }
    let faded = screen.faded()?;
    let blocks = faded.blocks();
    let index = blocks
        .iter()
        .take_while(|block| block.source.end < offset)
        .count();
    let block = blocks.get(index).context("the cursor is in no block")?;
    if !screen::holds_formatting(&block.kind) {
        return Ok(None);
    }
    let place = screen.view.screen_position(offset);
    let shown = screen.view.blocks().get(place.block);
    let (before, after) = shown
        .and_then(|block| block.text.split_at_checked(place.offset))
        .context("the cursor is inside a character")?;
    let character = if is_before {
        before.graphemes(true).next_back()
    } else {
        after.graphemes(true).next()
    };
    let Some(character) = character else {
        let is_cell = |block: &ViewBlock| matches!(block.kind, BlockKind::TableCell { .. });
        let previous = index.checked_sub(1).and_then(|index| blocks.get(index));
        let next = blocks.get(index.saturating_add(1));
        let beside = if is_before { previous } else { next };
        if is_cell(block) || beside.is_some_and(is_cell) {
            return Ok(Some(offset..offset));
        }
        let (start, end) = (block.source.start, block.source.end);
        if !is_before {
            return Ok(Some(end..next.map_or(end, |next| next.source.start)));
        }
        let content = screen.content_at(faded, end);
        let has_own_symbols = content.start != start;
        let beside = previous.map_or(start, |previous| previous.source.end)..start;
        return Ok((!has_own_symbols).then_some(beside));
    };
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
        left = left.saturating_sub(letter.shown.len());
        let source = letter.source.clone();
        range = Some(range.map_or(source.clone(), |range| {
            range.start.min(source.start)..range.end.max(source.end)
        }));
    }
    Ok(range)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script;

    /// Checks a script of one command as if the editor had given what the script says.
    fn check(script: &str, mode: ViewMode) -> Result<()> {
        let script = script::parse(&format!("title\n\n{script}\n"))?.remove(0);
        let script::Action::Run(command) = &script.steps[0].action else {
            bail!("the script has to run a command");
        };
        let (before, from) = script.before.open()?;
        let (after, to) = script.steps[0].after.open()?;
        let step = Step {
            before: &before,
            after: &after,
            from: from.selection(),
            to: to.selection(),
            mode,
        };
        Checker::default().check(command, &step, Outcome::Done)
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
        ] {
            check(script, mode).unwrap();
        }
    }

    #[test]
    fn it_notices_a_wrong_result() {
        for (script, mode, reason) in [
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
                "one⟦⟧ _two_\n> edit.type \"x\"\nonex⟦⟧ *two*",
                ViewMode::Hidden,
                "only change the letters",
            ),
            (
                "one⟦⟧ two\n> edit.type \"x\"\nonex⟦⟧ too",
                ViewMode::Hidden,
                "which gives",
            ),
            (
                "one⟦⟧\n\n_two_\n> edit.type \"x\"\nonex⟦⟧\n\n*two*",
                ViewMode::Hidden,
                "only change the letters",
            ),
            (
                "one⟦⟧\n⟨section⟩\ntwo\n> edit.type \"x\"\nonex⟦⟧\n⟨section⟩\ntwo\\.",
                ViewMode::Hidden,
                "it changed section 1",
            ),
            (
                "__a__\n\n⟦b⟧\n> format.bold\n**a**\n\n**⟦b⟧**",
                ViewMode::Hidden,
                "it changed a block that isn't selected",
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
