use std::{
    iter,
    panic::{self, AssertUnwindSafe},
};

use anyhow::{Error, Result, bail, ensure};
use fastrand::Rng;
use pliny_doc::{
    Command, Document, Format, Origin, Outcome, Position, Selection, ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    check::{Tally, state_before_substitution},
    script::{self, Action, Script, State, Step},
};

const STEPS: usize = 30;

const PIECES: &[&str] = &[
    "a",
    "word",
    " ",
    "\t",
    "\u{a0}",
    "é",
    "e\u{301}",
    "\u{301}",
    "日本語",
    "か\u{3099}",
    "👍🏽",
    "👨\u{200d}👩\u{200d}👧",
    "🇯🇵",
    "🇯",
    "\u{200d}",
    "\u{feff}",
    "\u{0}",
    "**",
    "- ",
    "> ",
    "> edit.undo",
    "> edit.type \"a\"",
    "⟦",
    "⟧",
    "⟨cr⟩",
    "⟨section⟩",
    "\\",
    "\"",
];

const MARKDOWN: &[&str] = &[
    "*",
    "_",
    "~~",
    "`",
    "``",
    "***",
    "**one** ",
    "*two*",
    "__three__",
    "_four_ ",
    "~~five~~",
    "`six`",
    "***seven***",
    "**eight *nine***",
    "[",
    "](a.md)",
    "[ten **eleven**](b.md)",
    "![twelve](c.png)",
    "[^1]",
    "[^1]: ",
    "https://example.com",
    "<b>",
    "&amp;",
    "\\*",
    "$",
    "|",
    "\n| a | *b* |\n| - | - |\n| **c** | `d` |\n",
    "\n\n",
    "# ",
    "1. ",
    "- [ ] ",
    "> - ",
    "```\n",
    "---\n",
    "\\\n",
    "    ",
    ".",
    "「重要」",
];

const LINE_BREAKS: &[&str] = &["\n", "\n", "\r\n", "\r\n", "\r", "\u{2028}"];

pub struct Failure {
    pub seed: u64,
    /// Repeats the failure when `pliny-cli scripts` runs it.
    pub script: String,
    pub error: Error,
}

/// Runs one sequence of random edits for each seed, and stops at the first that fails.
pub fn run(
    seeds: impl IntoIterator<Item = u64>,
    run_script: impl Fn(&Script) -> Result<Tally>,
) -> Result<Tally, Failure> {
    let mut tally = Tally::default();
    let check =
        |seed, start: &Draft, commands: &[RandomCommand]| check(seed, start, commands, &run_script);
    for seed in seeds {
        let (start, commands) = generate(seed).map_err(|error| Failure {
            seed,
            script: String::new(),
            error,
        })?;
        if let Ok(checked) = check(seed, &start, &commands) {
            tally.add(checked);
            continue;
        }
        let commands = shorten(commands, |commands| check(seed, &start, commands).is_err());
        if let Err((script, error)) = check(seed, &start, &commands) {
            return Err(Failure {
                seed,
                script,
                error,
            });
        }
    }
    Ok(tally)
}

/// Runs the commands as a printed script, and returns the script if it fails.
fn check(
    seed: u64,
    start: &Draft,
    commands: &[RandomCommand],
    run_script: impl Fn(&Script) -> Result<Tally>,
) -> Result<Tally, (String, Error)> {
    let mut model = Model::new(start.clone()).map_err(|error| (String::new(), error))?;
    let mut steps = Vec::new();
    for command in commands {
        // Shortening can leave a command that no longer fits the text.
        let Some(outcome) = model.run(command) else {
            continue;
        };
        let refused = (outcome == Outcome::CannotFormat).then_some(Action::Refused);
        steps.extend(
            iter::once(command.action())
                .chain(refused)
                .map(|action| Step {
                    line: 0,
                    action,
                    after: model.draft.state(),
                }),
        );
    }
    let script = Script {
        title: format!("random edits from seed {seed}"),
        before: start.state(),
        steps,
    };
    if script.steps.is_empty() {
        return Ok(Tally::default());
    }
    let printed = script.to_string();
    run_printed(&script, &printed, run_script).map_err(|error| (printed, error))
}

fn run_printed(
    script: &Script,
    printed: &str,
    run_script: impl Fn(&Script) -> Result<Tally>,
) -> Result<Tally> {
    let parsed = script::parse(printed)?;
    let [parsed] = parsed.as_slice() else {
        bail!("the printed script reads as {} scripts", parsed.len());
    };
    let contents = |script: &Script| -> Vec<(Option<Action>, State)> {
        let steps = script
            .steps
            .iter()
            .map(|step| (Some(step.action.clone()), step.after.clone()));
        [(None, script.before.clone())]
            .into_iter()
            .chain(steps)
            .collect()
    };
    ensure!(
        contents(parsed) == contents(script),
        "the printed script doesn't mean what it should"
    );
    panic::catch_unwind(AssertUnwindSafe(|| run_script(parsed)))
        .unwrap_or_else(|_| bail!("running the script panicked"))
}

/// Leaves out every command that isn't needed for the failure.
fn shorten<T: Clone>(mut commands: Vec<T>, fails: impl Fn(&[T]) -> bool) -> Vec<T> {
    loop {
        let shorter = (0..commands.len()).rev().find_map(|skipped| {
            let shorter: Vec<T> = commands
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != skipped)
                .map(|(_, command)| command.clone())
                .collect();
            fails(&shorter).then_some(shorter)
        });
        match shorter {
            Some(shorter) => commands = shorter,
            None => return commands,
        }
    }
}

#[derive(Clone)]
enum RandomCommand {
    Run(Command),
    Pause,
    Select(Position, Position),
    Change(Origin, Draft),
}

impl RandomCommand {
    fn action(&self) -> Action {
        match self {
            Self::Run(command) => Action::Run(command.clone()),
            Self::Pause => Action::Pause,
            Self::Select(..) => Action::Select,
            Self::Change(origin, _) => Action::Change(*origin),
        }
    }
}

fn generate(seed: u64) -> Result<(Draft, Vec<RandomCommand>)> {
    let rng = &mut Rng::with_seed(seed);
    // The document stores a long text in several parts, so some drafts need to be long. Most
    // are short, and so are the first ones, to keep a printed script readable.
    let most_pieces = if seed % 50 == 49 { 600 } else { 8 };
    let sections: Vec<Section> = (0..rng.usize(1..=3))
        .map(|_| {
            let has_byte_order_mark = rng.u8(..) < 50;
            let mut text = random_text(rng, most_pieces, true);
            if !has_byte_order_mark {
                // Opening a file takes this character at the start as its byte order mark.
                text = text.trim_start_matches('\u{feff}').into();
            }
            Section {
                has_byte_order_mark,
                text,
            }
        })
        .collect();
    let mut start = Draft {
        sections,
        start: Position {
            section: 0,
            offset: 0,
        },
        end: Position {
            section: 0,
            offset: 0,
        },
    };
    if let Some((from, to)) = start.random_selection(rng) {
        start.start = from;
        start.end = to;
    }

    let mut model = Model::new(start.clone())?;
    let mut commands = Vec::new();
    for _ in 0..STEPS {
        let command = random_command(rng, &model.draft);
        if let Some(command) = command
            && model.run(&command).is_some()
        {
            commands.push(command);
        }
    }
    // The last undo and the last redo have nothing left to do.
    commands.extend(model.undo.iter().map(|_| RandomCommand::Run(Command::Undo)));
    commands.push(RandomCommand::Run(Command::Undo));
    commands.extend(
        model
            .undo
            .iter()
            .chain(&model.redo)
            .map(|_| RandomCommand::Run(Command::Redo)),
    );
    commands.push(RandomCommand::Run(Command::Redo));
    Ok((start, commands))
}

fn random_command(rng: &mut Rng, draft: &Draft) -> Option<RandomCommand> {
    Some(match rng.u8(0..100) {
        0..27 => {
            let text = random_text(rng, 3, false);
            if text.is_empty() {
                return None;
            }
            RandomCommand::Run(Command::Type(text))
        }
        27..38 => RandomCommand::Run(Command::Backspace),
        38..45 => RandomCommand::Run(Command::Delete),
        45..51 => RandomCommand::Run(Command::NewLine),
        51..66 => RandomCommand::Run(Command::Format(rng.choice(Format::ALL)?)),
        66..69 => RandomCommand::Run(Command::View(rng.choice([
            ViewMode::Hidden,
            ViewMode::Hidden,
            ViewMode::Faded,
        ])?)),
        69..75 => RandomCommand::Run(Command::Undo),
        75..79 => RandomCommand::Run(Command::Redo),
        79..82 => RandomCommand::Pause,
        82..95 => {
            let (start, end) = draft.random_selection(rng)?;
            RandomCommand::Select(start, end)
        }
        _ => {
            let mut after = draft.clone();
            for _ in 0..rng.usize(1..=3) {
                let (start, end) = after.random_selection(rng)?;
                let text = random_text(rng, 2, true);
                after = after.replace(start, end, &text)?;
            }
            (after.start, after.end) = after.random_selection(rng)?;
            let origin = rng.choice([
                Origin::Command,
                Origin::Substitution,
                Origin::InputMethod,
                Origin::Outside,
            ])?;
            RandomCommand::Change(origin, after)
        }
    })
}

fn random_text(rng: &mut Rng, most_pieces: usize, with_line_breaks: bool) -> String {
    (0..rng.usize(0..=most_pieces))
        .filter_map(|_| {
            let pieces = match rng.u8(..) {
                0..60 if with_line_breaks => LINE_BREAKS,
                0..160 => MARKDOWN,
                _ => PIECES,
            };
            rng.choice(pieces).copied()
        })
        .collect()
}

#[derive(Clone, PartialEq, Eq)]
struct Section {
    has_byte_order_mark: bool,
    text: String,
}

/// The text and selection as plain strings, with none of `pliny-doc`'s own code.
#[derive(Clone, PartialEq, Eq)]
struct Draft {
    sections: Vec<Section>,
    start: Position,
    end: Position,
}

impl Draft {
    fn state(&self) -> State {
        let in_file = |position: Position| {
            let has_byte_order_mark = self
                .sections
                .get(position.section)
                .is_some_and(|section| section.has_byte_order_mark);
            let skipped = if has_byte_order_mark {
                '\u{feff}'.len_utf8()
            } else {
                0
            };
            Position {
                offset: position.offset.saturating_add(skipped),
                ..position
            }
        };
        let file_texts = self.sections.iter().map(|section| {
            let mark = if section.has_byte_order_mark {
                "\u{feff}"
            } else {
                ""
            };
            format!("{mark}{}", section.text)
        });
        State {
            file_texts: file_texts.collect(),
            file_selection: Selection {
                anchor: in_file(self.start),
                head: in_file(self.end),
            },
        }
    }

    fn random_position(&self, rng: &mut Rng) -> Option<Position> {
        let section = rng.choice(0..self.sections.len())?;
        let text = &self.sections.get(section)?.text;
        let offsets: Vec<usize> = (0..=text.len())
            .filter(|offset| text.is_char_boundary(*offset))
            .collect();
        let offset = rng.choice(offsets)?;
        Some(Position { section, offset })
    }

    fn random_selection(&self, rng: &mut Rng) -> Option<(Position, Position)> {
        let first = self.random_position(rng)?;
        if rng.bool() {
            return Some((first, first));
        }
        let second = self.random_position(rng)?;
        Some((first.min(second), first.max(second)))
    }

    fn holds(&self, position: Position) -> bool {
        self.sections
            .get(position.section)
            .is_some_and(|section| section.text.is_char_boundary(position.offset))
    }

    fn with_text_of(&self, document: &Document, selection: Selection) -> Option<Self> {
        let sections = self.sections.iter().enumerate().map(|(index, section)| {
            Some(Section {
                has_byte_order_mark: section.has_byte_order_mark,
                text: document.section_text(index)?,
            })
        });
        Some(Self {
            sections: sections.collect::<Option<_>>()?,
            start: selection.start(),
            end: selection.end(),
        })
    }

    /// Leaves the cursor after the new text.
    fn replace(&self, start: Position, end: Position, text: &str) -> Option<Self> {
        let mut sections = Vec::new();
        for (index, section) in self.sections.iter().enumerate() {
            let mut section = section.clone();
            if (start.section..=end.section).contains(&index) {
                let mut replaced = String::new();
                if index == start.section {
                    replaced.push_str(section.text.get(..start.offset)?);
                    replaced.push_str(text);
                }
                if index == end.section {
                    replaced.push_str(section.text.get(end.offset..)?);
                }
                section.text = replaced;
            }
            sections.push(section);
        }
        let cursor = Position {
            offset: start.offset.checked_add(text.len())?,
            ..start
        };
        Some(Self {
            sections,
            start: cursor,
            end: cursor,
        })
    }
}

/// The text comes from the document, which the checks look at when the script runs. What undo
/// and redo should do comes only from the drafts kept here.
struct Model {
    draft: Draft,
    document: Document,
    viewpoint: Viewpoint,
    /// The draft before and after each step.
    undo: Vec<(Draft, Draft)>,
    redo: Vec<(Draft, Draft)>,
    run: Option<Run>,
    /// Set once a command fails here. Running the script gives the error.
    has_failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Inserting,
    Deleting,
}

impl Model {
    fn new(draft: Draft) -> Result<Self> {
        let (document, viewpoint) = draft.state().open()?;
        Ok(Self {
            draft,
            document,
            viewpoint,
            undo: Vec::new(),
            redo: Vec::new(),
            run: None,
            has_failed: false,
        })
    }

    /// Returns `None`, and changes nothing, if the command doesn't fit the text.
    fn run(&mut self, command: &RandomCommand) -> Option<Outcome> {
        if self.has_failed {
            return None;
        }
        match command {
            RandomCommand::Run(Command::Undo) => {
                self.run = None;
                if let Some(step) = self.undo.pop() {
                    self.draft = step.0.clone();
                    self.redo.push(step);
                }
            }
            RandomCommand::Run(Command::Redo) => {
                self.run = None;
                if let Some(step) = self.redo.pop() {
                    self.draft = step.1.clone();
                    self.undo.push(step);
                }
            }
            RandomCommand::Run(Command::Type(text)) => {
                let keys = text.graphemes(true).map(|key| Command::Type(key.into()));
                return keys.map(|key| self.edit(&key)).last();
            }
            RandomCommand::Run(command) => return Some(self.edit(command)),
            RandomCommand::Pause => self.run = None,
            RandomCommand::Select(start, end) => {
                if !self.draft.holds(*start) || !self.draft.holds(*end) {
                    return None;
                }
                (self.draft.start, self.draft.end) = (*start, *end);
                self.run = None;
            }
            RandomCommand::Change(_, after) => {
                if after.sections == self.draft.sections {
                    return None;
                }
                self.record(after.clone(), None);
            }
        }
        Some(self.follow(&command.action()))
    }

    /// Does the same in the document.
    fn follow(&mut self, action: &Action) -> Outcome {
        let after = self.draft.state();
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            action.run(&mut self.document, &mut self.viewpoint, &after, None)
        }));
        match result {
            Ok(Ok(outcome)) => outcome,
            _ => {
                self.has_failed = true;
                Outcome::Done
            }
        }
    }

    fn edit(&mut self, command: &Command) -> Outcome {
        let outcome = self.follow(&Action::Run(command.clone()));
        let Some(after) = self
            .draft
            .with_text_of(&self.document, self.viewpoint.selection())
        else {
            self.has_failed = true;
            return outcome;
        };
        let run = match command {
            Command::Type(key) if !matches!(key.as_str(), "\n" | "\r" | "\r\n") => {
                Some(Run::Inserting)
            }
            Command::Backspace | Command::Delete => Some(Run::Deleting),
            Command::View(_) => return outcome,
            _ => None,
        };
        let was_cursor = self.draft.start == self.draft.end;
        let is_typing = matches!(command, Command::Type(_));
        if after.sections == self.draft.sections {
            self.draft = after;
            self.run = None;
            return outcome;
        }
        let typed = match state_before_substitution(&self.document) {
            Ok(Some((typed, selection))) if is_typing && was_cursor => {
                self.draft.with_text_of(&typed, selection)
            }
            _ => None,
        };
        if let Some(typed) = typed {
            self.record(typed, run);
            self.record(after, None);
        } else {
            self.record(after, run);
        }
        outcome
    }

    fn record(&mut self, after: Draft, run: Option<Run>) {
        let before = std::mem::replace(&mut self.draft, after.clone());
        self.redo.clear();
        match self.undo.last_mut() {
            Some((_, latest)) if run.is_some() && run == self.run => *latest = after,
            _ => self.undo.push((before, after)),
        }
        self.run = run;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_edits_change_only_the_intended_text_and_undo_exactly() {
        if let Err(failure) = run(0..130, Script::run) {
            panic!(
                "seed {}: {:#}\n\n{}",
                failure.seed, failure.error, failure.script
            );
        }
    }

    #[test]
    fn a_failure_gives_the_shortest_script_that_repeats_it() {
        let fails_at_backspace = |script: &Script| {
            let tally = script.run()?;
            let is_backspace = |step: &Step| step.action == Action::Run(Command::Backspace);
            ensure!(
                !script.steps.iter().any(is_backspace),
                "backspace is broken"
            );
            Ok(tally)
        };

        let failure = run(0..1000, fails_at_backspace).err().unwrap();

        assert_eq!(failure.error.to_string(), "backspace is broken");
        let [script] = &script::parse(&failure.script).unwrap()[..] else {
            panic!("this isn't one script:\n{}", failure.script);
        };
        assert_eq!(script.steps.len(), 1);
        assert!(fails_at_backspace(script).is_err());
    }

    #[test]
    fn a_panic_is_a_failure() {
        let failure = run(0..1, |_| panic!("on purpose")).err().unwrap();

        assert_eq!(failure.error.to_string(), "running the script panicked");
    }

    #[test]
    fn a_printed_script_has_to_pass_and_mean_the_same() {
        let parse = |file| script::parse(file).unwrap().remove(0);
        let right = "title\n\n⟦⟧a\n> edit.delete\n⟦⟧\n";
        let wrong = "title\n\n⟦⟧a\n> edit.delete\n⟦⟧a\n";
        let result = |script, printed| {
            run_printed(&parse(script), printed, Script::run).map_err(|error| error.to_string())
        };

        assert!(result(right, right).is_ok());
        assert!(result(wrong, wrong).unwrap_err().contains("should give"));
        for other in [
            wrong,
            "title\n\n⟦⟧b\n> edit.delete\n⟦⟧\n",
            "title\n\n⟦⟧a\n> test.change \"command\"\n⟦⟧\n",
            "title\n\n⟦⟧a\n> edit.delete\n⟦⟧\n> test.pause\n⟦⟧\n",
        ] {
            let error = result(right, other).unwrap_err();
            assert!(error.contains("doesn't mean"), "{error}");
        }
    }

    #[test]
    fn a_seed_always_gives_the_same_edits() {
        let printed = |seed| {
            let (start, commands) = generate(seed).unwrap();
            let actions: Vec<_> = commands
                .iter()
                .map(|command| command.action().to_string())
                .collect();
            (start.state().to_string(), actions)
        };

        assert_eq!(printed(3), printed(3));
        assert_ne!(printed(3), printed(4));
    }

    #[test]
    fn shortening_keeps_only_the_commands_that_matter() {
        let fails = |numbers: &[i32]| numbers.contains(&2) && numbers.contains(&5);

        assert_eq!(shorten(vec![1, 2, 3, 4, 5, 6], fails), [2, 5]);
    }
}
