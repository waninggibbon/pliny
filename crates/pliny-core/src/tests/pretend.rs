use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use fastrand::Rng;
use pliny_doc::{Change, Document, Edit, Origin, Position, Selection};

use crate::{
    Asked, Draft, EntryKind, Event, FileAccess, FileError, FileSince, FileVersion, Finished,
    FolderEntry, Recovered, find_recoverable,
    recovery::{Copy, fingerprint, parse_name},
};

/// What the plan allows a crash to lose.
const ALLOWED_LOSS: Duration = Duration::from_secs(2);
const KEY: Duration = Duration::from_millis(90);
const WRITE_TIME: Duration = Duration::from_millis(300);
const READ_TIME: Duration = Duration::from_millis(20);
pub const POST: &str = "/blog/post.md";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Moment {
    Before,
    Middle,
    After,
}

pub const MOMENTS: [Moment; 3] = [Moment::Before, Moment::Middle, Moment::After];

/// A pretend disk. Reading and writing takes time and can fail or crash.
#[derive(Default)]
pub struct Disk {
    pub drafts: BTreeMap<PathBuf, Vec<u8>>,
    /// Folders that are there without a draft anywhere in them.
    pub folders: BTreeSet<PathBuf>,
    pub app: BTreeMap<String, Vec<u8>>,
    /// The files in the `.pliny` folders of projects, by their whole path.
    pub project: BTreeMap<PathBuf, Vec<u8>>,
    pub repositories: BTreeSet<PathBuf>,
    /// Why it can't tell whether a folder is in a git repository.
    pub git_problem: Option<FileError>,
    pub operations: usize,
    /// Counts operations since the start.
    pub crashes: Vec<(usize, Moment)>,
    has_crashed: bool,
    /// How long the current work has taken.
    elapsed: Duration,
    pub draft_problem: Option<FileError>,
    /// Drafts and folders that can't be read.
    pub unreadable: BTreeMap<PathBuf, FileError>,
    pub app_problem: Option<FileError>,
    /// Files in the app folder can't be removed.
    pub keeps_app_files: bool,
    /// Makes one of this many operations fail.
    pub random_failures: Option<(Rng, u32)>,
    app_has_failed: bool,
    /// Another app writes this after so many more operations.
    pub other_app: Option<(usize, Option<Vec<u8>>)>,
    pub writes: usize,
    /// The files that have what another app wrote.
    by_others: BTreeSet<PathBuf>,
    /// What another app wrote and the document was opened with.
    opened: Option<Vec<u8>>,
    /// What another app wrote over or deleted before Pliny looked at the file again.
    lost_by_others: Vec<Vec<u8>>,
    /// The same, but Pliny has looked. From then on it has to keep the text, and a crash can lose
    /// it only during that work or while the app folder can't be written.
    lost_and_noticed: Vec<Vec<u8>>,
    mistakes: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Files(Arc<Mutex<Disk>>);

impl Files {
    pub fn disk(&self) -> MutexGuard<'_, Disk> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does what's asked, or only the part of it that a crash leaves.
    fn operation<T>(
        &self,
        is_draft: bool,
        time: Duration,
        whole: impl FnOnce(&mut Disk) -> Result<T, FileError>,
        half: impl FnOnce(&mut Disk),
    ) -> Result<T, FileError> {
        let mut disk = self.disk();
        let crashed = Err(FileError::Other("crashed".into()));
        if disk.has_crashed {
            return crashed;
        }
        match disk.other_app.take() {
            Some((0, text)) => disk.write_as_other(text.as_deref()),
            Some((count, text)) => disk.other_app = Some((count - 1, text)),
            None => {}
        }
        let number = disk.operations;
        disk.operations += 1;
        let crash = disk.crashes.iter().find(|crash| crash.0 == number);
        let crash = crash.map(|crash| crash.1);
        disk.has_crashed = crash.is_some();
        match crash {
            Some(Moment::Before) => return crashed,
            Some(Moment::Middle) => {
                disk.elapsed += time;
                half(&mut disk);
                return crashed;
            }
            _ => disk.elapsed += time,
        }
        let is_unlucky = disk
            .random_failures
            .as_mut()
            .is_some_and(|(random, one_in)| random.u32(0..*one_in) == 0);
        let problem = if is_draft {
            disk.draft_problem.clone()
        } else {
            disk.app_problem.clone()
        };
        let problem = problem.or(is_unlucky.then(|| FileError::Other("bad luck".into())));
        if let Some(problem) = problem {
            disk.app_has_failed |= !is_draft;
            return Err(problem);
        }
        let result = whole(&mut disk);
        if crash.is_some() { crashed } else { result }
    }
}

impl Disk {
    pub fn text(&self, path: &str) -> Option<&str> {
        Some(str::from_utf8(self.drafts.get(Path::new(path))?).unwrap())
    }

    pub fn copies(&self) -> impl Iterator<Item = (&str, &[u8])> {
        let files = self.app.iter();
        let copies = files.filter(|(path, _)| path.starts_with("copies/"));
        copies.map(|(path, contents)| (path.as_str(), contents.as_slice()))
    }

    pub fn has_copy(&self, text: &str) -> bool {
        self.copies()
            .any(|(_, contents)| contents == text.as_bytes())
    }

    /// The newest of each draft. Leaves out the ones that a crash cut off, because nothing removes
    /// those.
    pub fn recovery_copies(&self) -> Vec<String> {
        let files = self.app.iter().filter_map(|(path, contents)| {
            let (id, number) = parse_name(path.strip_prefix("recovery/")?)?;
            Some((id, number, Copy::decode(contents)?.text.to_string()))
        });
        let mut newest = BTreeMap::new();
        for (id, number, text) in files {
            let entry = newest.entry(id).or_insert((0, String::new()));
            if number > entry.0 {
                *entry = (number, text);
            }
        }
        newest.into_values().map(|(_, text)| text).collect()
    }

    /// Writes the post, or deletes it.
    pub fn write_as_other(&mut self, text: Option<&[u8]>) {
        let path = PathBuf::from(POST);
        if self.drafts.get(&path).map(Vec::as_slice) == text {
            return;
        }
        let old = match text {
            Some(text) => self.drafts.insert(path.clone(), text.into()),
            None => self.drafts.remove(&path),
        };
        self.lost_by_others.extend(old);
        self.by_others.insert(path);
    }

    /// The paths of the drafts and of the folders that have none.
    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.drafts.keys().chain(&self.folders)
    }

    fn write(&mut self, path: &Path, new: &[u8]) {
        self.writes += 1;
        let old = self.drafts.insert(path.into(), new.into());
        let is_by_other = self.by_others.remove(path);
        let Some(old) = old else { return };
        if old == new {
            self.mistakes.push("wrote the same text again".into());
        }
        let is_kept = self.copies().any(|(_, contents)| contents == old);
        // The writer's own words matter more than a copy that can't be written.
        let is_excused = self.app_has_failed && self.opened.as_ref() == Some(&old);
        if is_by_other && !old.is_empty() && !is_excused && !is_kept {
            let text = String::from_utf8_lossy(&old);
            self.mistakes
                .push(format!("lost another app's text {text:?}"));
        }
    }
}

impl FileAccess for Files {
    fn read_draft(&self, draft: &Path) -> Result<Vec<u8>, FileError> {
        let read = |disk: &mut Disk| {
            if draft == Path::new(POST) {
                let lost = std::mem::take(&mut disk.lost_by_others);
                disk.lost_and_noticed.extend(lost);
            }
            if let Some(problem) = disk.unreadable.get(draft) {
                return Err(problem.clone());
            }
            disk.drafts.get(draft).cloned().ok_or(FileError::Gone)
        };
        self.operation(true, READ_TIME, read, |_| {})
    }

    fn replace_draft(
        &self,
        draft: &Path,
        expected: &[u8],
        contents: &[u8],
    ) -> Result<(), FileError> {
        let replace = |disk: &mut Disk| {
            let old = disk.drafts.get(draft).ok_or(FileError::Gone)?;
            if old != expected {
                return Err(FileError::ChangedElsewhere);
            }
            disk.write(draft, contents);
            Ok(())
        };
        self.operation(true, WRITE_TIME, replace, |_| {})
    }

    fn create_draft(&self, draft: &Path, contents: &[u8]) -> Result<(), FileError> {
        let create = |disk: &mut Disk| {
            if disk.drafts.contains_key(draft) {
                return Err(FileError::AlreadyExists);
            }
            disk.write(draft, contents);
            Ok(())
        };
        self.operation(true, WRITE_TIME, create, |_| {})
    }

    /// Names in other capitals are other names.
    fn rename(&self, from: &Path, name: &str) -> Result<(), FileError> {
        let to = from.with_file_name(name);
        let rename = |disk: &mut Disk| {
            let is_at = |path: &Path, place: &Path| path.starts_with(place);
            if !disk.paths().any(|path| is_at(path, from)) {
                return Err(FileError::Gone);
            }
            if to != from && disk.paths().any(|path| is_at(path, &to)) {
                return Err(FileError::AlreadyExists);
            }
            let moved = |path: &Path| {
                let inside = path.strip_prefix(from).ok()?;
                let is_same = inside.as_os_str().is_empty();
                Some(if is_same { to.clone() } else { to.join(inside) })
            };
            let follow = |files: &mut BTreeMap<PathBuf, Vec<u8>>| {
                let old = std::mem::take(files).into_iter();
                *files = old
                    .map(|(path, contents)| (moved(&path).unwrap_or(path), contents))
                    .collect();
            };
            follow(&mut disk.drafts);
            follow(&mut disk.project);
            for folders in [&mut disk.repositories, &mut disk.folders] {
                let old = std::mem::take(folders).into_iter();
                *folders = old.map(|path| moved(&path).unwrap_or(path)).collect();
            }
            Ok(())
        };
        self.operation(true, WRITE_TIME, rename, |_| {})
    }

    fn create_folder(&self, parent: &Path, name: &str) -> Result<(), FileError> {
        let folder = parent.join(name);
        let create = |disk: &mut Disk| {
            let is_parent = |path: &PathBuf| {
                path.starts_with(parent) && (*path != parent || disk.folders.contains(path))
            };
            if !disk.paths().any(is_parent) {
                return Err(FileError::Gone);
            }
            if disk.paths().any(|path| path.starts_with(&folder)) {
                return Err(FileError::AlreadyExists);
            }
            disk.folders.insert(folder);
            Ok(())
        };
        self.operation(true, WRITE_TIME, create, |_| {})
    }

    fn is_same_draft(&self, one: &Path, other: &Path) -> bool {
        one == other
    }

    fn list_folder(&self, folder: &Path, most: usize) -> Result<Vec<FolderEntry>, FileError> {
        let list = |disk: &mut Disk| {
            if let Some(problem) = disk.unreadable.get(folder) {
                return Err(problem.clone());
            }
            let mut entries = BTreeMap::new();
            let mut is_there = disk.folders.contains(folder);
            for path in disk.paths() {
                let Ok(inside) = path.strip_prefix(folder) else {
                    continue;
                };
                let mut names = inside.iter();
                let Some(name) = names.next() else {
                    continue;
                };
                is_there = true;
                let contents = disk.drafts.get(path).filter(|_| names.next().is_none());
                let kind = match contents {
                    Some(contents) => EntryKind::File(Some(FileVersion {
                        id: fingerprint(contents),
                        size: contents.len() as u64,
                        changed: 0,
                    })),
                    None => EntryKind::Folder,
                };
                entries.insert(name.to_owned(), kind);
            }
            if !is_there {
                return Err(FileError::Gone);
            }
            let entries = entries.into_iter().take(most);
            Ok(entries
                .map(|(name, kind)| FolderEntry { name, kind })
                .collect())
        };
        self.operation(true, READ_TIME, list, |_| {})
    }

    fn app_files(&self, folder: &str) -> Result<Vec<String>, FileError> {
        let list = |disk: &mut Disk| {
            let names = disk.app.keys().filter_map(|path| {
                let name = path.strip_prefix(folder)?.strip_prefix('/')?;
                (!name.contains('/')).then(|| name.into())
            });
            Ok(names.collect())
        };
        self.operation(false, READ_TIME, list, |_| {})
    }

    fn read_app_file(&self, path: &str) -> Result<Vec<u8>, FileError> {
        let read = |disk: &mut Disk| disk.app.get(path).cloned().ok_or(FileError::Gone);
        self.operation(false, READ_TIME, read, |_| {})
    }

    fn create_app_file(&self, path: &str, contents: &[u8]) -> Result<(), FileError> {
        let create = |disk: &mut Disk| {
            if disk.app.contains_key(path) {
                return Err(FileError::AlreadyExists);
            }
            disk.app.insert(path.into(), contents.into());
            Ok(())
        };
        let half = |disk: &mut Disk| {
            let half = contents[..contents.len() / 2].to_vec();
            disk.app.insert(path.into(), half);
        };
        self.operation(false, WRITE_TIME, create, half)
    }

    fn remove_app_file(&self, path: &str) -> Result<(), FileError> {
        let remove = |disk: &mut Disk| {
            if disk.keeps_app_files {
                return Err(FileError::ReadOnly);
            }
            disk.app.remove(path);
            Ok(())
        };
        self.operation(false, READ_TIME, remove, |_| {})
    }

    fn is_in_git_repository(&self, folder: &Path) -> Result<bool, FileError> {
        let disk = self.disk();
        if let Some(problem) = &disk.git_problem {
            return Err(problem.clone());
        }
        Ok(folder
            .ancestors()
            .any(|folder| disk.repositories.contains(folder)))
    }

    fn project_files(&self, project: &Path, folder: &str) -> Result<Vec<String>, FileError> {
        let folder = project.join(".pliny").join(folder);
        let list = |disk: &mut Disk| {
            let names = disk.project.keys().filter_map(|path| {
                let name = path.strip_prefix(&folder).ok()?;
                let name = name.to_str()?;
                (!name.contains('/')).then(|| name.into())
            });
            Ok(names.collect())
        };
        self.operation(false, READ_TIME, list, |_| {})
    }

    fn read_project_file(&self, project: &Path, path: &str) -> Result<Vec<u8>, FileError> {
        let path = project.join(".pliny").join(path);
        let read = |disk: &mut Disk| disk.project.get(&path).cloned().ok_or(FileError::Gone);
        self.operation(false, READ_TIME, read, |_| {})
    }

    fn create_project_file(
        &self,
        project: &Path,
        path: &str,
        contents: &[u8],
    ) -> Result<(), FileError> {
        let path = project.join(".pliny").join(path);
        let create = |disk: &mut Disk| {
            if disk.project.contains_key(&path) {
                return Err(FileError::AlreadyExists);
            }
            disk.project.insert(path.clone(), contents.into());
            Ok(())
        };
        self.operation(false, WRITE_TIME, create, |_| {})
    }

    fn remove_project_file(&self, project: &Path, path: &str) -> Result<(), FileError> {
        let path = project.join(".pliny").join(path);
        let remove = |disk: &mut Disk| {
            disk.project.remove(&path);
            Ok(())
        };
        self.operation(false, READ_TIME, remove, |_| {})
    }
}

/// What the writer or another app does.
#[derive(Clone, Debug)]
pub enum Step {
    /// This many keys, without a pause.
    Type(usize),
    /// Undoes this many of the last changes.
    Undo(usize),
    Redo(usize),
    Wait(u64),
    Save,
    SaveAs(&'static str, bool),
    /// Another app writes the post, or deletes it.
    Other(Option<&'static [u8]>),
    /// The same after some of the next file operations.
    OtherDuring(usize, Option<&'static [u8]>),
    /// The window becomes active.
    Check,
    /// The window ignores the next text that the document should get.
    DropEvent,
    KeepMine,
    KeepTheirs,
    /// Closes the draft, without saving if it has to, and opens it again.
    Reopen,
    DraftProblem(Option<FileError>),
    AppProblem(Option<FileError>),
}

/// What the writer does with recovered text.
#[derive(Clone, Copy, Debug)]
pub enum Answer {
    Recover,
    Decline,
    Later,
}

pub const ANSWERS: [Answer; 3] = [Answer::Recover, Answer::Decline, Answer::Later];

#[derive(Debug)]
pub struct Crashed;

pub type Ask = fn(&mut Draft);

struct Version {
    text: String,
    /// When the writer typed it. It's nothing for text that was already safe somewhere.
    typed: Option<Instant>,
}

/// The app with one draft open, the writer, and the checks that hold at any time.
pub struct App {
    pub files: Files,
    pub now: Instant,
    pub document: Document,
    selection: Selection,
    pub draft: Draft,
    pub path: Option<PathBuf>,
    /// The file that a new draft was last saved as, or would have been.
    chosen_path: Option<PathBuf>,
    /// The result of the work that's running, and when it ends.
    working: Option<(Finished, Instant)>,
    work_started: Instant,
    /// Everything the document ever held.
    versions: Vec<Version>,
    /// No recovery copies can be written since then.
    unprotected_since: Option<Instant>,
    /// Text that was offered and has no answer yet.
    unanswered: Vec<String>,
    pub events: Vec<Event>,
    /// What still needs an answer, the first one first.
    asked: VecDeque<Asked>,
    drops_event: bool,
    pub answer: Answer,
    next_id: u64,
    keys: u32,
    /// What happened, for a check that fails.
    log: Vec<String>,
}

impl Drop for App {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("{}", self.log.join("\n"));
            let disk = self.files.disk();
            for (path, contents) in &disk.app {
                eprintln!("{path}: {:?}", String::from_utf8_lossy(contents));
            }
            eprintln!("{:?}", self.draft);
        }
    }
}

impl App {
    pub fn new_draft() -> Self {
        let now = Instant::now();
        Self {
            files: Files::default(),
            now,
            document: Document::new([""]),
            selection: Selection::cursor(Position {
                section: 0,
                offset: 0,
            }),
            draft: Draft::new(1),
            path: None,
            chosen_path: None,
            working: None,
            work_started: now,
            versions: vec![Version {
                text: String::new(),
                typed: None,
            }],
            unprotected_since: None,
            unanswered: Vec::new(),
            events: Vec::new(),
            asked: VecDeque::new(),
            drops_event: false,
            answer: Answer::Recover,
            next_id: 1,
            keys: 0,
            log: Vec::new(),
        }
    }

    pub fn open(text: &str) -> Self {
        let mut app = Self::new_draft();
        app.files.disk().write_as_other(Some(text.as_bytes()));
        app.path = Some(POST.into());
        app
    }

    pub fn text(&self) -> String {
        self.document.file_text(0).unwrap()
    }

    pub fn file(&self) -> Option<String> {
        self.files.disk().text(POST).map(Into::into)
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Opens the draft as the app does at launch, and answers what to do with recovered text.
    pub fn launch(&mut self) -> Result<(), Crashed> {
        self.working = None;
        self.drops_event = false;
        self.asked.clear();
        let files = self.files.clone();
        // The check of what's offered needs the file as it was read.
        files.disk().other_app = None;
        let found = find_recoverable(&files);
        self.crash_check()?;
        self.log
            .push(format!("launch, {:?}: {found:?}", self.answer));
        self.check_offers(&found.drafts);
        let mut offers: Vec<String> = found.drafts.iter().map(|it| it.text.to_string()).collect();
        if found.problem.is_some() {
            // The app says that it can't read some, so the writer gets them another time.
            let copies = files.disk().recovery_copies();
            let missing = copies.iter().filter(|text| !self.is_on_disk(text));
            let missing: Vec<_> = missing.cloned().collect();
            self.unanswered.extend(missing);
            offers.extend(copies);
        }
        self.check_nothing_is_lost(&offers);
        // A new draft can have got its file right before the crash.
        let chosen_path = self.chosen_path.clone();
        let chosen_path = chosen_path.filter(|path| files.disk().drafts.contains_key(path));
        self.path = self.path.take().or(chosen_path);
        let id = self.id();
        let opened = self.path.clone().map(|path| Draft::open(id, path, &files));
        self.crash_check()?;
        let is_open = matches!(opened, Some(Ok(_)));
        let (mut same, others): (Vec<_>, Vec<_>) = found
            .drafts
            .into_iter()
            .partition(|recovered| recovered.path == self.path);
        let mut offers = Vec::new();
        self.files.disk().opened = None;
        if let Some(Ok(opened)) = opened {
            self.draft = opened.draft;
            self.start_with(&opened.text);
            self.check_offers(&opened.recovered);
            offers = opened.recovered;
            self.files.disk().opened = Some(opened.text.as_bytes().into());
        } else if !same.is_empty() {
            let newest = same.remove(0);
            self.draft = Draft::from_recovered(id, &newest, self.now);
            self.start_with(&newest.text);
            self.unanswered.retain(|text| **text != *newest.text);
        } else {
            self.path = None;
            self.draft = Draft::new(id);
            self.start_with("");
        }
        for recovered in others.iter().chain(same.iter().filter(|_| !is_open)) {
            self.decline(recovered)?;
        }
        files.disk().app_has_failed = false;
        files.disk().lost_and_noticed.clear();
        let is_unprotected = self.draft.recovery_problem().is_some();
        self.unprotected_since = is_unprotected.then_some(self.now);
        for recovered in offers {
            self.unanswered.retain(|text| **text != *recovered.text);
            match self.answer {
                Answer::Recover => {
                    self.ask(Asked::Recover, |draft| draft.recover(&recovered));
                    self.unanswered.push(recovered.text.to_string());
                }
                Answer::Decline => self.decline(&recovered)?,
                Answer::Later => self.unanswered.push(recovered.text.to_string()),
            }
        }
        self.pass(Duration::ZERO)
    }

    fn decline(&mut self, recovered: &Recovered) -> Result<(), Crashed> {
        if recovered.decline(&self.files).is_err() {
            self.unanswered.push(recovered.text.to_string());
        }
        self.crash_check()
    }

    fn start_with(&mut self, text: &str) {
        self.document = Document::new([text]);
        self.selection = Selection::cursor(Position {
            section: 0,
            offset: 0,
        });
        self.versions.push(Version {
            text: text.into(),
            typed: None,
        });
    }

    pub fn run(&mut self, steps: &[Step]) -> Result<(), Crashed> {
        steps.iter().try_for_each(|step| self.step(step))
    }

    pub fn step(&mut self, step: &Step) -> Result<(), Crashed> {
        self.log.push(format!("{step:?}"));
        match step {
            Step::Type(count) => {
                for _ in 0..*count {
                    self.type_key();
                    self.pass(KEY)?;
                }
            }
            Step::Undo(count) | Step::Redo(count) => {
                for _ in 0..*count {
                    match step {
                        Step::Undo(_) => self.document.undo().unwrap(),
                        _ => self.document.redo().unwrap(),
                    };
                }
                self.selection = Selection::cursor(Position {
                    section: 0,
                    offset: 0,
                });
                self.edited();
            }
            Step::Wait(milliseconds) => self.pass(Duration::from_millis(*milliseconds))?,
            Step::Save => self.draft.save(),
            Step::SaveAs(path, can_replace) => {
                self.chosen_path = Some(path.into());
                self.ask(Asked::SaveAs, |draft| {
                    draft.save_as(path.into(), *can_replace);
                });
            }
            Step::Other(text) => self.files.disk().write_as_other(*text),
            Step::OtherDuring(count, text) => {
                self.files.disk().other_app = Some((*count, text.map(Into::into)));
            }
            Step::Check => self.draft.check_file(),
            Step::DropEvent => self.drops_event = true,
            Step::KeepMine => self.ask(Asked::KeepMine, Draft::keep_mine),
            Step::KeepTheirs => self.ask(Asked::KeepTheirs, Draft::keep_theirs),
            Step::Reopen => {
                if self.close()? {
                    self.launch()?;
                }
            }
            Step::DraftProblem(problem) => self.files.disk().draft_problem = problem.clone(),
            Step::AppProblem(problem) => self.files.disk().app_problem = problem.clone(),
        }
        self.pass(Duration::ZERO)
    }

    /// Returns whether the draft could be closed, if need be without saving.
    fn close(&mut self) -> Result<bool, Crashed> {
        let ways: [(Asked, Ask); 2] = [
            (Asked::Close, Draft::close),
            (Asked::CloseWithoutSaving, Draft::close_without_saving),
        ];
        for (closing, close) in ways {
            self.events.clear();
            self.ask(closing, close);
            for _ in 0..100 {
                self.pass(Duration::from_millis(100))?;
                match self.events.last() {
                    Some(Event::Closed) => return Ok(true),
                    Some(Event::Refused { asked, .. }) if *asked == closing => break,
                    _ => {}
                }
            }
            assert!(!self.events.is_empty(), "no answer: {:?}", self.draft);
        }
        Ok(false)
    }

    /// Asks the draft for something that it promises an answer to.
    pub fn ask(&mut self, asked: Asked, call: impl FnOnce(&mut Draft)) {
        call(&mut self.draft);
        self.asked.push_back(asked);
    }

    pub fn type_key(&mut self) {
        // Every key is another character, so that no two texts are the same by accident.
        let key = char::from_u32(0x4e00 + self.keys % 0x5000).unwrap();
        self.keys += 1;
        let offset = self.document.section_text(0).unwrap().len();
        let at = |offset| Selection::cursor(Position { section: 0, offset });
        self.document
            .apply(Change {
                edits: vec![Edit {
                    section: 0,
                    range: offset..offset,
                    text: key.into(),
                }],
                origin: Origin::Command,
                selection_before: at(offset),
                selection_after: at(offset + key.len_utf8()),
            })
            .unwrap();
        self.selection = at(offset + key.len_utf8());
        self.edited();
    }

    fn edited(&mut self) {
        self.versions.push(Version {
            text: self.text(),
            typed: Some(self.now),
        });
        self.draft.changed(self.now);
    }

    /// Lets time go by, and does what the app does in that time.
    pub fn pass(&mut self, time: Duration) -> Result<(), Crashed> {
        let end = self.now + time;
        loop {
            self.start_work();
            let next = match &self.working {
                Some((_, end)) => Some(*end),
                None => {
                    assert!(self.asked.is_empty(), "no answer to {:?}", self.asked);
                    self.draft.next_due()
                }
            };
            let Some(next) = next.filter(|next| *next <= end) else {
                self.now = end;
                return Ok(());
            };
            assert!(
                self.working.is_some() || next > self.now,
                "something is due, but there's no work: {:?}",
                self.draft
            );
            self.now = self.now.max(next);
            if let Some((finished, _)) = self.working.take() {
                self.crash_check()?;
                self.finish(finished);
            }
        }
    }

    fn crash_check(&mut self) -> Result<(), Crashed> {
        let mut disk = self.files.disk();
        let mistakes = &disk.mistakes;
        assert!(mistakes.is_empty(), "{mistakes:?}");
        disk.elapsed = Duration::ZERO;
        if disk.has_crashed {
            disk.has_crashed = false;
            return Err(Crashed);
        }
        Ok(())
    }

    fn start_work(&mut self) {
        if self.working.is_some() {
            return;
        }
        let Some(work) = self.draft.next_work(self.now, &self.document) else {
            return;
        };
        self.files.disk().elapsed = Duration::ZERO;
        self.work_started = self.now;
        self.log.push(format!("{work:?}"));
        let finished = work.run(&self.files);
        let disk = self.files.disk();
        if disk.app_has_failed {
            self.unprotected_since.get_or_insert(self.now);
        }
        self.working = Some((finished, self.now + disk.elapsed));
    }

    fn finish(&mut self, finished: Finished) {
        self.log.push(format!("{finished:?}"));
        let asked = finished.asked();
        let event = self.draft.finish(finished, self.now, &self.document);
        match (&event, asked) {
            (None, _) => {}
            (Some(event), None) => assert!(matches!(event, Event::Reload(_)), "{event:?}"),
            (Some(event), Some(asked)) => {
                assert_eq!(self.asked.pop_front(), Some(asked), "{event:?}");
                if let Event::Refused { asked: named, .. } = event {
                    assert_eq!(*named, asked);
                }
            }
        }
        self.files.disk().app_has_failed = false;
        if self.draft.recovery_problem().is_none() {
            self.unprotected_since = None;
            self.files.disk().lost_and_noticed.clear();
        }
        self.path = self.draft.path().map(Into::into);
        if let Some(event) = event {
            if let Event::Reload(text) = &event
                && !std::mem::take(&mut self.drops_event)
            {
                self.reload(text);
            }
            if event == Event::Closed {
                self.check_is_kept("closing");
            }
            self.events.push(event);
        }
        if self.draft.is_saved() {
            self.check_is_kept("saying that it's saved");
        }
    }

    fn reload(&mut self, text: &str) {
        self.check_is_kept("a reload");
        self.selection = self.document.reload(0, text, self.selection).unwrap();
        assert_eq!(self.text(), text);
        // Undo can take it out of the document again.
        assert!(
            text.is_empty() || self.files.disk().has_copy(text),
            "there's no copy of {text:?}, which a reload brought in"
        );
        self.unanswered.retain(|unanswered| unanswered != text);
        self.versions.push(Version {
            text: text.into(),
            typed: None,
        });
    }

    fn is_on_disk(&self, text: &str) -> bool {
        let disk = self.files.disk();
        let mut files = disk.drafts.values().chain(&disk.lost_by_others);
        disk.has_copy(text) || files.any(|contents| contents == text.as_bytes())
    }

    fn check_is_kept(&self, what: &str) {
        let text = self.text();
        assert!(
            text.is_empty() || self.is_on_disk(&text),
            "{what} loses {text:?}"
        );
    }

    fn check_nothing_is_lost(&self, offers: &[String]) {
        let noticed = self.files.disk().lost_and_noticed.clone();
        let is_safe = |text: &String| {
            let is_excused = noticed.iter().any(|lost| lost == text.as_bytes());
            text.is_empty() || self.is_on_disk(text) || offers.contains(text) || is_excused
        };
        let end = self.unprotected_since.unwrap_or(self.now);
        let is_old = |version: &Version| {
            version
                .typed
                .is_none_or(|typed| end.saturating_duration_since(typed) > ALLOWED_LOSS)
        };
        let oldest = self.versions.iter().rposition(is_old).unwrap();
        assert!(
            self.versions[oldest..].iter().any(|it| is_safe(&it.text)),
            "{:?} is lost, and all that's typed since",
            self.versions[oldest].text
        );
        for text in &self.unanswered {
            assert!(is_safe(text), "{text:?} was offered before and is lost");
        }
    }

    /// Text that's offered as newer than the file has to be a later version than the one that the
    /// file has. If that's from another app, nothing is newer, unless the writer agreed to replace
    /// it right before the crash.
    fn check_offers(&self, offers: &[Recovered]) {
        let disk = self.files.disk();
        let Some(file) = self.path.as_ref().and_then(|path| disk.drafts.get(path)) else {
            return;
        };
        let is_replaced = |(name, contents): (&str, &[u8])| {
            name.ends_with("(replaced).md") && contents == file.as_slice()
        };
        if disk.copies().any(is_replaced) {
            return;
        }
        let in_file = self
            .versions
            .iter()
            .position(|version| version.text.as_bytes() == file);
        for recovered in offers {
            if recovered.path == self.path && recovered.file == FileSince::Unchanged {
                let mut versions = self.versions.iter();
                let offered = versions.rposition(|version| *version.text == *recovered.text);
                assert!(
                    in_file.is_some() && offered > in_file,
                    "{:?} is older than the file",
                    recovered.text
                );
            }
        }
    }

    /// Everything has settled down: the file has the text and nothing is left to clean up.
    pub fn check_is_saved(&self) {
        let path = self.path.as_deref().expect("the draft has a file");
        let disk = self.files.disk();
        assert_eq!(disk.drafts[path], self.text().as_bytes());
        assert_eq!(self.draft.save_problem(), None);
        assert_eq!(self.draft.recovery_problem(), None);
        if self.unanswered.is_empty() {
            assert_eq!(disk.recovery_copies(), Vec::<String>::new());
        }
    }
}
