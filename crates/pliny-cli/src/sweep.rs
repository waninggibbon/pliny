use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs, iter,
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use anyhow::{Context as _, Error, Result, anyhow, bail, ensure};
use pliny_doc::{
    BlockFormat, BlockKind, BlockList, Command, Document, Format, Insertion, Outcome, Position,
    Selection, View, ViewBlock, ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::script::{self, Action, Script, State, Step, document_selection, pasted_html};

const LETTER: &str = "x";

/// How much of the sweep to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    All,
    /// One edit at every place, one edit over every selection that starts or ends at the start or
    /// end of a block, and nothing after either. In faded mode, also a letter and Enter in front of
    /// every line.
    Part,
}

pub struct Draft {
    name: String,
    /// The text of each section.
    texts: Vec<String>,
}

/// Reads a file as a draft with one section, and a folder as one with a section for each file.
pub fn read_draft(path: &Path) -> Result<Draft> {
    let context = || format!("couldn't read {}", path.display());
    let name = path.file_name().with_context(context)?;
    let texts = if fs::metadata(path).with_context(context)?.is_dir() {
        let mut files = Vec::new();
        for entry in fs::read_dir(path).with_context(context)? {
            files.push(entry.with_context(context)?.path());
        }
        files.sort();
        let texts = files.iter().map(fs::read_to_string);
        texts.collect::<Result<Vec<_>, _>>()
    } else {
        fs::read_to_string(path).map(|text| vec![text])
    };
    let texts = texts.with_context(context)?;
    ensure!(!texts.is_empty(), "{} has no sections", path.display());
    Ok(Draft {
        name: name.display().to_string(),
        texts,
    })
}

/// Bugs that are listed instead of fixed. Each is the shortest script that repeats it, without its
/// title, and ends with what the editor gives.
#[derive(Default)]
pub struct KnownBugs(BTreeSet<String>);

impl KnownBugs {
    /// Returns an error if a bug on the list no longer happens the way it says.
    pub fn read(path: &Path) -> Result<Self> {
        fs::read_to_string(path)
            .map_err(Error::from)
            .and_then(|file| Self::parse(&file))
            .with_context(|| format!("something is wrong with {}", path.display()))
    }

    fn parse(file: &str) -> Result<Self> {
        let mut bugs = BTreeSet::new();
        for listed in script::parse(file)? {
            let (start, moves) = start_and_moves(&listed)?;
            let now = script(&start, &moves)?.to_string();
            let title = listed.title;
            let listed = ScriptBody(Script {
                title: String::new(),
                ..listed
            });
            let listed = listed.to_string();
            ensure!(
                repeat(&start, &moves).1.is_err(),
                "this bug is fixed, so it has to go from the list: {title}\n{listed}"
            );
            ensure!(
                now == listed,
                "this bug has changed: {title}\n{listed}\nNow it's\n{now}"
            );
            ensure!(
                bugs.insert(listed),
                "this bug is on the list twice: {title}"
            );
        }
        Ok(Self(bugs))
    }

    /// A script that fails, as short as it gets, or `None` if that comes down to one of these bugs.
    #[cfg(test)]
    pub fn new_bug(&self, failing: &Script) -> Result<Option<String>> {
        let (start, moves) = start_and_moves(failing)?;
        let Err(error) = repeat(&start, &moves).1 else {
            return Ok(Some(failing.to_string()));
        };
        let (start, moves) = shorten(&start, &moves, &kind(&error));
        let script = script(&start, &moves)?.to_string();
        Ok((!self.0.contains(&script)).then_some(script))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Count {
    places: usize,
    selections: usize,
    /// Each ends with undoing and redoing everything in it.
    sequences: usize,
}

impl Count {
    fn add(&mut self, other: Self) {
        self.places = self.places.saturating_add(other.places);
        self.selections = self.selections.saturating_add(other.selections);
        self.sequences = self.sequences.saturating_add(other.sequences);
    }
}

pub struct Report {
    drafts: usize,
    count: Count,
    /// How many failures come down to a known bug.
    known: usize,
    /// The other failures.
    groups: Vec<Group>,
}

impl Report {
    pub fn has_failures(&self) -> bool {
        !self.groups.is_empty()
    }

    /// One script for each group of failures. They repeat when `pliny-cli scripts` runs them.
    pub fn scripts(&self) -> String {
        let scripts = self.groups.iter().map(|group| group.script.as_str());
        scripts.collect::<Vec<_>>().join("⟨script⟩\n")
    }
}

impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let failures = self.groups.iter().map(|group| group.failures);
        write!(
            formatter,
            "{} drafts, {} cursor places, {} selections, {} sequences: {} failed from known bugs, \
             and {} others, in {} groups.",
            self.drafts,
            self.count.places,
            self.count.selections,
            self.count.sequences,
            self.known,
            failures.sum::<usize>(),
            self.groups.len()
        )
    }
}

/// Failures that come down to the same script.
struct Group {
    failures: usize,
    script: String,
}

#[derive(Clone, PartialEq, Eq)]
enum Move {
    Run(Command),
    Select(Selection),
}

/// A draft before any command. It's in hidden mode.
#[derive(Clone)]
struct Start {
    texts: Vec<String>,
    selection: Selection,
}

struct Failure {
    draft: usize,
    start: Start,
    moves: Vec<Move>,
    error: Error,
}

#[derive(Clone)]
struct Walk {
    start: Start,
    moves: Vec<Move>,
    document: Document,
    viewpoint: Viewpoint,
    outcome: Outcome,
    /// What was selected before the first command that changed the text.
    changed_from: Option<Selection>,
    /// What was selected after the last one.
    changed_to: Option<Selection>,
}

type Failed = (Vec<Move>, Error);

fn texts(document: &Document) -> Vec<String> {
    let sections = 0..document.section_count();
    let texts = sections.filter_map(|section| document.section_text(section));
    texts.collect()
}

impl Walk {
    fn new(start: Start) -> Self {
        let document = Document::new(start.texts.iter().map(String::as_str));
        Self {
            viewpoint: Viewpoint::new(&document, start.selection, ViewMode::Hidden),
            start,
            moves: Vec::new(),
            document,
            outcome: Outcome::Done,
            changed_from: None,
            changed_to: None,
        }
    }

    /// Selects something in a draft before any command. In faded mode a selection can hold what
    /// hidden mode never lets a writer select, so it's made after changing the mode.
    fn from_selection(draft: &Draft, mode: ViewMode, selection: Selection) -> Result<Self, Failed> {
        let is_hidden = mode == ViewMode::Hidden;
        let first = Selection::cursor(selection.anchor);
        let start = Start {
            texts: draft.texts.clone(),
            selection: if is_hidden { selection } else { first },
        };
        let mut walk = Self::new(start);
        if !is_hidden {
            walk.run(Move::Run(Command::View(mode)))?;
            if !selection.is_cursor() {
                walk.run(Move::Select(selection))?;
            }
        }
        Ok(walk)
    }

    fn run(&mut self, next: Move) -> Result<(), Failed> {
        self.moves.push(next.clone());
        let result = panic::catch_unwind(AssertUnwindSafe(|| self.follow(next)));
        let result = result.unwrap_or_else(|_| Err(anyhow!("it panicked")));
        result.map_err(|error| (self.moves.clone(), error))
    }

    fn follow(&mut self, next: Move) -> Result<()> {
        let command = match next {
            Move::Run(command) => command,
            Move::Select(selection) => {
                self.document.end_run();
                self.viewpoint.select(&self.document, selection);
                self.outcome = Outcome::Done;
                return Ok(());
            }
        };
        let before = texts(&self.document);
        let from = self.viewpoint.selection();
        let after = State {
            file_texts: Vec::new(),
            file_selection: from,
        };
        let is_refusable = matches!(command, Command::Insert(_) | Command::Link(_));
        let (document, viewpoint) = (&mut self.document, &mut self.viewpoint);
        self.outcome = Action::Run(command).run(document, viewpoint, &after, true)?;
        ensure!(
            self.outcome != Outcome::CannotPaste || is_refusable,
            "it can't be pasted"
        );
        if before != texts(&self.document) {
            self.changed_from.get_or_insert(from);
            self.changed_to = Some(self.viewpoint.selection());
        }
        Ok(())
    }

    fn run_all(&mut self, commands: &[Command]) -> Result<(), Failed> {
        let mut commands = commands.iter().cloned();
        commands.try_for_each(|command| self.run(Move::Run(command)))
    }

    /// Checks that undo leads back to the draft it started from, and redo to the one it's in now.
    fn go_back_and_forth(&self) -> Result<(), Failed> {
        let mut walk = self.clone();
        let last = texts(&walk.document);
        for (command, wanted, selection) in [
            (Command::Undo, &self.start.texts, self.changed_from),
            (Command::Redo, &last, self.changed_to),
        ] {
            loop {
                let mut copy = walk.document.clone();
                let changes = if command == Command::Undo {
                    copy.undo()
                } else {
                    copy.redo()
                };
                if changes.is_ok_and(|changes| changes.is_empty()) {
                    break;
                }
                walk.run(Move::Run(command.clone()))?;
            }
            let error = if texts(&walk.document) != *wanted {
                anyhow!("{} everything gives another text", command.name())
            } else if selection.is_some_and(|selection| selection != walk.viewpoint.selection()) {
                anyhow!("{} everything gives another selection", command.name())
            } else {
                continue;
            };
            return Err((walk.moves, error));
        }
        Ok(())
    }
}

fn formats() -> impl Iterator<Item = Command> {
    Format::ALL.into_iter().map(Command::Format)
}

pub const PASTES: [&str; 9] = [
    "word",
    "a **bold** word and a [link](https://example.com)",
    "\n",
    "\n\none\n\n",
    "one\n\nsee [two](https://example.com) x",
    "## Title\n\ntext",
    "- one\n  - two\n- three",
    "> quote",
    "```\nlet x = 1;\n```",
];

fn pastes() -> impl Iterator<Item = Command> {
    PASTES.into_iter().map(|text| Command::Paste(text.into()))
}

fn plain_edits() -> Vec<Vec<Command>> {
    let edits = [
        Command::Type(LETTER.into()),
        Command::Type(" ".into()),
        Command::NewLine,
        Command::LineBreak,
        Command::Backspace,
        Command::Delete,
        Command::Indent,
        Command::Outdent,
    ];
    edits.into_iter().map(|edit| vec![edit]).collect()
}

fn block_commands() -> impl Iterator<Item = Command> {
    let formats = [
        BlockFormat::Heading(2),
        BlockFormat::BulletedList,
        BlockFormat::NumberedList,
        BlockFormat::TaskList,
        BlockFormat::Quote,
        BlockFormat::Paragraph,
    ];
    formats.into_iter().map(Command::Block)
}

/// The commands for tasks, links, and what goes in as a paste would.
fn other_block_commands() -> impl Iterator<Item = Command> {
    [
        Command::ToggleDone,
        Command::Insert(Insertion::SceneBreak),
        Command::Insert(Insertion::CodeBlock),
        Command::Insert(Insertion::Footnote),
        Command::Link("a.md".into()),
        Command::Unlink,
    ]
    .into_iter()
}

/// What to do at a cursor.
fn edits() -> Vec<Vec<Command>> {
    let formatted = formats().map(|format| vec![format, Command::Type(LETTER.into())]);
    let blocks = block_commands().chain(other_block_commands());
    let blocks = blocks.map(|command| vec![command]);
    let words = [Command::DeleteWordBefore, Command::DeleteWordAfter];
    let words = words.into_iter().map(|command| vec![command]);
    let edits = plain_edits().into_iter().chain(words).chain(formatted);
    edits.chain(blocks).collect()
}

/// The symbols that start a heading, list or quote, typed with their space.
fn typed_symbols() -> Vec<Vec<Command>> {
    let keys = [&["#", " "][..], &["-", " "], &["1", ".", " "], &[">", " "]];
    let typed = keys.map(|keys| {
        let keys = keys.iter().map(|key| Command::Type((*key).into()));
        keys.collect()
    });
    typed.into()
}

/// What to do with a selection. The direction shows in what's selected after formatting it or
/// undoing something.
fn edits_of_selection(is_backwards: bool) -> Vec<Command> {
    let letter = Command::Type(LETTER.into());
    if is_backwards {
        let list = Command::Block(BlockFormat::BulletedList);
        return vec![letter, Command::Format(Format::Bold), list];
    }
    let others = [
        Command::NewLine,
        Command::LineBreak,
        Command::Backspace,
        Command::Delete,
        Command::Cut,
        Command::Indent,
        Command::Outdent,
    ];
    let edits = iter::once(letter).chain(others);
    let edits = edits.chain(formats()).chain(block_commands());
    let edits = edits.chain(other_block_commands());
    edits.chain(pastes()).collect()
}

fn is_blank(block: &ViewBlock) -> bool {
    block.kind == BlockKind::Blank
}

fn block_at(blocks: &BlockList<ViewBlock>, offset: usize) -> usize {
    let above = blocks
        .iter()
        .take_while(|block| block.source.end < offset)
        .count();
    above.min(blocks.len().saturating_sub(1))
}

/// Every place in a section where a writer can put the cursor.
fn places(document: &Document, section: usize, mode: ViewMode) -> Vec<Position> {
    let texts = document.section_text(section);
    let Some((text, view)) = texts.zip(View::new(document, section, mode)) else {
        return Vec::new();
    };
    let offsets = text.grapheme_indices(true).map(|(offset, _)| offset);
    let offsets = offsets.chain([text.len()]);
    let offsets =
        offsets.filter(|offset| view.source_offset(view.screen_position(*offset)) == Some(*offset));
    offsets.map(|offset| Position { section, offset }).collect()
}

/// The other places in the block that a cursor is in, in the ones right above and below, and on the
/// blank lines between.
fn places_nearby(document: &Document, cursor: Position, mode: ViewMode) -> Vec<Position> {
    let Some(view) = View::new(document, cursor.section, mode) else {
        return Vec::new();
    };
    let blocks = view.blocks();
    let index = block_at(blocks, cursor.offset);
    let above = blocks.iter().take(index).rfind(|block| !is_blank(block));
    let below = blocks.iter().skip(index + 1).find(|block| !is_blank(block));
    let start = above.map_or(0, |above| above.source.start);
    let end = below.map_or(usize::MAX, |below| below.source.end);
    let mut places = places(document, cursor.section, mode);
    places.retain(|place| *place != cursor && (start..=end).contains(&place.offset));
    places
}

/// Does some work for each job on several threads. The results are in the order of the jobs.
fn for_each<T: Sync, R: Send>(threads: usize, jobs: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                while let Some((index, job)) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    jobs.get(index).map(|job| (index, job))
                } {
                    let result = work(job);
                    let mut results = results.lock().unwrap_or_else(|error| error.into_inner());
                    results.push((index, result));
                }
            });
        }
    });
    let mut results = results
        .into_inner()
        .unwrap_or_else(|error| error.into_inner());
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// One draft in one mode, and where to edit it.
struct Job {
    draft: usize,
    mode: ViewMode,
    place: Position,
    does_select: bool,
}

/// A draft after one edit, and where the cursor goes for the next.
struct Return {
    draft: usize,
    walk: Walk,
    places: Vec<Position>,
}

#[derive(Default)]
struct Found {
    count: Count,
    failures: Vec<Failure>,
    edited: Vec<Walk>,
}

impl Found {
    fn keep(&mut self, draft: usize, start: &Start, result: Result<(), Failed>) -> bool {
        self.count.sequences = self.count.sequences.saturating_add(1);
        match result {
            Ok(()) => true,
            Err((moves, error)) => {
                self.failures.push(Failure {
                    draft,
                    start: start.clone(),
                    moves,
                    error,
                });
                false
            }
        }
    }
}

struct Sweep<'a> {
    drafts: &'a [Draft],
    extent: Extent,
}

impl Sweep<'_> {
    fn run(&self, job: &Job) -> Found {
        let Some(draft) = self.drafts.get(job.draft) else {
            return Found::default();
        };
        if job.does_select {
            self.select(draft, job)
        } else {
            self.edit(draft, job)
        }
    }

    /// Does every edit at one place, and every edit again after each of those.
    fn edit(&self, draft: &Draft, job: &Job) -> Found {
        let mut found = Found::default();
        found.count.places = 1;
        let walk = Walk::from_selection(draft, job.mode, Selection::cursor(job.place));
        let start = Start {
            texts: draft.texts.clone(),
            selection: Selection::cursor(job.place),
        };
        let walk = match walk {
            Ok(walk) => walk,
            Err(failed) => {
                found.keep(job.draft, &start, Err(failed));
                return found;
            }
        };
        let plain = plain_edits();
        let view = View::new(&walk.document, job.place.section, job.mode);
        let starts_text = view.is_some_and(|view| {
            let place = view.screen_position(job.place.offset);
            let block = view.blocks().get(place.block);
            let is_text =
                |block: &ViewBlock| matches!(block.kind, BlockKind::Paragraph | BlockKind::Blank);
            place.offset == 0 && block.is_some_and(is_text)
        });
        let symbols = if starts_text {
            typed_symbols()
        } else {
            Vec::new()
        };
        let is_line_start = draft.texts.get(job.place.section).is_some_and(|text| {
            let above = text.get(..job.place.offset).unwrap_or("");
            above.is_empty() || above.ends_with(['\n', '\r'])
        });
        // With two edits at every place, this is one of them.
        let is_new = self.extent == Extent::Part && job.mode == ViewMode::Faded && is_line_start;
        let in_front = is_new.then(|| vec![Command::Type(LETTER.into()), Command::NewLine]);
        let pastes = pastes().map(|paste| vec![paste]);
        let first = edits().into_iter().chain(pastes);
        for first in first.chain(symbols).chain(in_front) {
            let mut once = walk.clone();
            let result = once.run_all(&first).and_then(|()| once.go_back_and_forth());
            if !found.keep(job.draft, &start, result) || self.extent == Extent::Part {
                continue;
            }
            for second in edits() {
                let mut twice = once.clone();
                let result = twice.run_all(&second);
                let result = result.and_then(|()| twice.go_back_and_forth());
                found.keep(job.draft, &start, result);
            }
            if plain.contains(&first) {
                found.edited.push(once);
            }
        }
        found
    }

    /// Does every edit over the selections from one place to every later one.
    fn select(&self, draft: &Draft, job: &Job) -> Found {
        let mut found = Found::default();
        let document = Document::new(draft.texts.iter().map(String::as_str));
        let is_edge = |place: Position| {
            let view = View::new(&document, place.section, job.mode);
            view.is_some_and(|view| {
                let mut blocks = view.blocks().iter();
                blocks.any(|block| [block.source.start, block.source.end].contains(&place.offset))
            })
        };
        let sections = job.place.section..draft.texts.len();
        let ends = sections.flat_map(|section| places(&document, section, job.mode));
        let ends = ends.filter(|end| *end > job.place);
        let ends =
            ends.filter(|end| self.extent == Extent::All || is_edge(job.place) || is_edge(*end));
        for end in ends {
            for is_backwards in [false, true] {
                let (anchor, head) = if is_backwards {
                    (end, job.place)
                } else {
                    (job.place, end)
                };
                let selection = Selection { anchor, head };
                let start = Start {
                    texts: draft.texts.clone(),
                    selection,
                };
                found.count.selections = found.count.selections.saturating_add(1);
                let walk = match Walk::from_selection(draft, job.mode, selection) {
                    Ok(walk) => walk,
                    Err(failed) => {
                        found.keep(job.draft, &start, Err(failed));
                        continue;
                    }
                };
                for command in edits_of_selection(is_backwards) {
                    let mut walk = walk.clone();
                    let result = walk.run_all(&[command]);
                    let result = result.and_then(|()| walk.go_back_and_forth());
                    found.keep(job.draft, &walk.start, result);
                }
            }
        }
        found
    }

    /// Moves the cursor to each place near the edit, and does each plain edit there.
    fn return_to(job: &Return) -> Found {
        let mut found = Found::default();
        for place in &job.places {
            for second in plain_edits() {
                let mut walk = job.walk.clone();
                let result = walk.run(Move::Select(Selection::cursor(*place)));
                let result = result.and_then(|()| walk.run_all(&second));
                let result = result.and_then(|()| walk.go_back_and_forth());
                found.keep(job.draft, &walk.start, result);
            }
        }
        found
    }
}

/// Tries every edit at every place in some drafts, in both modes, and checks each one.
pub fn run(
    drafts: &[Draft],
    extent: Extent,
    known_bugs: &KnownBugs,
    threads: usize,
) -> Result<Report> {
    let mut jobs = Vec::new();
    for (index, draft) in drafts.iter().enumerate() {
        let document = Document::new(draft.texts.iter().map(String::as_str));
        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            let sections = 0..draft.texts.len();
            for place in sections.flat_map(|section| places(&document, section, mode)) {
                jobs.extend([false, true].map(|does_select| Job {
                    draft: index,
                    mode,
                    place,
                    does_select,
                }));
            }
        }
    }
    let sweep = Sweep { drafts, extent };
    let mut found = for_each(threads, &jobs, |job| sweep.run(job));

    // The same edit at several places can leave the same text, and only the text and the place of
    // the cursor matter once that moves.
    let mut returns: BTreeMap<(usize, bool, Vec<String>), Return> = BTreeMap::new();
    for (job, found) in jobs.iter().zip(&mut found) {
        for walk in std::mem::take(&mut found.edited) {
            let cursor = walk.viewpoint.selection().head;
            let places = places_nearby(&walk.document, cursor, job.mode);
            let key = (
                job.draft,
                job.mode == ViewMode::Faded,
                texts(&walk.document),
            );
            let entry = returns.entry(key).or_insert_with(|| Return {
                draft: job.draft,
                walk,
                places: Vec::new(),
            });
            entry.places.extend(places);
            entry.places.sort_unstable();
            entry.places.dedup();
        }
    }
    let returns: Vec<Return> = returns.into_values().collect();
    found.extend(for_each(threads, &returns, Sweep::return_to));

    let mut count = Count::default();
    let mut failures = Vec::new();
    for found in found {
        count.add(found.count);
        failures.extend(found.failures);
    }
    let (known, groups) = group(drafts, failures, known_bugs, threads)?;
    Ok(Report {
        drafts: drafts.len(),
        count,
        known,
        groups,
    })
}

/// What went wrong, without the text it happened in.
fn kind(error: &Error) -> String {
    let error = error.root_cause().to_string();
    let first = error.lines().next().unwrap_or("");
    let is_detail = |character: char| "\"[{(0123456789".contains(character);
    let first = first.split(is_detail).next().unwrap_or("");
    first.trim_end().into()
}

fn names(moves: &[Move]) -> String {
    let names = moves.iter().map(|next| match next {
        Move::Run(command) => Action::Run(command.clone()).to_string(),
        Move::Select(_) => Action::Select.to_string(),
    });
    names.collect::<Vec<_>>().join(", ")
}

/// Counts the failures that come down to a known bug, and puts the others that end up as the same
/// script together. The first new one of a sort stands for the rest of it.
fn group(
    drafts: &[Draft],
    failures: Vec<Failure>,
    known_bugs: &KnownBugs,
    threads: usize,
) -> Result<(usize, Vec<Group>)> {
    let mut sorts: BTreeMap<_, Vec<Failure>> = BTreeMap::new();
    for failure in failures {
        let sort = (
            failure.draft,
            kind(&failure.error),
            names(&failure.moves),
            surroundings(&failure),
        );
        sorts.entry(sort).or_default().push(failure);
    }
    let sorts: Vec<Vec<Failure>> = sorts.into_values().collect();
    let shortened = for_each(threads, &sorts, |failures| {
        for (known, failure) in failures.iter().enumerate() {
            let (start, moves) = shorten(&failure.start, &failure.moves, &kind(&failure.error));
            let script = script(&start, &moves)?.to_string();
            if !known_bugs.0.contains(&script) {
                return Ok((known, Some(script)));
            }
        }
        Ok::<_, Error>((failures.len(), None))
    });
    let mut all_known: usize = 0;
    let mut groups: BTreeMap<(String, String), (usize, &Failure)> = BTreeMap::new();
    for (failures, shortened) in sorts.iter().zip(shortened) {
        let (known, new) = shortened?;
        all_known = all_known.saturating_add(known);
        if let Some((failure, script)) = failures.first().zip(new) {
            let key = (kind(&failure.error), script);
            let (count, _) = groups.entry(key).or_insert((0, failure));
            *count = count.saturating_add(failures.len().saturating_sub(known));
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    let groups = groups
        .into_iter()
        .map(|((kind, script), (failures, first))| {
            let draft = drafts.get(first.draft).map_or("", |draft| &draft.name);
            let title = format!("{failures} failures, such as in {draft}: {kind}");
            Group {
                failures,
                script: format!("{title}\n{script}"),
            }
        });
    Ok((all_known, groups.collect()))
}

/// The kinds of the blocks that a failure starts in, and whether it starts at an edge of them.
fn surroundings(failure: &Failure) -> String {
    let document = Document::new(failure.start.texts.iter().map(String::as_str));
    let mut selections = failure.moves.iter().filter_map(|next| match next {
        Move::Select(selection) => Some(selection),
        Move::Run(_) => None,
    });
    let selection = selections.next_back().unwrap_or(&failure.start.selection);
    let ends = [selection.start(), selection.end()].map(|place| {
        let view = View::new(&document, place.section, ViewMode::Hidden)?;
        let block = view.blocks().get(block_at(view.blocks(), place.offset))?;
        let containers = block.containers.iter().map(|container| &container.kind);
        let edges = [block.source.start, block.source.end].map(|edge| edge == place.offset);
        Some(format!(
            "{:?} {:?} {edges:?}",
            block.kind,
            containers.collect::<Vec<_>>()
        ))
    });
    format!("{ends:?}")
}

fn repeat(start: &Start, moves: &[Move]) -> (Walk, Result<(), Error>) {
    let mut walk = Walk::new(start.clone());
    for next in moves {
        if let Err((_, error)) = walk.run(next.clone()) {
            return (walk, Err(error));
        }
    }
    let result = walk.go_back_and_forth().map_err(|(_, error)| error);
    (walk, result)
}

/// Leaves out what isn't needed for a failure of the wanted kind.
fn shorten(start: &Start, moves: &[Move], wanted: &str) -> (Start, Vec<Move>) {
    let fails = |start: &Start, moves: &[Move]| {
        let holds = |position: &Position| {
            let text = start.texts.get(position.section);
            text.is_some_and(|text| text.is_char_boundary(position.offset))
        };
        [start.selection.anchor, start.selection.head]
            .iter()
            .all(holds)
            && repeat(start, moves)
                .1
                .is_err_and(|error| kind(&error) == wanted)
    };
    let (mut start, mut moves) = (start.clone(), moves.to_vec());
    if let Some(shorter) = later_starts(&start, &moves)
        .into_iter()
        .rfind(|(start, moves)| fails(start, moves))
    {
        (start, moves) = shorter;
    }
    let forwards = Start {
        selection: Selection {
            anchor: start.selection.start(),
            head: start.selection.end(),
        },
        ..start.clone()
    };
    if fails(&forwards, &moves) {
        start = forwards;
    }
    for simpler in simpler_moves(&moves) {
        if fails(&start, &simpler) {
            moves = simpler;
            break;
        }
    }
    loop {
        let length = start.texts.iter().map(String::len).sum::<usize>();
        let sections = start.texts.len();
        for section in (0..start.texts.len()).rev() {
            let shorter = without_section(&start, &moves, section);
            if let Some(shorter) = shorter.filter(|(start, moves)| fails(start, moves)) {
                (start, moves) = shorter;
            }
        }
        for is_line in [true, false] {
            for (section, range) in parts(&start, is_line).into_iter().rev() {
                let shorter = without(&start, &moves, section, &range);
                if let Some(shorter) = shorter.filter(|(start, moves)| fails(start, moves)) {
                    (start, moves) = shorter;
                }
            }
        }
        let new_length = start.texts.iter().map(String::len).sum::<usize>();
        if (new_length, start.texts.len()) == (length, sections) {
            break;
        }
    }
    let is_letter = |character: char| character.is_ascii_alphabetic();
    let plain = Start {
        texts: start
            .texts
            .iter()
            .map(|text| text.replace(is_letter, "a"))
            .collect(),
        ..start.clone()
    };
    if fails(&plain, &moves) {
        start = plain;
    }
    (start, moves)
}

/// Commands that could go wrong in the same way, from the simplest up: in hidden mode, with bold in
/// place of every format, and with Backspace in place of the last one.
fn simpler_moves(moves: &[Move]) -> Vec<Vec<Move>> {
    let is_view = |next: &&Move| !matches!(next, Move::Run(Command::View(_)));
    let hidden: Vec<Move> = moves.iter().filter(is_view).cloned().collect();
    let others = [hidden, moves.to_vec()].into_iter();
    let simpler = others.flat_map(|moves| {
        let in_bold = moves.iter().map(|next| match next {
            Move::Run(Command::Format(_)) => Move::Run(Command::Format(Format::Bold)),
            other => other.clone(),
        });
        let in_bold: Vec<Move> = in_bold.collect();
        let mut with_backspace = in_bold.clone();
        if let Some(last) = with_backspace.last_mut()
            && !matches!(last, Move::Run(Command::Format(_)))
        {
            *last = Move::Run(Command::Backspace);
        }
        [with_backspace, in_bold, moves]
    });
    simpler.collect()
}

/// The same commands without the first ones, from the draft that those lead to.
fn later_starts(start: &Start, moves: &[Move]) -> Vec<(Start, Vec<Move>)> {
    let mut walk = Walk::new(start.clone());
    let mut starts = Vec::new();
    for (index, next) in (1..).zip(moves) {
        if walk.run(next.clone()).is_err() {
            break;
        }
        let mode = walk.viewpoint.mode();
        let selection = walk.viewpoint.selection();
        if mode == ViewMode::Faded && !selection.is_cursor() {
            continue;
        }
        let start = Start {
            texts: texts(&walk.document),
            selection,
        };
        let view = (mode == ViewMode::Faded).then_some(Move::Run(Command::View(mode)));
        let rest = moves.iter().skip(index).cloned();
        starts.push((start, view.into_iter().chain(rest).collect()));
    }
    starts
}

/// The lines or characters of a draft.
fn parts(start: &Start, is_line: bool) -> Vec<(usize, std::ops::Range<usize>)> {
    let mut parts = Vec::new();
    for (section, text) in start.texts.iter().enumerate() {
        let pieces: Vec<&str> = if is_line {
            text.split_inclusive('\n').collect()
        } else {
            text.graphemes(true).collect()
        };
        let mut offset: usize = 0;
        for piece in pieces {
            let end = offset.saturating_add(piece.len());
            parts.push((section, offset..end));
            offset = end;
        }
    }
    parts
}

fn move_places(
    start: &Start,
    moves: &[Move],
    place: impl Fn(Position) -> Option<Position>,
) -> Option<(Selection, Vec<Move>)> {
    let selection = |selection: Selection| {
        Some(Selection {
            anchor: place(selection.anchor)?,
            head: place(selection.head)?,
        })
    };
    let moves = moves.iter().map(|next| match next {
        Move::Select(selected) => Some(Move::Select(selection(*selected)?)),
        Move::Run(command) => Some(Move::Run(command.clone())),
    });
    Some((selection(start.selection)?, moves.collect::<Option<_>>()?))
}

fn without_section(start: &Start, moves: &[Move], section: usize) -> Option<(Start, Vec<Move>)> {
    let (selection, moves) = move_places(start, moves, |position| {
        let above = usize::from(position.section > section);
        (position.section != section).then_some(Position {
            section: position.section.saturating_sub(above),
            ..position
        })
    })?;
    let texts = start.texts.iter().enumerate();
    let texts = texts.filter(|(index, _)| *index != section);
    let texts: Vec<String> = texts.map(|(_, text)| text.clone()).collect();
    (!texts.is_empty()).then_some((Start { texts, selection }, moves))
}

fn without(
    start: &Start,
    moves: &[Move],
    section: usize,
    range: &std::ops::Range<usize>,
) -> Option<(Start, Vec<Move>)> {
    let (selection, moves) = move_places(start, moves, |position| {
        let offset = if position.section != section || position.offset <= range.start {
            position.offset
        } else {
            let after = position.offset.saturating_sub(range.end);
            range.start.saturating_add(after)
        };
        Some(Position { offset, ..position })
    })?;
    let mut texts = start.texts.clone();
    let text = texts.get_mut(section)?;
    *text = [text.get(..range.start)?, text.get(range.end..)?].concat();
    Some((Start { texts, selection }, moves))
}

/// What a sweep would do to repeat a script. It starts after the last change that no command made,
/// and leaves out the pauses.
fn start_and_moves(script: &Script) -> Result<(Start, Vec<Move>)> {
    let is_change = |step: &Step| matches!(step.action, Action::Change(_));
    let last_change = script.steps.iter().rposition(is_change);
    let start = last_change.map_or(0, |change| change.saturating_add(1));
    let (above, steps) = script.steps.split_at(start);
    let before = above.last().map_or(&script.before, |step| &step.after);
    let (document, viewpoint) = before.open()?;
    let start = Start {
        texts: texts(&document),
        selection: viewpoint.selection(),
    };
    let mode = above.iter().rev().find_map(|step| match step.action {
        Action::Run(Command::View(mode)) => Some(mode),
        _ => None,
    });
    let view = mode.filter(|mode| *mode != ViewMode::Hidden);
    let mut moves = Vec::from_iter(view.map(|mode| Move::Run(Command::View(mode))));
    let mut previous = before;
    for step in steps {
        match &step.action {
            Action::Run(command) => moves.push(Move::Run(command.clone())),
            Action::TypeAtOnce(text) => moves.push(Move::Run(Command::Type(text.clone()))),
            Action::Select => {
                let selection = document_selection(&document, step.after.file_selection)?;
                moves.push(Move::Select(selection));
            }
            Action::PasteHtml { plain_text, html } => {
                let (document, viewpoint) = previous.open()?;
                let text = pasted_html(html, plain_text, &document, &viewpoint)?;
                moves.push(Move::Run(Command::Paste(text)));
            }
            Action::Pause | Action::Refused | Action::Copied(_) | Action::Change(_) => {}
            Action::Quotes(_) | Action::Replacement(_) | Action::Search(_) => {
                bail!(
                    "the sweep has no substitutions or search, so it can't repeat {}",
                    step.action
                )
            }
        }
        previous = &step.after;
    }
    Ok((start, moves))
}

/// A failure as a script without its title. The last command leaves what the script says, because
/// what's wrong with that is up to the check.
fn script(start: &Start, moves: &[Move]) -> Result<ScriptBody> {
    let mut moves = moves.to_vec();
    let mut walk = Walk::new(start.clone());
    let before = State::of(&walk.document, &walk.viewpoint)?;
    if moves.iter().all(|next| walk.run(next.clone()).is_ok())
        && let Err((longer, _)) = walk.go_back_and_forth()
    {
        moves = longer;
    }
    let mut walk = Walk::new(start.clone());
    let mut steps = Vec::new();
    for next in moves {
        let action = match &next {
            Move::Run(command) => Action::Run(command.clone()),
            Move::Select(_) => Action::Select,
        };
        let result = walk.run(next);
        let mut step = |action| -> Result<()> {
            steps.push(Step {
                line: 0,
                action,
                after: State::of(&walk.document, &walk.viewpoint)?,
            });
            Ok(())
        };
        step(action)?;
        if result.is_ok()
            && matches!(
                walk.outcome,
                Outcome::CannotFormat | Outcome::CannotPaste | Outcome::NoLink | Outcome::NoTask
            )
        {
            step(Action::Refused)?;
        }
    }
    Ok(ScriptBody(Script {
        title: String::new(),
        before,
        steps,
    }))
}

struct ScriptBody(Script);

impl fmt::Display for ScriptBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let script = self.0.to_string();
        formatter.write_str(script.strip_prefix('\n').unwrap_or(&script))
    }
}

#[cfg(test)]
pub const KNOWN_BUGS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/known-bugs.txt");

#[cfg(test)]
mod tests {
    use pliny_doc::{FormatState, ParagraphStyle, SelectedStyle, choose_style};

    use super::*;

    fn drafts() -> Vec<Draft> {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/drafts");
        let entries = fs::read_dir(folder).unwrap();
        let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
        paths.sort();
        paths.iter().map(|path| read_draft(path).unwrap()).collect()
    }

    fn cursor(section: usize, offset: usize) -> Selection {
        Selection::cursor(Position { section, offset })
    }

    #[test]
    fn every_edit_at_every_place_works() {
        let threads = thread::available_parallelism().unwrap().get();
        let known_bugs = KnownBugs::read(Path::new(KNOWN_BUGS)).unwrap();
        let report = run(&drafts(), Extent::Part, &known_bugs, threads).unwrap();
        assert!(!report.has_failures(), "{report}\n\n{}", report.scripts());
    }

    /// Runs every command that a button can, and checks that its state changed the way the state
    /// before said it would.
    fn check_buttons(document: &Document, viewpoint: &Viewpoint) -> Vec<String> {
        let before = viewpoint.format_state(document).unwrap();
        let mut problems = Vec::new();
        let mut check = |command: Command, state: fn(&FormatState) -> bool| {
            let (mut document, mut viewpoint) = (document.clone(), viewpoint.clone());
            let outcome = command.run(&mut document, &mut viewpoint).unwrap();
            let after = viewpoint.format_state(&document).unwrap();
            if outcome == Outcome::Done && state(&after) == state(&before) {
                problems.push(format!("{} stays {}", command.name(), state(&before)));
            }
        };
        check(Command::Format(Format::Bold), |it| {
            it.formats.contains(Format::Bold)
        });
        check(Command::Format(Format::Italic), |it| {
            it.formats.contains(Format::Italic)
        });
        check(Command::Format(Format::Strikethrough), |it| {
            it.formats.contains(Format::Strikethrough)
        });
        check(Command::Block(BlockFormat::BulletedList), |it| {
            it.is_bulleted_list
        });
        check(Command::Block(BlockFormat::NumberedList), |it| {
            it.is_numbered_list
        });
        for style in [
            ParagraphStyle::Text,
            ParagraphStyle::Heading(2),
            ParagraphStyle::Quote,
        ] {
            let start = State::of(document, viewpoint).unwrap();
            let (mut document, mut viewpoint) = (document.clone(), viewpoint.clone());
            let outcome = choose_style(&mut document, &mut viewpoint, style).unwrap();
            let after = viewpoint.format_state(&document).unwrap().style;
            // A heading without text leaves an empty line, and that isn't a paragraph in a selection.
            let is_empty = after == SelectedStyle::Unavailable
                && viewpoint
                    .copy(&document)
                    .unwrap()
                    .is_some_and(|text| text.trim().is_empty());
            if outcome == Outcome::Done && after != SelectedStyle::Shared(style) && !is_empty {
                problems.push(format!("{style:?} gives {after:?}"));
            }
            let undone = Command::Undo.run(&mut document, &mut viewpoint).unwrap();
            assert_eq!(undone, Outcome::Done);
            if State::of(&document, &viewpoint).unwrap() != start {
                problems.push(format!("{style:?} takes more than one undo"));
            }
        }
        problems
    }

    /// Whether a place is on the line of symbols under a heading. A block command takes that line
    /// away, and leaves the cursor below the paragraph.
    fn is_under_heading(document: &Document, place: Position) -> bool {
        let view = View::new(document, place.section, ViewMode::Faded).unwrap();
        let block = view
            .blocks()
            .get(block_at(view.blocks(), place.offset))
            .unwrap();
        let text = document.section_text(place.section).unwrap();
        matches!(block.kind, BlockKind::Heading(_))
            && block.source.start < place.offset
            && text[block.source.start..place.offset].contains('\n')
    }

    #[test]
    fn buttons_show_what_their_commands_do() {
        let threads = thread::available_parallelism().unwrap().get();
        let drafts = drafts();
        let jobs: Vec<_> = drafts
            .iter()
            .flat_map(|draft| [ViewMode::Hidden, ViewMode::Faded].map(|mode| (draft, mode)))
            .collect();
        let problems = for_each(threads, &jobs, |(draft, mode)| {
            let document = Document::new(draft.texts.iter().map(String::as_str));
            let mut problems = Vec::new();
            for section in 0..document.section_count() {
                let mut places = places(&document, section, *mode);
                places.retain(|place| !is_under_heading(&document, *place));
                for (index, place) in places.iter().enumerate() {
                    let ends = [0, 1, 7, 60].map(|far| places.get(index + far));
                    for end in ends.into_iter().flatten() {
                        let selection = Selection {
                            anchor: *place,
                            head: *end,
                        };
                        let viewpoint = Viewpoint::new(&document, selection, *mode);
                        for problem in check_buttons(&document, &viewpoint) {
                            let range = place.offset..end.offset;
                            let name = &draft.name;
                            problems.push(format!("{name}, {mode:?}, {range:?}: {problem}"));
                        }
                    }
                }
            }
            problems
        });
        let problems = problems.concat();
        assert!(
            problems.is_empty(),
            "{}:\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    #[test]
    fn a_known_bug_has_to_happen_as_listed() {
        let file = fs::read_to_string(KNOWN_BUGS).unwrap();
        let bug = file.split("⟨script⟩\n").next().unwrap();
        let result = |file: &str| match KnownBugs::parse(file) {
            Ok(bugs) => format!("{} bugs", bugs.0.len()),
            Err(error) => error.to_string().split(':').next().unwrap().into(),
        };

        assert_eq!(result(bug), "1 bugs");
        assert_eq!(
            result(&[bug, bug].join("⟨script⟩\n")),
            "this bug is on the list twice"
        );
        assert_eq!(
            result("title\n\n⟦⟧a\n> edit.delete\n⟦⟧\n"),
            "this bug is fixed, so it has to go from the list"
        );
        let (before, after) = bug.rsplit_once('⟧').unwrap();
        assert_eq!(
            result(&[before, "⟧x", after].concat()),
            "this bug has changed"
        );
    }

    #[test]
    fn a_folder_is_one_draft_with_a_section_for_each_file() {
        let drafts = drafts();
        let draft = drafts.iter().find(|draft| draft.name == "two-sections");

        assert_eq!(draft.unwrap().texts.len(), 2);
    }

    #[test]
    fn a_cursor_goes_everywhere_but_between_hidden_symbols() {
        let document = Document::new(["a **b**\r\n"]);
        let offsets = |mode| -> Vec<usize> {
            let places = places(&document, 0, mode).into_iter();
            places.map(|place| place.offset).collect()
        };

        assert_eq!(offsets(ViewMode::Faded), [0, 1, 2, 3, 4, 5, 6, 7, 9]);
        assert_eq!(offsets(ViewMode::Hidden), [0, 1, 2, 5, 9]);
    }

    #[test]
    fn a_failure_shortens_to_what_repeats_it() {
        let start = Start {
            texts: vec!["one\n\ntwo 3\n".into(), "four".into()],
            selection: cursor(0, 10),
        };
        let moves = vec![Move::Select(cursor(0, 9)), Move::Run(Command::Backspace)];

        let (start, moves) = without_section(&start, &moves, 1).unwrap();
        assert!(without_section(&start, &moves, 0).is_none());
        let (start, moves) = without(&start, &moves, 0, &(0..5)).unwrap();

        assert_eq!(start.texts, ["two 3\n"]);
        assert_eq!(start.selection, cursor(0, 5));
        assert!(moves[0] == Move::Select(cursor(0, 4)));
    }

    #[test]
    fn failures_of_one_sort_say_the_same_whatever_the_text() {
        let first = anyhow!("it gives \"one\" at 3").context("typing went wrong");
        let second = anyhow!("it gives \"two\" at 4");

        assert_eq!(kind(&first), "it gives");
        assert_eq!(kind(&first), kind(&second));
    }
}
