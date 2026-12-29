use std::{
    cell::RefCell,
    fmt::{self, Write as _},
    io::{self, Write as _},
    process,
    sync::{Arc, Mutex, Once, PoisonError},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use pliny_doc::{
    Change, Command, Document, Edit, EditError, Origin, Outcome, Position, Quotes, Search,
    Selection, TextReplacement, View, ViewMode, Viewpoint, paste_from_html, pastes_plain_text,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::check;

const BYTE_ORDER_MARK: char = '\u{feff}';
const SCRIPT_BREAK: &str = "⟨script⟩";
const SECTION_BREAK: &str = "⟨section⟩";
const CARRIAGE_RETURN: &str = "⟨cr⟩";

/// How long one command can run before a check takes it for one that never ends. Commands in the
/// checks take well under a second, and one that never ends can fill memory in a few seconds.
const LONGEST_COMMAND: Duration = Duration::from_secs(5);

pub struct Script {
    pub title: String,
    pub before: State,
    pub steps: Vec<Step>,
}

pub struct Step {
    /// The line of the script file that holds the command.
    pub line: usize,
    pub action: Action,
    pub after: State,
}

/// What a script shows between two commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// The exact text of each section's file.
    pub file_texts: Vec<String>,
    /// Counts from the start of the file, so a byte order mark counts here. It doesn't in the
    /// document's own positions.
    pub file_selection: Selection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Run(Command),
    /// Selects what the text after it shows. In hidden mode more can end up selected.
    Select,
    Pause,
    /// Checks that the command before it said it couldn't format the selection.
    Refused,
    /// Checks what a copy of the selection puts on the clipboard.
    Copied(String),
    /// Turns the text into the one that follows. When a section keeps its number of lines, each
    /// line that differs is a separate edit. Otherwise the section gets one edit.
    Change(Origin),
    /// Types all of a text with one command, as a dead key or dictation does.
    TypeAtOnce(String),
    /// Types these quotes in place of straight ones in prose from now on.
    Quotes(Quotes),
    /// Puts text in place of a shortcut in prose from now on, once a word ends after it.
    Replacement(TextReplacement),
    /// Looks for this text from now on, as the find bar does.
    Search(String),
    /// Pastes what another app copied as this HTML and plain text, as Cmd-V does.
    PasteHtml {
        plain_text: String,
        html: String,
    },
}

/// What separates a shortcut from its text in `test.replacement`.
const REPLACED_BY: char = '→';

/// What separates the plain text of a copy from its HTML in `test.paste_html`.
const COPIED_WITH: char = '→';

/// What separates the quotes in `test.quotes`, where one is longer than a character.
const QUOTES_APART: &str = "|";

pub fn parse(file: &str) -> Result<Vec<Script>> {
    let mut lines: Vec<(usize, &str)> = (1..).zip(file.split('\n')).collect();
    if let Some((line, _)) = lines.iter().find(|(_, content)| content.contains('\r')) {
        bail!(
            "line {line}: the file has a carriage return in it. Write it as {CARRIAGE_RETURN}, \
             and check that Git or your editor didn't change the line endings"
        );
    }
    lines.pop_if(|(_, content)| content.is_empty());
    lines
        .split(|(_, content)| *content == SCRIPT_BREAK)
        .map(parse_script)
        .collect()
}

fn parse_script(lines: &[(usize, &str)]) -> Result<Script> {
    let Some((first_line, title)) = lines.first() else {
        bail!("a script is empty");
    };
    ensure!(
        !title.trim().is_empty() && parse_command(title).is_none(),
        "line {first_line}: a script starts with a title"
    );
    let [_, (_, ""), body @ ..] = lines else {
        bail!("line {first_line}: a blank line must follow the title");
    };

    let mut states = body
        .split(|(_, content)| parse_command(content).is_some())
        .map(parse_state);
    let before = states
        .next()
        .context("there is no text")?
        .with_context(|| format!("line {first_line}: can't read the text before"))?;
    let steps = body
        .iter()
        .filter_map(|(line, content)| Some((*line, parse_command(content)?)))
        .zip(states)
        .map(|((line, (name, text)), after)| {
            Ok(Step {
                line,
                action: Action::from_name(name, text)
                    .with_context(|| format!("line {line}: can't run {name}"))?,
                after: after
                    .with_context(|| format!("line {line}: can't read the text after {name}"))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !steps.is_empty(),
        "line {first_line}: the script has no command"
    );
    Ok(Script {
        title: (*title).into(),
        before,
        steps,
    })
}

/// Splits a command line into the command's name and its quoted text, which is still encoded.
/// Returns `None` for draft text.
fn parse_command(line: &str) -> Option<(&str, Option<&str>)> {
    let command = line.strip_prefix("> ")?;
    let (name, text) = match command.split_once(' ') {
        Some((name, quoted)) => (name, Some(quoted.strip_prefix('"')?.strip_suffix('"')?)),
        None => (command, None),
    };
    let is_dotted_name = name.contains('.')
        && name.starts_with(|character: char| character.is_ascii_alphabetic())
        && name.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                })
        });
    is_dotted_name.then_some((name, text))
}

fn parse_state(lines: &[(usize, &str)]) -> Result<State> {
    let mut file_texts = Vec::new();
    let mut anchor = None;
    let mut head = None;
    for (section, lines) in lines
        .split(|(_, content)| *content == SECTION_BREAK)
        .enumerate()
    {
        ensure!(
            !lines.is_empty(),
            "a text or section is missing. An empty one is written as an empty line"
        );
        let mut text = String::new();
        let mut lines = lines.iter().peekable();
        while let Some((line, content)) = lines.next() {
            let mut tokens = parse_tokens(content)
                .with_context(|| format!("line {line}"))?
                .into_iter()
                .peekable();
            while let Some(token) = tokens.next() {
                let here = Position {
                    section,
                    offset: text.len(),
                };
                match token {
                    Token::Character(character) => text.push(character),
                    Token::CarriageReturn => {
                        ensure!(
                            tokens.peek().is_none() && lines.peek().is_some(),
                            "line {line}: {CARRIAGE_RETURN} goes at the end of a line that has \
                             another line after it. Write any other carriage return as ⟨U+000D⟩"
                        );
                        text.push('\r');
                    }
                    Token::SelectionStart => ensure!(
                        anchor.replace(here).is_none(),
                        "line {line}: a text has only one selection. If a line above should be \
                         a command, check how it's written"
                    ),
                    Token::SelectionEnd => ensure!(
                        head.replace(here).is_none(),
                        "line {line}: a text has only one ⟧"
                    ),
                }
            }
            if lines.peek().is_some() {
                text.push('\n');
            }
        }
        file_texts.push(text);
    }
    let (Some(anchor), Some(head)) = (anchor, head) else {
        bail!("a text needs ⟦ and ⟧ to show the selection or the cursor");
    };
    Ok(State {
        file_texts,
        file_selection: Selection { anchor, head },
    })
}

enum Token {
    Character(char),
    CarriageReturn,
    SelectionStart,
    SelectionEnd,
}

fn parse_tokens(content: &str) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut characters = content.chars();
    while let Some(character) = characters.next() {
        tokens.push(match character {
            '⟦' => Token::SelectionStart,
            '⟧' => Token::SelectionEnd,
            '⟨' => {
                let (code, rest) = characters
                    .as_str()
                    .split_once('⟩')
                    .context("this ⟨ has no ⟩ after it. Write the bracket itself as ⟨U+27E8⟩")?;
                characters = rest.chars();
                if code == "cr" {
                    Token::CarriageReturn
                } else {
                    Token::Character(
                        parse_character_code(code)
                            .with_context(|| format!("⟨{code}⟩ doesn't mean anything here"))?,
                    )
                }
            }
            '⟩' => bail!("this ⟩ has no ⟨ before it. Write the bracket itself as ⟨U+27E9⟩"),
            character => Token::Character(character),
        });
    }
    Ok(tokens)
}

fn parse_character_code(code: &str) -> Option<char> {
    let digits = code.strip_prefix("U+")?;
    let is_hexadecimal = digits.chars().all(|digit| digit.is_ascii_hexdigit());
    if !is_hexadecimal {
        return None;
    }
    char::from_u32(u32::from_str_radix(digits, 16).ok()?)
}

fn parse_quoted_text(text: &str) -> Result<String> {
    parse_tokens(text)?
        .into_iter()
        .map(|token| match token {
            Token::Character(character) => Ok(character),
            _ => bail!("a command's text can't hold ⟦, ⟧ or {CARRIAGE_RETURN}"),
        })
        .collect()
}

impl Action {
    fn from_name(name: &str, text: Option<&str>) -> Result<Self> {
        let text = text.map(parse_quoted_text).transpose()?;
        let action = match name {
            "test.select" => Self::Select,
            "test.pause" => Self::Pause,
            "test.refused" => Self::Refused,
            "test.copied" => {
                return Ok(Self::Copied(text.context("it needs the copied text")?));
            }
            "test.type_at_once" => {
                let text = text.filter(|text| !text.is_empty());
                return Ok(Self::TypeAtOnce(text.context("it needs the typed text")?));
            }
            "test.change" => {
                return Ok(Self::Change(match text.as_deref() {
                    Some("command") => Origin::Command,
                    Some("substitution") => Origin::Substitution,
                    Some("input method") => Origin::InputMethod,
                    Some("outside") => Origin::Outside,
                    _ => bail!(
                        "it needs \"command\", \"substitution\", \"input method\" or \"outside\""
                    ),
                }));
            }
            "test.quotes" => {
                let text = text.as_deref().unwrap_or_default();
                let quotes: Vec<String> = if text.contains(QUOTES_APART) {
                    text.split(QUOTES_APART).map(String::from).collect()
                } else {
                    text.chars().map(String::from).collect()
                };
                let [double_open, double_close, single_open, single_close] =
                    <[String; 4]>::try_from(quotes).map_err(|_| {
                        anyhow::anyhow!(
                            "it needs four quotes: double ones and then single ones, each opening \
                             and then closing, with {QUOTES_APART} between them if one is longer \
                             than a character"
                        )
                    })?;
                return Ok(Self::Quotes(Quotes {
                    double_open,
                    double_close,
                    single_open,
                    single_close,
                }));
            }
            "test.replacement" => {
                let (shortcut, text) = text
                    .as_deref()
                    .and_then(|text| text.split_once(REPLACED_BY))
                    .with_context(|| format!("it needs a shortcut, {REPLACED_BY} and its text"))?;
                return Ok(Self::Replacement(TextReplacement {
                    shortcut: shortcut.into(),
                    text: text.into(),
                }));
            }
            "test.search" => {
                return Ok(Self::Search(text.context("it needs the text to look for")?));
            }
            "test.paste_html" => {
                let text = text.context("it needs the HTML")?;
                let (plain_text, html) = text.split_once(COPIED_WITH).unwrap_or(("", &text));
                return Ok(Self::PasteHtml {
                    plain_text: plain_text.into(),
                    html: html.into(),
                });
            }
            _ => return Ok(Self::Run(Command::from_name(name, text.as_deref())?)),
        };
        ensure!(text.is_none(), "this command doesn't take text");
        Ok(action)
    }

    /// Checks what a command does, unless `is_checked` is off. Ends the process if a command, or
    /// an action that isn't one, runs for longer than [`LONGEST_COMMAND`].
    pub fn run(
        &self,
        document: &mut Document,
        viewpoint: &mut Viewpoint,
        after: &State,
        is_checked: bool,
    ) -> Result<Outcome> {
        // A command's checks can take longer than the limit on a slow machine, so `run_limited`
        // times each command they run and nothing times the checks as a whole.
        let _running = (!matches!(
            self,
            Self::Run(_) | Self::TypeAtOnce(_) | Self::PasteHtml { .. }
        ))
        .then(|| Running::start(Started::new(self.clone(), document, viewpoint)));
        let run = |command: &Command, document: &mut Document, viewpoint: &mut Viewpoint| {
            if is_checked {
                check::run(command, document, viewpoint)
            } else {
                Ok(run_limited(command, document, viewpoint)?)
            }
        };
        match self {
            Self::Run(Command::Type(text)) => {
                for key in text.graphemes(true) {
                    let outcome = run(&Command::Type(key.into()), document, viewpoint)
                        .with_context(|| format!("typing {key:?} went wrong"))?;
                    ensure!(outcome == Outcome::Done, "typing can't be refused");
                }
            }
            Self::Run(command @ (Command::Undo | Command::Redo)) => {
                let mut copy = document.clone();
                let changes = if *command == Command::Undo {
                    copy.clone().undo()?
                } else {
                    copy.clone().redo()?
                };
                let outcome = run(command, document, viewpoint)?;
                changes
                    .into_iter()
                    .try_for_each(|change| copy.apply(change))
                    .context("the changes it returns don't fit the text")?;
                ensure!(
                    file_texts(&copy) == file_texts(document),
                    "the changes it returns don't lead to the text it leaves"
                );
                return Ok(outcome);
            }
            Self::Run(command) => return run(command, document, viewpoint),
            Self::TypeAtOnce(text) => {
                return run(&Command::Type(text.clone()), document, viewpoint);
            }
            Self::PasteHtml { plain_text, html } => {
                let text = {
                    let _running = Running::start(Started::new(self.clone(), document, viewpoint));
                    pasted_html(html, plain_text, document, viewpoint)?
                };
                return run(&Command::Paste(text), document, viewpoint);
            }
            Self::Select => {
                ensure!(
                    after.file_texts == file_texts(document),
                    "test.select only moves the selection, but the text after it is different"
                );
                document.end_run();
                let selection = document_selection(document, after.file_selection)?;
                viewpoint.select(document, selection);
            }
            Self::Pause => document.end_run(),
            Self::Quotes(quotes) => {
                let mut substitutions = (**viewpoint.substitutions()).clone();
                substitutions.quotes = Some(quotes.clone());
                viewpoint.set_substitutions(Arc::new(substitutions));
            }
            Self::Replacement(replacement) => {
                let mut substitutions = (**viewpoint.substitutions()).clone();
                substitutions.replacements.push(replacement.clone());
                viewpoint.set_substitutions(Arc::new(substitutions));
            }
            Self::Search(text) => viewpoint.set_search(Arc::new(Search::new(text))),
            Self::Refused => {}
            Self::Copied(text) => {
                let copied = viewpoint.copy(document)?.unwrap_or_default();
                ensure!(copied == *text, "it copied {copied:?}");
            }
            Self::Change(origin) => {
                let selection_after = document_selection(document, after.file_selection)?;
                document.apply(Change {
                    edits: edits_between(document, &after.file_texts)?,
                    origin: *origin,
                    selection_before: viewpoint.selection(),
                    selection_after,
                })?;
                viewpoint.select(document, selection_after);
            }
        }
        Ok(Outcome::Done)
    }
}

/// Runs one command. Ends the process if it runs for longer than [`LONGEST_COMMAND`], because it
/// can't be stopped any other way.
pub fn run_limited(
    command: &Command,
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<Outcome, EditError> {
    let _running = Running::start(Started::new(
        Action::Run(command.clone()),
        document,
        viewpoint,
    ));
    command.run(document, viewpoint)
}

/// A command that a thread is running, and what it started from.
struct Started {
    time: Instant,
    action: Action,
    document: Document,
    viewpoint: Viewpoint,
}

impl Started {
    fn new(action: Action, document: &Document, viewpoint: &Viewpoint) -> Self {
        Self {
            time: Instant::now(),
            action,
            document: document.clone(),
            viewpoint: viewpoint.clone(),
        }
    }
}

impl fmt::Display for Started {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.action)?;
        match State::of(&self.document, &self.viewpoint) {
            Ok(before) => write!(formatter, " from {before:?}"),
            Err(error) => write!(formatter, " from a draft that can't be shown: {error:#}"),
        }
    }
}

type Slot = Arc<Mutex<Option<Started>>>;

static SLOTS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

thread_local! {
    static SLOT: RefCell<Option<Slot>> = const { RefCell::new(None) };
}

/// Marks a command as running on this thread until it's dropped.
struct Running(Slot);

impl Running {
    fn start(started: Started) -> Self {
        let slot = SLOT.with_borrow_mut(|slot| Arc::clone(slot.get_or_insert_with(new_slot)));
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(started);
        Self(slot)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn new_slot() -> Slot {
    static WATCHING: Once = Once::new();
    WATCHING.call_once(|| {
        thread::spawn(watch);
    });
    let slot = Slot::default();
    let mut slots = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
    slots.push(Arc::clone(&slot));
    slot
}

/// Writes to the process's own standard error, because a test harness captures what `eprintln!`
/// writes from a thread and `process::exit` throws that away.
fn watch() {
    loop {
        thread::sleep(Duration::from_secs(1));
        let slots = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
        for slot in slots.iter() {
            let running = slot.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(started) = running.as_ref() else {
                continue;
            };
            if started.time.elapsed() <= LONGEST_COMMAND {
                continue;
            }
            let seconds = LONGEST_COMMAND.as_secs();
            let message =
                format!("{started} has run for over {seconds} seconds, so it may never end");
            if let Err(error) = writeln!(io::stderr(), "{message}") {
                // Nothing is left to report on if standard output fails too, apart from the code.
                let code = match writeln!(io::stdout(), "{message}, and stderr failed: {error}") {
                    Ok(()) => 1,
                    Err(_) => 2,
                };
                process::exit(code);
            }
            process::exit(1);
        }
    }
}

impl State {
    pub fn open(&self) -> Result<(Document, Viewpoint)> {
        let document = Document::new(self.file_texts.iter().map(String::as_str));
        let selection = document_selection(&document, self.file_selection)?;
        let viewpoint = Viewpoint::new(&document, selection, ViewMode::Hidden);
        Ok((document, viewpoint))
    }

    pub fn of(document: &Document, viewpoint: &Viewpoint) -> Result<Self> {
        Ok(Self {
            file_texts: file_texts(document),
            file_selection: file_selection(document, viewpoint.selection())?,
        })
    }

    /// What's selected in hidden mode if the writer selects what this shows.
    fn with_whole_blocks(&self, document: &Document) -> Result<Self> {
        let selection = document_selection(document, self.file_selection)?;
        let viewpoint = Viewpoint::new(document, selection, ViewMode::Hidden);
        Ok(Self {
            file_selection: file_selection(document, viewpoint.selection())?,
            ..self.clone()
        })
    }
}

impl Script {
    /// Returns an error if a command fails, or leaves anything but the text and selection that
    /// follow it.
    pub fn run(&self) -> Result<()> {
        let (mut document, mut viewpoint) = self.before.open()?;
        let mut outcome = Outcome::Done;
        for step in &self.steps {
            let Step {
                line,
                action,
                after,
            } = step;
            ensure!(
                *action != Action::Refused || outcome != Outcome::Done,
                "line {line}: the command before {action} worked"
            );
            outcome = action
                .run(&mut document, &mut viewpoint, after, true)
                .with_context(|| format!("line {line}: {action} failed"))?;
            let is_request = matches!(action, Action::Select | Action::Change(_));
            let after = if is_request && viewpoint.mode() == ViewMode::Hidden {
                &after.with_whole_blocks(&document)?
            } else {
                after
            };
            let actual = State::of(&document, &viewpoint)?;
            ensure!(
                actual == *after,
                "line {line}: {action} should give\n\n{after}\nbut it gave\n\n{actual}"
            );
            check_views(&document).with_context(|| format!("line {line}: {action} failed"))?;
        }
        Ok(())
    }
}

/// Checks that a document shows what a new one with the same text does. A document reads only what
/// changed.
fn check_views(document: &Document) -> Result<()> {
    let texts = (0..document.section_count()).filter_map(|section| document.section_text(section));
    for (section, text) in texts.enumerate() {
        // A document takes the first of these characters away.
        let text = format!("{BYTE_ORDER_MARK}{text}");
        let new = Document::new([text.as_str()]);
        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            let (actual, expected) = (View::new(document, section, mode), View::new(&new, 0, mode));
            ensure!(
                actual == expected,
                "section {section} shows\n\n{actual:#?}\n\nand a new document\n\n{expected:#?}"
            );
        }
    }
    Ok(())
}

fn file_texts(document: &Document) -> Vec<String> {
    (0..document.section_count())
        .filter_map(|section| document.file_text(section))
        .collect()
}

fn byte_order_mark_length(document: &Document, section: usize) -> Result<usize> {
    let file_text = document.file_text(section);
    let section_text = document.section_text(section);
    file_text
        .zip(section_text)
        .and_then(|(file, section)| file.len().checked_sub(section.len()))
        .with_context(|| format!("there is no section {section}"))
}

/// The text that a paste of another app's copy puts at the selection.
pub fn pasted_html(
    html: &str,
    plain_text: &str,
    document: &Document,
    viewpoint: &Viewpoint,
) -> Result<String> {
    if pastes_plain_text(document, viewpoint, plain_text)? {
        return Ok(plain_text.into());
    }
    let section = viewpoint.selection().head.section;
    let section_text = document.section_text(section).unwrap_or_default();
    Ok(paste_from_html(html, plain_text, &section_text).text)
}

pub fn document_selection(document: &Document, file_selection: Selection) -> Result<Selection> {
    let convert = |position: Position| {
        let skipped = byte_order_mark_length(document, position.section)?;
        Ok::<_, anyhow::Error>(Position {
            offset: position
                .offset
                .checked_sub(skipped)
                .context("the selection can't include the byte order mark")?,
            ..position
        })
    };
    Ok(Selection {
        anchor: convert(file_selection.anchor)?,
        head: convert(file_selection.head)?,
    })
}

fn file_selection(document: &Document, selection: Selection) -> Result<Selection> {
    let convert = |position: Position| {
        let skipped = byte_order_mark_length(document, position.section)?;
        Ok::<_, anyhow::Error>(Position {
            offset: position
                .offset
                .checked_add(skipped)
                .context("the selection is past the end of the text")?,
            ..position
        })
    };
    Ok(Selection {
        anchor: convert(selection.anchor)?,
        head: convert(selection.head)?,
    })
}

fn edits_between(document: &Document, file_texts_after: &[String]) -> Result<Vec<Edit>> {
    ensure!(
        document.section_count() == file_texts_after.len(),
        "test.change can't add or remove a section"
    );
    let mut edits = Vec::new();
    for (section, after) in file_texts_after.iter().enumerate() {
        let before = document
            .section_text(section)
            .with_context(|| format!("there is no section {section}"))?;
        let after = if byte_order_mark_length(document, section)? > 0 {
            after
                .strip_prefix(BYTE_ORDER_MARK)
                .context("test.change can't remove a byte order mark")?
        } else {
            after
        };
        let before_lines: Vec<&str> = before.split_inclusive('\n').collect();
        let after_lines: Vec<&str> = after.split_inclusive('\n').collect();
        if before_lines.len() == after_lines.len() {
            let mut line_start: usize = 0;
            for (before, after) in before_lines.into_iter().zip(after_lines) {
                edits.extend(edit_between(section, line_start, before, after)?);
                line_start = line_start.saturating_add(before.len());
            }
        } else {
            edits.extend(edit_between(section, 0, &before, after)?);
        }
    }
    ensure!(
        !edits.is_empty(),
        "test.change needs a different text after it"
    );
    Ok(edits)
}

/// The smallest single edit that turns one text into another, or `None` if they're the same.
fn edit_between(section: usize, start: usize, before: &str, after: &str) -> Result<Option<Edit>> {
    if before == after {
        return Ok(None);
    }
    let prefix = shared_length(before.chars(), after.chars());
    let trim = |text: &str| {
        text.get(prefix..)
            .map(String::from)
            .context("the shared text ends inside a character")
    };
    let (before, after) = (trim(before)?, trim(after)?);
    let suffix = shared_length(before.chars().rev(), after.chars().rev());
    let replaced = before.len().saturating_sub(suffix);
    let inserted = after
        .get(..after.len().saturating_sub(suffix))
        .context("the shared text starts inside a character")?;
    let start = start.saturating_add(prefix);
    Ok(Some(Edit {
        section,
        range: start..start.saturating_add(replaced),
        text: inserted.into(),
    }))
}

/// In bytes.
fn shared_length(first: impl Iterator<Item = char>, second: impl Iterator<Item = char>) -> usize {
    first
        .zip(second)
        .take_while(|(first, second)| first == second)
        .map(|(character, _)| character.len_utf8())
        .sum()
}

impl fmt::Display for Script {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}\n\n{}", self.title, self.before)?;
        for step in &self.steps {
            write!(formatter, "> {}\n{}", step.action, step.after)?;
        }
        Ok(())
    }
}

fn write_quoted(formatter: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    let mut encoded = String::new();
    for character in text.chars() {
        write_character(&mut encoded, character)?;
    }
    write!(formatter, " \"{encoded}\"")
}

impl fmt::Display for Action {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(command) => {
                formatter.write_str(command.name())?;
                match command {
                    Command::Type(text)
                    | Command::Paste(text)
                    | Command::Link(text)
                    | Command::Replace(text)
                    | Command::ReplaceAll(text) => write_quoted(formatter, text),
                    Command::DeleteTo(offset) => write!(formatter, " \"{offset}\""),
                    _ => Ok(()),
                }
            }
            Self::Select => formatter.write_str("test.select"),
            Self::Pause => formatter.write_str("test.pause"),
            Self::Refused => formatter.write_str("test.refused"),
            Self::Copied(text) => {
                formatter.write_str("test.copied")?;
                write_quoted(formatter, text)
            }
            Self::Change(origin) => {
                let origin = match origin {
                    Origin::Substitution => "substitution",
                    Origin::InputMethod => "input method",
                    Origin::Outside => "outside",
                    Origin::Typing
                    | Origin::Deleting
                    | Origin::Paste
                    | Origin::Command
                    | Origin::Undo => "command",
                };
                write!(formatter, "test.change \"{origin}\"")
            }
            Self::TypeAtOnce(text) => {
                formatter.write_str("test.type_at_once")?;
                write_quoted(formatter, text)
            }
            Self::Quotes(quotes) => {
                formatter.write_str("test.quotes")?;
                let Quotes {
                    double_open,
                    double_close,
                    single_open,
                    single_close,
                } = quotes;
                let quotes = [double_open, double_close, single_open, single_close];
                let is_short = quotes.iter().all(|quote| quote.chars().count() == 1);
                let apart = if is_short { "" } else { QUOTES_APART };
                write_quoted(formatter, &quotes.map(String::as_str).join(apart))
            }
            Self::Replacement(replacement) => {
                formatter.write_str("test.replacement")?;
                let TextReplacement { shortcut, text } = replacement;
                write_quoted(formatter, &format!("{shortcut}{REPLACED_BY}{text}"))
            }
            Self::Search(text) => {
                formatter.write_str("test.search")?;
                write_quoted(formatter, text)
            }
            Self::PasteHtml { plain_text, html } => {
                formatter.write_str("test.paste_html")?;
                if plain_text.is_empty() {
                    write_quoted(formatter, html)
                } else {
                    write_quoted(formatter, &format!("{plain_text}{COPIED_WITH}{html}"))
                }
            }
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (section, text) in self.file_texts.iter().enumerate() {
            if section > 0 {
                writeln!(formatter, "{SECTION_BREAK}")?;
            }
            let mut line = String::new();
            let mut characters = text.char_indices().peekable();
            while let Some((offset, character)) = characters.next() {
                self.write_marks(&mut line, Position { section, offset })?;
                let next = characters.peek().copied();
                match (character, next) {
                    ('\n', _) => write_line(formatter, &std::mem::take(&mut line))?,
                    ('\r', Some((offset, '\n')))
                        if !self.has_mark_at(Position { section, offset }) =>
                    {
                        line.push_str(CARRIAGE_RETURN);
                    }
                    (' ', None | Some((_, '\n' | '\r'))) => write_code(&mut line, ' ')?,
                    _ => write_character(&mut line, character)?,
                }
            }
            let end = Position {
                section,
                offset: text.len(),
            };
            self.write_marks(&mut line, end)?;
            write_line(formatter, &line)?;
        }
        Ok(())
    }
}

impl State {
    fn has_mark_at(&self, position: Position) -> bool {
        [self.file_selection.anchor, self.file_selection.head].contains(&position)
    }

    fn write_marks(&self, line: &mut String, position: Position) -> fmt::Result {
        if self.file_selection.anchor == position {
            line.write_char('⟦')?;
        }
        if self.file_selection.head == position {
            line.write_char('⟧')?;
        }
        Ok(())
    }
}

fn write_line(formatter: &mut fmt::Formatter<'_>, line: &str) -> fmt::Result {
    match line.strip_prefix('>') {
        Some(rest) if parse_command(line).is_some() => {
            writeln!(formatter, "⟨U+003E⟩{rest}")
        }
        _ => writeln!(formatter, "{line}"),
    }
}

fn write_character(line: &mut String, character: char) -> fmt::Result {
    let is_script_syntax = matches!(character, '⟦' | '⟧' | '⟨' | '⟩');
    let is_hard_to_see = !matches!(character, '"' | '\'' | '\\')
        && character.escape_debug().ne(std::iter::once(character));
    if is_script_syntax || is_hard_to_see {
        write_code(line, character)
    } else {
        line.write_char(character)
    }
}

fn write_code(line: &mut String, character: char) -> fmt::Result {
    write!(line, "⟨U+{:04X}⟩", u32::from(character))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(file: &str) -> String {
        let result = parse(file).and_then(|scripts| scripts.iter().try_for_each(Script::run));
        format!("{:#}", result.expect_err(file))
    }

    #[test]
    fn rejects_malformed_scripts() {
        for (file, message) in [
            ("", "a script is empty"),
            (
                "title\n\n⟦⟧\n> test.pause\n⟦⟧\n⟨script⟩\n",
                "a script is empty",
            ),
            ("\n\n⟦⟧\n> test.pause\n⟦⟧\n", "a script starts with a title"),
            (
                "> edit.undo\n\n⟦⟧\n> test.pause\n⟦⟧\n",
                "a script starts with a title",
            ),
            ("title\n⟦⟧\n> test.pause\n⟦⟧\n", "a blank line must follow"),
            ("title\n", "a blank line must follow"),
            ("title\n\n", "missing"),
            ("title\n\n> test.pause\n⟦⟧\n", "missing"),
            ("title\n\n⟦⟧\n", "no command"),
            ("title\n\n⟦⟧\n> test.pause\n", "missing"),
            ("title\n\n⟦⟧\n> test.pause\n> test.pause\n⟦⟧\n", "missing"),
            ("title\n\n⟦⟧\n⟨section⟩\n> test.pause\n⟦⟧\n", "missing"),
            ("title\n\na\n> test.pause\na\n", "needs ⟦ and ⟧"),
            ("title\n\n⟦a\n> test.pause\n⟦a\n", "needs ⟦ and ⟧"),
            ("title\n\n⟦a⟧⟧\n> test.pause\n⟦a⟧⟧\n", "only one ⟧"),
            (
                "title\n\n⟦⟧a⟦⟧\n> test.pause\n⟦⟧a⟦⟧\n",
                "only one selection",
            ),
            (
                "title\n\n⟦⟧\n> test.pause\n⟦⟧\n> edit.type \"a\n⟦⟧\n",
                "only one selection",
            ),
            (
                "title\n\n⟦⟧⟨cr⟩a\n> test.pause\n⟦⟧⟨cr⟩a\n",
                "goes at the end",
            ),
            ("title\n\n⟦⟧⟨cr⟩\n> test.pause\n⟦⟧⟨cr⟩\n", "goes at the end"),
            (
                "title\n\n⟦⟧a⟨section⟩\n> test.pause\n⟦⟧\n",
                "doesn't mean anything",
            ),
            (
                "title\n\n⟦⟧⟨U+D800⟩\n> test.pause\n⟦⟧\n",
                "doesn't mean anything",
            ),
            (
                "title\n\n⟦⟧⟨U+⟩\n> test.pause\n⟦⟧\n",
                "doesn't mean anything",
            ),
            (
                "title\n\n⟦⟧⟨U++41⟩\n> test.pause\n⟦⟧\n",
                "doesn't mean anything",
            ),
            ("title\n\n⟦⟧⟨\n> test.pause\n⟦⟧\n", "has no ⟩"),
            ("title\n\n⟦⟧⟩\n> test.pause\n⟦⟧\n", "has no ⟨"),
            ("title\n\n⟦⟧\r\n> test.pause\n⟦⟧\n", "carriage return"),
        ] {
            let error = error(file);
            assert!(error.contains(message), "{error:?} for {file:?}");
        }
    }

    #[test]
    fn rejects_commands_it_cannot_run() {
        for (command, message) in [
            ("edit.nothing", "no command with this name"),
            ("test.nothing", "no command with this name"),
            ("example.com", "no command with this name"),
            ("edit.type", "needs text"),
            ("edit.type \"\"", "needs text"),
            ("edit.undo \"a\"", "doesn't take text"),
            ("test.pause \"a\"", "doesn't take text"),
            ("edit.type \"⟦\"", "can't hold"),
            ("edit.type \"⟨cr⟩\"", "can't hold"),
            ("test.type_at_once", "it needs"),
            ("test.type_at_once \"\"", "it needs"),
            ("test.change", "it needs"),
            ("test.change \"typing\"", "it needs"),
            ("test.change \"command\"", "needs a different text"),
        ] {
            let error = error(&format!("title\n\n⟦⟧\n> {command}\n⟦⟧\n"));
            assert!(error.contains(message), "{error:?} for {command:?}");
        }
    }

    #[test]
    fn rejects_a_wrong_text_or_selection() {
        for (file, message) in [
            ("t\n\n⟦⟧a\n> edit.delete\n⟦⟧a\n", "should give"),
            ("t\n\n⟦⟧a\n> test.pause\na⟦⟧\n", "should give"),
            ("t\n\n⟦a⟧\n> test.pause\n⟦⟧a\n", "should give"),
            ("t\n\n⟦⟧a\n> test.pause\n⟦⟧a\n⟨section⟩\n\n", "should give"),
            ("t\n\n⟦⟧e⟨U+0301⟩\n> test.pause\n⟦⟧é\n", "should give"),
            ("t\n\n⟦⟧a⟨cr⟩\n\n> test.pause\n⟦⟧a\n\n", "should give"),
            (
                "t\n\n⟦⟧a\n> test.select\nb⟦⟧\n",
                "the text after it is different",
            ),
            (
                "t\n\n⟦⟧a\n> test.change \"outside\"\n⟦⟧a\n⟨section⟩\nb\n",
                "add or remove a section",
            ),
            (
                "t\n\n⟨U+FEFF⟩⟦⟧a\n> test.change \"outside\"\n⟦⟧a\n",
                "byte order mark",
            ),
            (
                "t\n\n⟦⟧⟨U+FEFF⟩a\n> test.pause\n⟦⟧⟨U+FEFF⟩a\n",
                "byte order mark",
            ),
        ] {
            let error = error(file);
            assert!(error.contains(message), "{error:?} for {file:?}");
        }
    }

    #[test]
    fn tells_commands_from_quotes() {
        for line in [
            "> edit.undo",
            "> edit.type \"a\"",
            "> a.b.c",
            "> new_line.x-1",
        ] {
            assert!(parse_command(line).is_some(), "{line}");
        }
        for line in [
            "> quote",
            ">edit.undo",
            " > edit.undo",
            ">  edit.undo",
            "> edit.undo ",
            "> edit.undo it",
            "> The end.",
            "> e.g. this",
            "> ...",
            "> 1.5",
            "> edit.type \"",
        ] {
            assert!(parse_command(line).is_none(), "{line}");
        }
    }

    #[test]
    fn changes_each_line_that_differs() {
        let document = Document::new(["one\ntwo\nthree"]);

        let same_lines = edits_between(&document, &["(one)\ntwo\nthee".into()]).unwrap();
        let fewer_lines = edits_between(&document, &["(one)\nthree".into()]).unwrap();

        let ranges = |edits: &[Edit]| -> Vec<_> {
            edits
                .iter()
                .map(|edit| (edit.range.start, edit.range.end))
                .collect()
        };
        assert_eq!(ranges(&same_lines), [(0, 3), (10, 11)]);
        assert_eq!(ranges(&fewer_lines), [(0, 7)]);
    }
}
