use std::panic::{self, AssertUnwindSafe};

use anyhow::{Error, Result, bail, ensure};
use fastrand::Rng;
use pliny_doc::{Command, Origin, Position, Selection};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::script::{self, Action, Script, State, Step};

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
    run_script: impl Fn(&Script) -> Result<()>,
) -> Result<(), Failure> {
    let check =
        |seed, start: &Draft, commands: &[RandomCommand]| check(seed, start, commands, &run_script);
    for seed in seeds {
        let (start, commands) = generate(seed);
        if check(seed, &start, &commands).is_ok() {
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
    Ok(())
}

/// Runs the commands as a printed script, and returns the script if it fails.
fn check(
    seed: u64,
    start: &Draft,
    commands: &[RandomCommand],
    run_script: impl Fn(&Script) -> Result<()>,
) -> Result<(), (String, Error)> {
    let mut model = Model::new(start.clone());
    let mut steps = Vec::new();
    for command in commands {
        // Shortening can leave a command that no longer fits the text.
        if model.run(command).is_none() {
            continue;
        }
        steps.push(Step {
            line: 0,
            action: command.action(),
            after: model.draft.state(),
        });
    }
    let script = Script {
        title: format!("random edits from seed {seed}"),
        before: start.state(),
        steps,
    };
    if script.steps.is_empty() {
        return Ok(());
    }
    let printed = script.to_string();
    run_printed(&script, &printed, run_script).map_err(|error| (printed, error))
}

fn run_printed(
    script: &Script,
    printed: &str,
    run_script: impl Fn(&Script) -> Result<()>,
) -> Result<()> {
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
    Type(String),
    NewLine,
    Backspace,
    Delete,
    Undo,
    Redo,
    Pause,
    Select(Position, Position),
    Change(Origin, Draft),
}

impl RandomCommand {
    fn action(&self) -> Action {
        match self {
            Self::Type(text) => Action::Run(Command::Type(text.clone())),
            Self::NewLine => Action::Run(Command::NewLine),
            Self::Backspace => Action::Run(Command::Backspace),
            Self::Delete => Action::Run(Command::Delete),
            Self::Undo => Action::Run(Command::Undo),
            Self::Redo => Action::Run(Command::Redo),
            Self::Pause => Action::Pause,
            Self::Select(..) => Action::Select,
            Self::Change(origin, _) => Action::Change(*origin),
        }
    }
}

fn generate(seed: u64) -> (Draft, Vec<RandomCommand>) {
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

    let mut model = Model::new(start.clone());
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
    commands.extend(model.undo.iter().map(|_| RandomCommand::Undo));
    commands.push(RandomCommand::Undo);
    commands.extend(
        model
            .undo
            .iter()
            .chain(&model.redo)
            .map(|_| RandomCommand::Redo),
    );
    commands.push(RandomCommand::Redo);
    (start, commands)
}

fn random_command(rng: &mut Rng, draft: &Draft) -> Option<RandomCommand> {
    Some(match rng.u8(0..100) {
        0..30 => {
            let text = random_text(rng, 3, false);
            if text.is_empty() {
                return None;
            }
            RandomCommand::Type(text)
        }
        30..45 => RandomCommand::Backspace,
        45..55 => RandomCommand::Delete,
        55..62 => RandomCommand::NewLine,
        62..72 => RandomCommand::Undo,
        72..78 => RandomCommand::Redo,
        78..82 => RandomCommand::Pause,
        82..92 => {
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
            let pieces = if with_line_breaks && rng.u8(..) < 70 {
                LINE_BREAKS
            } else {
                PIECES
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

struct Model {
    draft: Draft,
    /// The draft before and after each step.
    undo: Vec<(Draft, Draft)>,
    redo: Vec<(Draft, Draft)>,
    run: Option<Run>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Inserting,
    Deleting,
}

impl Model {
    fn new(draft: Draft) -> Self {
        Self {
            draft,
            undo: Vec::new(),
            redo: Vec::new(),
            run: None,
        }
    }

    /// Returns `None`, and changes nothing, if the command doesn't fit the text.
    fn run(&mut self, command: &RandomCommand) -> Option<()> {
        let Draft { start, end, .. } = self.draft;
        let text = &self.draft.sections.get(start.section)?.text;
        match command {
            RandomCommand::Type(typed) => {
                let after = self.draft.replace(start, end, typed)?;
                self.record(after, Some(Run::Inserting));
            }
            RandomCommand::NewLine => {
                let line_break = text
                    .get(..start.offset)?
                    .rfind('\n')
                    .or_else(|| text.find('\n'));
                let ending = match line_break {
                    Some(line_break) if text.get(..line_break)?.ends_with('\r') => "\r\n",
                    _ => "\n",
                };
                let after = self.draft.replace(start, end, ending)?;
                self.record(after, None);
            }
            RandomCommand::Backspace | RandomCommand::Delete => {
                let (mut from, mut to) = (start, end);
                if start == end {
                    let (before, after) = text.split_at_checked(start.offset)?;
                    if matches!(command, RandomCommand::Backspace) {
                        let character = before.graphemes(true).next_back().unwrap_or("");
                        from.offset = from.offset.checked_sub(character.len())?;
                    } else {
                        let character = after.graphemes(true).next().unwrap_or("");
                        to.offset = to.offset.checked_add(character.len())?;
                    }
                }
                let after = self.draft.replace(from, to, "")?;
                if after.sections == self.draft.sections {
                    self.draft = after;
                    self.run = None;
                } else {
                    self.record(after, Some(Run::Deleting));
                }
            }
            RandomCommand::Undo => {
                self.run = None;
                if let Some(step) = self.undo.pop() {
                    self.draft = step.0.clone();
                    self.redo.push(step);
                }
            }
            RandomCommand::Redo => {
                self.run = None;
                if let Some(step) = self.redo.pop() {
                    self.draft = step.1.clone();
                    self.undo.push(step);
                }
            }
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
        Some(())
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
        if let Err(failure) = run(0..1000, Script::run) {
            panic!(
                "seed {}: {:#}\n\n{}",
                failure.seed, failure.error, failure.script
            );
        }
    }

    #[test]
    fn a_failure_gives_the_shortest_script_that_repeats_it() {
        let fails_at_backspace = |script: &Script| {
            script.run()?;
            let is_backspace = |step: &Step| step.action == Action::Run(Command::Backspace);
            ensure!(
                !script.steps.iter().any(is_backspace),
                "backspace is broken"
            );
            Ok(())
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

        assert_eq!(result(right, right), Ok(()));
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
            let (start, commands) = generate(seed);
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
