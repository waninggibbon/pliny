use std::{
    iter,
    panic::{self, AssertUnwindSafe},
};

use anyhow::{Error, Result, bail, ensure};
use fastrand::Rng;
use pliny_doc::{
    BlockFormat, BlockKind, Command, Document, Format, Insertion, Origin, Outcome, Position,
    Selection, View, ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    check::state_before_substitution,
    script::{self, Action, Script, State, Step},
    sweep::PASTES,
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
    "[two]",
    "[two][]",
    "\n\n[two]: a.md\n\n",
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

const PROSE: &[&str] = &[
    "the ",
    "garden ",
    "was ",
    "quiet, ",
    "and ",
    "nobody ",
    "spoke. ",
    "Rain ",
    "didn't ",
    "stop; ",
    "\u{201c}Come in,\u{201d} ",
    "they said. ",
    "(at last) ",
    "half-open ",
    "door \u{2014} ",
    "café ",
    "**bold words** ",
    "**one** ",
    "*so* ",
    "*very late*, ",
    "***both*** ",
    "~~cut this~~ ",
    "`code` ",
    "[a link](https://example.com) ",
    "[**bold** link](a.md) ",
    "**bold with *italic* inside** ",
    "[titled](a.md \"A title\") ",
    "&copy; ",
    "noted.[^1] ",
    "![a garden](garden.png) ",
];

const CODE: &[&str] = &["let a = 1;", "one\n\ntwo", "- [ ] three"];

const TYPED_PROSE: &[&str] = &[
    "a",
    "the ",
    "word",
    "word ",
    "quiet garden ",
    "spoke. ",
    ", ",
    ". ",
    "? ",
    " ",
    "'",
    "\"",
    "\u{201c}",
    "\u{201d}",
    "(",
    ")",
    "; ",
    " \u{2014} ",
    "\u{2026}",
    "**word** ",
    "*word* ",
    "**two words**, ",
    "`code` ",
    "~~cut~~ ",
    "é",
    "-",
    "3 ",
];

const JAPANESE: &[&str] = &[
    "庭は",
    "とても",
    "静かだった。",
    "誰も",
    "話さなかった。",
    "「どうぞ」",
    "と言った。",
    "雨が、",
    "やまない。",
    "**太字**",
    "**大事な言葉**",
    "*強調*",
    "***両方***",
    "~~削除~~",
    "`コード`",
    "[リンク](a.md)",
    "**太字と*強調*です**",
    "注[^1]",
    "![庭](niwa.png)",
];

const TYPED_JAPANESE: &[&str] = &[
    "庭",
    "は",
    "が",
    "まだ",
    "静か",
    "。",
    "、",
    "「",
    "」",
    "（",
    "）",
    "言った。",
    "それから",
    "**太字**",
    "*強調*",
    "\u{3000}",
];

/// What starts a heading, list or quote when it's typed at the start of a paragraph.
const BLOCK_SYMBOLS: &[&str] = &["# ", "### ", "- ", "* ", "1. ", "1) ", "> "];

const LINE_BREAKS: &[&str] = &["\n", "\n", "\r\n", "\r\n", "\r", "\u{2028}"];

/// What the random drafts are made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Text {
    /// Symbols, line endings and unusual characters in any order.
    Hard,
    /// Ordinary sentences, with formatting that ends where it should.
    Prose,
    Japanese,
}

pub struct Failure {
    pub seed: u64,
    /// Repeats the failure when `pliny-cli scripts` runs it.
    pub script: String,
    pub error: Error,
}

/// Runs one sequence of random edits for each seed, and stops at the first that fails.
pub fn run(
    text: Text,
    seeds: impl IntoIterator<Item = u64>,
    run_script: impl Fn(&Script) -> Result<()>,
) -> Result<(), Failure> {
    let check =
        |seed, start: &Draft, commands: &[RandomCommand]| check(seed, start, commands, &run_script);
    for seed in seeds {
        let (start, commands) = generate(text, seed).map_err(|error| Failure {
            seed,
            script: String::new(),
            error,
        })?;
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
    let mut model = Model::new(start.clone()).map_err(|error| (String::new(), error))?;
    let mut steps = Vec::new();
    for command in commands {
        // Shortening can leave a command that no longer fits the text.
        let Some(outcome) = model.run(command) else {
            continue;
        };
        let is_refused = matches!(
            outcome,
            Outcome::CannotFormat | Outcome::CannotPaste | Outcome::NoLink | Outcome::NoTask
        );
        let refused = is_refused.then_some(Action::Refused);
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
    Run(Command),
    Pause,
    Select(Selected),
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

fn generate(text: Text, seed: u64) -> Result<(Draft, Vec<RandomCommand>)> {
    let rng = &mut Rng::with_seed(seed);
    // The document stores a long text in several parts, so some drafts need to be long. Most
    // are short, and so are the first ones, to keep a printed script readable.
    let most_pieces = if seed % 50 == 49 { 600 } else { 8 };
    let line_ending = if text == Text::Hard {
        "\n"
    } else {
        match rng.u8(..) {
            0..30 => "\r\n",
            30..45 => "\r",
            _ => "\n",
        }
    };
    let sections: Vec<Section> = (0..rng.usize(1..=3))
        .map(|_| {
            let has_byte_order_mark = rng.u8(..) < 50;
            let mut text = text.draft(rng, most_pieces, line_ending);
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
        selected: Selected::cursor(Position {
            section: 0,
            offset: 0,
        }),
    };
    if let Some(selected) = text.selection(rng, &start, ViewMode::Hidden) {
        start.selected = selected;
    }

    let mut model = Model::new(start.clone())?;
    let mut commands = Vec::new();
    for _ in 0..STEPS {
        let command = random_command(rng, text, &model);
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

fn random_command(rng: &mut Rng, text: Text, model: &Model) -> Option<RandomCommand> {
    let draft = &model.draft;
    let mode = model.viewpoint.mode();
    Some(match rng.u8(0..100) {
        0..24 => {
            let starts_text = rng.bool() && starts_text(model);
            let typed = if starts_text {
                rng.choice(BLOCK_SYMBOLS)?.to_string()
            } else {
                text.typed(rng)
            };
            if typed.is_empty() {
                return None;
            }
            RandomCommand::Run(Command::Type(typed))
        }
        24..27 => RandomCommand::Run(Command::Paste(rng.choice(PASTES)?.into())),
        27..38 => RandomCommand::Run(Command::Backspace),
        38..45 => RandomCommand::Run(Command::Delete),
        45..51 => RandomCommand::Run(Command::NewLine),
        51..54 => RandomCommand::Run(Command::LineBreak),
        54..56 => RandomCommand::Run(Command::Indent),
        56..58 => RandomCommand::Run(Command::Outdent),
        58..62 => RandomCommand::Run(Command::Format(rng.choice(Format::ALL)?)),
        62..66 => {
            let heading = BlockFormat::Heading(rng.u8(1..=6));
            RandomCommand::Run(rng.choice([
                Command::Block(heading),
                Command::Block(BlockFormat::BulletedList),
                Command::Block(BlockFormat::NumberedList),
                Command::Block(BlockFormat::TaskList),
                Command::Block(BlockFormat::Quote),
                Command::Block(BlockFormat::Paragraph),
                Command::ToggleDone,
                Command::Insert(Insertion::SceneBreak),
                Command::Insert(Insertion::CodeBlock),
                Command::Insert(Insertion::Footnote),
                Command::Link("a.md".into()),
                Command::Unlink,
            ])?)
        }
        66..69 => RandomCommand::Run(Command::View(rng.choice([
            ViewMode::Hidden,
            ViewMode::Hidden,
            ViewMode::Faded,
        ])?)),
        69..75 => RandomCommand::Run(Command::Undo),
        75..79 => RandomCommand::Run(Command::Redo),
        79..82 => RandomCommand::Pause,
        82..92 => RandomCommand::Select(text.selection(rng, draft, mode)?),
        92..95 => {
            let place = text.selection(rng, draft, mode)?.end;
            let is_beside = place.section == model.viewpoint.selection().head.section;
            RandomCommand::Run(rng.choice([
                Command::Cut,
                Command::DeleteWordBefore,
                Command::DeleteWordAfter,
                if is_beside {
                    Command::DeleteTo(place.offset)
                } else {
                    Command::Cut
                },
            ])?)
        }
        _ => {
            let mut after = draft.clone();
            let has = |line_ending: &str| {
                let mut sections = draft.sections.iter();
                text != Text::Hard && sections.any(|section| section.text.contains(line_ending))
            };
            let line_ending = ["\r\n", "\r"]
                .into_iter()
                .find(|line_ending| has(line_ending))
                .unwrap_or("\n");
            for _ in 0..rng.usize(1..=3) {
                let selected = text.selection(rng, &after, mode)?;
                after = after.replace(selected, &text.draft(rng, 2, line_ending))?;
            }
            after.selected = text.selection(rng, &after, mode)?;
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

/// Whether the cursor is at the start of a paragraph or on an empty line.
fn starts_text(model: &Model) -> bool {
    let cursor = model.viewpoint.selection().head;
    let view = View::new(&model.document, cursor.section, ViewMode::Hidden);
    view.is_some_and(|view| {
        let place = view.screen_position(cursor.offset);
        let block = view.blocks().get(place.block);
        let kind = block.map(|block| &block.kind);
        place.offset == 0 && matches!(kind, Some(BlockKind::Paragraph | BlockKind::Blank))
    })
}

/// Where a writer who clicks on what a place looks like in hidden mode puts the cursor.
fn on_screen(document: &Document, position: Position) -> Option<Position> {
    let view = View::new(document, position.section, ViewMode::Hidden)?;
    let offset = view.source_offset(view.screen_position(position.offset))?;
    Some(Position { offset, ..position })
}

impl Text {
    fn draft(self, rng: &mut Rng, most_pieces: usize, line_ending: &str) -> String {
        let words = match self {
            Self::Hard => return hard_text(rng, most_pieces, true),
            Self::Prose => PROSE,
            Self::Japanese => JAPANESE,
        };
        let count = rng.usize(0..=most_pieces.div_ceil(2).min(60));
        let mut draft = String::new();
        for _ in 0..count {
            draft.push_str(&block(rng, words));
        }
        if draft.contains("[^1]") {
            draft.push_str("[^1]: a note\n");
        }
        if line_ending != "\n" {
            draft = draft.replace('\n', line_ending);
        }
        if rng.bool() {
            draft.trim_end().into()
        } else {
            draft
        }
    }

    fn typed(self, rng: &mut Rng) -> String {
        let count = rng.usize(1..=3);
        match self {
            Self::Hard => hard_text(rng, 3, false),
            Self::Prose => pieces(rng, TYPED_PROSE, count),
            Self::Japanese => pieces(rng, TYPED_JAPANESE, count),
        }
    }

    /// In ordinary text, a selection is a few whole words, and it starts and ends where a writer can
    /// put the cursor.
    fn selection(self, rng: &mut Rng, draft: &Draft, mode: ViewMode) -> Option<Selected> {
        if self == Self::Hard {
            let (start, end) = draft.random_selection(rng)?;
            return Some(Selected {
                start,
                end,
                is_backwards: false,
            });
        }
        let (mut start, mut end) = self.words(rng, draft)?;
        if mode == ViewMode::Hidden {
            let (document, _) = draft.state().open().ok()?;
            (start, end) = (on_screen(&document, start)?, on_screen(&document, end)?);
        }
        Some(Selected {
            start,
            end,
            is_backwards: start < end && rng.u8(..) < 80,
        })
    }

    /// A few whole words, or a cursor that isn't between two symbols.
    fn words(self, rng: &mut Rng, draft: &Draft) -> Option<(Position, Position)> {
        let section = rng.choice(0..draft.sections.len())?;
        let text = &draft.sections.get(section)?.text;
        let position = |offset| Position { section, offset };
        let words: Vec<(usize, &str)> = text.unicode_word_indices().collect();
        if rng.bool() || words.is_empty() {
            let is_symbol = |character: char| "*_~`".contains(character);
            let offsets = (0..=text.len()).filter(|offset| {
                text.split_at_checked(*offset)
                    .is_some_and(|(before, after)| {
                        !before.ends_with(is_symbol) || !after.starts_with(is_symbol)
                    })
            });
            let cursor = position(rng.choice(offsets.collect::<Vec<_>>())?);
            return Some((cursor, cursor));
        }
        let first = rng.usize(0..words.len());
        let last = first
            .saturating_add(rng.usize(0..4))
            .min(words.len().saturating_sub(1));
        let (start, _) = words.get(first)?;
        let (end, word) = words.get(last)?;
        let start = position(*start);
        let end = position(end.checked_add(word.len())?);
        if rng.u8(..) < 25 {
            return Some((start, draft.random_position(rng)?.max(end)));
        }
        Some((start, end))
    }
}

/// A paragraph, heading, list or something else that ordinary drafts have, and usually a blank line.
fn block(rng: &mut Rng, words: &[&str]) -> String {
    let mut text = |most: usize| {
        let count = rng.usize(1..=most);
        pieces(rng, words, count).trim_end().to_string()
    };
    let (short, long, other) = (text(3), text(12), text(5));
    let block = match rng.u8(0..100) {
        0..27 => long,
        27..30 => format!("{long}\n{other}"),
        30..32 => format!("{long}\\\n{other}"),
        32..34 => format!("{long}  \n{other}"),
        34..41 => format!("## {short}"),
        41..45 => format!("{short}\n==="),
        45..49 => format!("{short}\n---"),
        49..52 => format!("> {long}"),
        52..54 => format!(">{long}"),
        54..57 => format!("> {other}\n>\n> {short}"),
        57..58 => format!(">{other}\n>\n>{short}"),
        58..78 => return list(rng, words),
        78..81 => "---".into(),
        81..82 => match rng.u8(0..3) {
            0 => format!("<div>\n{short}\n</div>"),
            1 => format!("<!-- {short} -->"),
            _ => format!("{short} <kbd>a</kbd> {other}"),
        },
        82..87 => format!("```\n{}\n```", rng.choice(CODE).unwrap_or(&"")),
        // Right under a paragraph, it would be part of that.
        87..90 => format!("\n{}", indented(rng.choice(CODE).unwrap_or(&""), "    ")),
        90..94 => format!("| {short} | {other} |\n| --- | --- |\n| {other} | {short} |"),
        94..96 => format!("[^{}]: {long}", rng.u8(1..=2)),
        96..97 => format!("[^1]: {other}\n\n    {long}"),
        // What's left while writing: a line that was just started.
        97..98 => "- ".into(),
        98..99 => "## ".into(),
        _ => return "\n".into(),
    };
    // Text often comes right under a heading, and a list right under the text that introduces it.
    let is_close = rng.u8(..) < 50;
    format!("{block}{}", if is_close { "\n" } else { "\n\n" })
}

/// A list of one kind, which can have a second paragraph or another list in its items.
fn list(rng: &mut Rng, words: &[&str]) -> String {
    let kind = rng.usize(0..4);
    let is_loose = rng.u8(..) < 50;
    let bullet = rng.choice(["-", "-", "-", "*", "+"]).unwrap_or("-");
    let delimiter = if rng.u8(..) < 60 { ")" } else { "." };
    let has_tabs = rng.u8(..) < 80;
    let mut list = String::new();
    for number in 1..=rng.usize(1..=4) {
        let marker = match kind {
            0 | 1 => format!("{bullet} "),
            2 => format!("{number}{delimiter} "),
            _ => format!("{bullet} [{}] ", if rng.bool() { " " } else { "x" }),
        };
        let indentation = match kind {
            _ if has_tabs => "\t",
            2 => "   ",
            _ => "  ",
        };
        let count = rng.usize(1..=6);
        list.push_str(&format!(
            "{marker}{}\n",
            pieces(rng, words, count).trim_end()
        ));
        let count = rng.usize(1..=4);
        let inside = pieces(rng, words, count);
        let inside = inside.trim_end();
        match rng.u8(..) {
            0..30 => list.push_str(&format!(
                "{indentation}{bullet} {inside}\n{indentation}{bullet} {inside}\n"
            )),
            30..45 => list.push_str(&format!("{indentation}1{delimiter} {inside}\n")),
            45..70 => list.push_str(&format!("\n{indentation}{inside}\n\n")),
            70..80 => {
                let code = format!("```\n{}\n```", rng.choice(CODE).unwrap_or(&""));
                list.push_str(&format!("{}\n", indented(&code, indentation)));
            }
            80..84 => {
                let code = indented(rng.choice(CODE).unwrap_or(&""), "    ");
                list.push_str(&format!("\n{}\n\n", indented(&code, indentation)));
            }
            84..94 => list.push_str(&format!("{indentation}> {inside}\n")),
            _ if is_loose => list.push('\n'),
            _ => {}
        }
    }
    if !list.ends_with("\n\n") {
        list.push('\n');
    }
    list
}

/// Puts something before every line that isn't blank.
fn indented(text: &str, indentation: &str) -> String {
    let lines = text.split('\n').map(|line| match line {
        "" => String::new(),
        line => format!("{indentation}{line}"),
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn pieces(rng: &mut Rng, pieces: &[&str], count: usize) -> String {
    let pieces = (0..count).filter_map(|_| rng.choice(pieces).copied());
    pieces.collect()
}

fn hard_text(rng: &mut Rng, most_pieces: usize, with_line_breaks: bool) -> String {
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
    selected: Selected,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selected {
    start: Position,
    end: Position,
    /// Whether the cursor is at the start.
    is_backwards: bool,
}

impl Selected {
    fn cursor(position: Position) -> Self {
        Self {
            start: position,
            end: position,
            is_backwards: false,
        }
    }

    fn of(selection: Selection) -> Self {
        Self {
            start: selection.start(),
            end: selection.end(),
            is_backwards: selection.head < selection.anchor,
        }
    }

    fn selection(self) -> Selection {
        let (anchor, head) = if self.is_backwards {
            (self.end, self.start)
        } else {
            (self.start, self.end)
        };
        Selection { anchor, head }
    }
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
        let Selection { anchor, head } = self.selected.selection();
        State {
            file_texts: file_texts.collect(),
            file_selection: Selection {
                anchor: in_file(anchor),
                head: in_file(head),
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
            selected: Selected::of(selection),
        })
    }

    /// Leaves the cursor after the new text.
    fn replace(&self, selected: Selected, text: &str) -> Option<Self> {
        let Selected { start, end, .. } = selected;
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
            selected: Selected::cursor(cursor),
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
        self.take_in_whole_blocks();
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
            RandomCommand::Run(Command::DeleteTo(offset))
                if !self.draft.holds(Position {
                    offset: *offset,
                    ..self.viewpoint.selection().head
                }) =>
            {
                return None;
            }
            RandomCommand::Run(command) => return Some(self.edit(command)),
            RandomCommand::Pause => self.run = None,
            RandomCommand::Select(selected) => {
                if !self.draft.holds(selected.start) || !self.draft.holds(selected.end) {
                    return None;
                }
                self.draft.selected = *selected;
                self.run = None;
            }
            RandomCommand::Change(_, after) => {
                if after.sections == self.draft.sections {
                    return None;
                }
                self.record(after.clone(), None);
            }
        }
        let outcome = self.follow(&command.action());
        if matches!(command, RandomCommand::Run(_)) {
            self.take_in_whole_blocks();
        }
        Some(outcome)
    }

    /// Selects what hidden mode does. The draft keeps what a command asked for until the next one,
    /// so that the script shows it.
    fn take_in_whole_blocks(&mut self) {
        if self.viewpoint.mode() == ViewMode::Faded {
            return;
        }
        let selected = self.draft.selected.selection();
        let viewpoint = Viewpoint::new(&self.document, selected, ViewMode::Hidden);
        self.draft.selected = Selected::of(viewpoint.selection());
    }

    /// Does the same in the document.
    fn follow(&mut self, action: &Action) -> Outcome {
        let after = self.draft.state();
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            action.run(&mut self.document, &mut self.viewpoint, &after, false)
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
        let before = self.document.clone();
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
            Command::View(_) => {
                self.draft = after;
                return outcome;
            }
            _ => None,
        };
        let is_typing = matches!(command, Command::Type(_) | Command::NewLine);
        if after.sections == self.draft.sections {
            self.draft = after;
            self.run = None;
            return outcome;
        }
        let typed = match state_before_substitution(&before, &self.document) {
            Ok(Some((typed, selection))) if is_typing => self.draft.with_text_of(&typed, selection),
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
    use std::path::Path;

    use super::*;
    use crate::sweep::{KNOWN_BUGS, KnownBugs};

    /// Every seed has to pass, unless it comes down to a bug on the list.
    fn check_random_edits(text: Text) {
        let known_bugs = KnownBugs::read(Path::new(KNOWN_BUGS)).unwrap();
        let failures = (0..400).filter_map(|seed| run(text, [seed], Script::run).err());
        let mut new = Vec::new();
        for Failure {
            seed,
            script,
            error,
        } in failures
        {
            let failing = script::parse(&script).unwrap().remove(0);
            if let Some(script) = known_bugs.new_bug(&failing).unwrap() {
                new.push(format!("seed {seed}: {error:#}\n\n{script}"));
            }
        }
        assert!(new.is_empty(), "{} new:\n\n{}", new.len(), new.join("\n\n"));
    }

    #[test]
    fn edits_of_hard_text_change_only_what_they_should_and_undo_exactly() {
        check_random_edits(Text::Hard);
    }

    #[test]
    fn edits_of_prose_change_only_what_they_should_and_undo_exactly() {
        check_random_edits(Text::Prose);
    }

    #[test]
    fn edits_of_japanese_change_only_what_they_should_and_undo_exactly() {
        check_random_edits(Text::Japanese);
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

        let failure = run(Text::Hard, 0..1000, fails_at_backspace).err().unwrap();

        assert_eq!(failure.error.to_string(), "backspace is broken");
        let [script] = &script::parse(&failure.script).unwrap()[..] else {
            panic!("this isn't one script:\n{}", failure.script);
        };
        assert_eq!(script.steps.len(), 1);
        assert!(fails_at_backspace(script).is_err());
    }

    #[test]
    fn a_panic_is_a_failure() {
        let failure = run(Text::Hard, 0..1, |_| panic!("on purpose"))
            .err()
            .unwrap();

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
            let (start, commands) = generate(Text::Hard, seed).unwrap();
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
