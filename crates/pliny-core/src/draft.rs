use std::{
    collections::VecDeque,
    error::Error,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use pliny_doc::Document;

use crate::{
    FileAccess, FileError, FileSince, Recovered,
    copies::{self, Owner, Reason},
    recovery::{self, Copy, fingerprint},
};

/// How long the writer has to stop typing before the draft is saved.
pub const SAVE_PAUSE: Duration = Duration::from_secs(1);

/// The longest that a change waits before a recovery copy of it is started. A crash loses this much
/// and the time that writing the copy takes, which has to stay under two seconds together.
pub const RECOVERY_INTERVAL: Duration = Duration::from_millis(1500);

/// What one open draft has saved, what it hasn't, and what's due when.
///
/// It doesn't own the document, has no clock and never touches a file. The app does this, on the
/// thread that owns the document:
///
/// 1. It calls `changed` after every change to the text, and the other methods when the writer
///    asks for something.
/// 2. After each of those calls it calls `next_work`. If there's some, it runs that on a background
///    thread, always to the end, and gives the result to `finish`. Then it calls `next_work` again.
/// 3. If there's none, it calls `next_work` again at the time that `next_due` gives.
/// 4. After `finish` it shows what `conflict`, `save_problem` and `recovery_problem` say now.
///
/// The document has one section, which is the whole file. A file can only be open in one draft at a
/// time.
#[derive(Debug)]
pub struct Draft {
    id: u64,
    path: Option<PathBuf>,
    /// What the file held when Pliny last read or wrote it.
    known: Option<Arc<str>>,
    /// There's a copy of `known`, so that recovered text can take its place.
    is_known_kept: bool,
    /// The file was there and isn't any more.
    is_gone: bool,
    /// Counts the changes to the text.
    changes: u64,
    /// Whether the text could be different from the file. Undo can make it the same again.
    is_changed: bool,
    /// When the text last changed, if no save was tried since.
    last_change: Option<Instant>,
    /// When the first change was made that's in no recovery copy yet.
    first_unrecorded: Option<Instant>,
    recovery_failed: Option<Instant>,
    /// Oldest first. Some can be from before a crash, under another id.
    recovery_files: Vec<String>,
    next_recovery: u64,
    /// Some recovery copies that aren't needed any more couldn't be removed.
    cleanup_failed: bool,
    requests: VecDeque<Request>,
    is_working: bool,
    conflict: Option<Arc<str>>,
    save_problem: Option<Problem>,
    recovery_problem: Option<FileError>,
}

#[derive(Debug)]
pub struct Opened {
    pub draft: Draft,
    /// The exact text of the file, to make the document with.
    pub text: Arc<str>,
    /// Text from before a crash that isn't in the file, the newest first. Ask the writer about
    /// each, and answer with `Draft::recover` or `Recovered::decline`. What has no answer is found
    /// again the next time.
    pub recovered: Vec<Recovered>,
}

/// What the app has to do after some work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Give this text to `Document::reload` now, before the writer can type.
    Reload(Arc<str>),
    /// All of the text is in the file or in a kept copy, so the document can go.
    Closed,
    /// Something the writer asked for wasn't done: closing, saving as another file, or taking
    /// other text. Nothing is lost, and the draft goes on as before.
    Refused(Problem),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The draft's file can't be read or written.
    File(FileError),
    /// Text that would have been replaced can't be copied to Pliny's app folder first.
    Copy(FileError),
    /// Another app changed the file too, and the writer has to choose. See `Draft::conflict`.
    Conflict,
    /// The draft is new and has no file yet.
    NoFile,
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => write!(formatter, "The draft's file can't be used: {error}"),
            Self::Copy(error) => write!(formatter, "Pliny can't keep a copy: {error}"),
            Self::Conflict => formatter.write_str("Another app changed the draft too"),
            Self::NoFile => formatter.write_str("The draft has no file yet"),
        }
    }
}

impl Error for Problem {}

#[derive(Clone, Debug)]
enum Request {
    Save,
    SaveAs { path: PathBuf, can_replace: bool },
    Take(OtherText),
    Check,
    Close,
    CloseWithoutSaving,
}

/// Text that takes the place of what's in the document.
#[derive(Clone, Debug)]
enum OtherText {
    /// What another app wrote to the file.
    OfFile(Arc<str>),
    Recovered {
        text: Arc<str>,
        files: Vec<String>,
    },
}

impl Draft {
    /// A new draft without a file. The document starts empty.
    ///
    /// The id has to be higher than that of any other draft that ever used the same app folder.
    /// The time in nanoseconds since 1970 will do.
    pub fn new(id: u64) -> Self {
        Self {
            id,
            path: None,
            known: None,
            is_known_kept: false,
            is_gone: false,
            changes: 0,
            is_changed: false,
            last_change: None,
            first_unrecorded: None,
            recovery_failed: None,
            recovery_files: Vec::new(),
            next_recovery: 1,
            cleanup_failed: false,
            requests: VecDeque::new(),
            is_working: false,
            conflict: None,
            save_problem: None,
            recovery_problem: None,
        }
    }

    /// Reads a draft, keeps a copy of it as it is, and looks for text from before a crash. This
    /// reads and writes files, so it belongs on a background thread. The id is as for `new`.
    ///
    /// If only the app folder has a problem, the draft still opens and `recovery_problem` has it.
    pub fn open(id: u64, path: PathBuf, files: &dyn FileAccess) -> Result<Opened, FileError> {
        let text = into_text(files.read_draft(&path)?)?;
        let contents = text.as_bytes();
        let recoverable = recovery::find_for(files, &path, contents);
        let copying = copies::keep(files, Owner::File(&path), contents, Reason::Opened);
        let draft = Self {
            path: Some(path),
            known: Some(text.clone()),
            is_known_kept: copying.is_ok(),
            recovery_problem: recoverable.problem.or(copying.err()),
            ..Self::new(id)
        };
        Ok(Opened {
            draft,
            text,
            recovered: recoverable.drafts,
        })
    }

    /// Goes on with recovered text whose draft has no file, or one that `open` can't read. The
    /// document starts with that text. The id is as for `new`.
    pub fn from_recovered(id: u64, recovered: &Recovered, now: Instant) -> Self {
        let is_gone = recovered.file == FileSince::Gone;
        Self {
            path: recovered.path.clone(),
            is_gone,
            save_problem: is_gone.then_some(Problem::File(FileError::Gone)),
            is_changed: true,
            first_unrecorded: Some(now),
            recovery_files: recovered.files.clone(),
            ..Self::new(id)
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// What another app wrote to the file while the draft had unsaved text of its own. Nothing is
    /// saved until the writer chooses, with `keep_mine`, `keep_theirs` or `save_as` another file.
    pub fn conflict(&self) -> Option<&Arc<str>> {
        self.conflict.as_ref()
    }

    /// Why the text isn't in its file, if the last try to read or write that failed. It's tried
    /// again after the next pause in typing and whenever the writer asks.
    ///
    /// If the file is gone, only `save_as` with the same path creates it again.
    pub fn save_problem(&self) -> Option<&Problem> {
        self.save_problem.as_ref()
    }

    /// Why a crash could lose text now: Pliny can't write to its app folder, or read it.
    pub fn recovery_problem(&self) -> Option<&FileError> {
        self.recovery_problem.as_ref()
    }

    /// Call this after every change to the text. It takes no time to speak of.
    pub fn changed(&mut self, now: Instant) {
        self.changes = self.changes.wrapping_add(1);
        self.is_changed = true;
        self.last_change = Some(now);
        self.first_unrecorded.get_or_insert(now);
        self.cleanup_failed = false;
    }

    /// Saves without waiting for a pause. A new draft needs `save_as`.
    pub fn save(&mut self) {
        if self.path.is_none() {
            self.save_problem = Some(Problem::NoFile);
        } else {
            self.requests.push_back(Request::Save);
        }
    }

    /// Saves the draft as another file, or creates its own again, and goes on with that one.
    ///
    /// If there's a file already, it's refused with `AlreadyExists` unless the writer agreed to
    /// replace that. Then a copy of the old one is kept.
    pub fn save_as(&mut self, path: PathBuf, can_replace: bool) {
        self.requests
            .push_back(Request::SaveAs { path, can_replace });
    }

    /// Looks whether another app changed the file. Call it when the window becomes active and when
    /// something says that the file changed. Pliny's own saves don't count.
    pub fn check_file(&mut self) {
        if self.path.is_some() {
            self.requests.push_back(Request::Check);
        }
    }

    /// Ends a conflict by saving the text of the document. A copy of the file is kept first.
    pub fn keep_mine(&mut self) {
        if let (Some(_), Some(path)) = (&self.conflict, self.path.clone()) {
            self.save_as(path, true);
        }
    }

    /// Ends a conflict with what's in the file. A copy of the document's text is kept first, and
    /// then an event has the new text.
    pub fn keep_theirs(&mut self) {
        if let Some(text) = self.conflict.clone() {
            let request = Request::Take(OtherText::OfFile(text));
            self.requests.push_back(request);
        }
    }

    /// Goes on with text that `open` found. A copy is kept of anything it replaces that isn't
    /// saved, and then an event has the text, which counts as unsaved.
    pub fn recover(&mut self, recovered: &Recovered) {
        self.requests.push_back(Request::Take(OtherText::Recovered {
            text: recovered.text.clone(),
            files: recovered.files.clone(),
        }));
    }

    /// Saves if there's something to save, and answers with `Closed` or `Refused`.
    pub fn close(&mut self) {
        self.requests.push_back(Request::Close);
    }

    /// Closes even if the text can't be saved, but keeps a copy of it. This is refused only if that
    /// copy can't be written.
    pub fn close_without_saving(&mut self) {
        self.requests.push_back(Request::CloseWithoutSaving);
    }

    /// When to call `next_work` again if there was nothing to do.
    pub fn next_due(&self) -> Option<Instant> {
        if self.is_working {
            return None;
        }
        let save = self.last_change.and_then(|it| it.checked_add(SAVE_PAUSE));
        let dues = [save, self.recovery_due()];
        dues.into_iter().flatten().min()
    }

    fn recovery_due(&self) -> Option<Instant> {
        let first = self.first_unrecorded?.checked_add(RECOVERY_INTERVAL)?;
        let retry = self.recovery_failed;
        let retry = retry.and_then(|failed| failed.checked_add(RECOVERY_INTERVAL));
        Some(retry.map_or(first, |retry| retry.max(first)))
    }

    /// The next thing to do, if there is any. It reads the document only when something is due.
    pub fn next_work(&mut self, now: Instant, document: &Document) -> Option<Work> {
        if self.is_working {
            return None;
        }
        let is_save_due = self
            .last_change
            .is_some_and(|change| now.saturating_duration_since(change) >= SAVE_PAUSE);
        let is_recovery_due = self.recovery_due().is_some_and(|due| due <= now);
        let can_clean_up =
            !self.is_changed && !self.recovery_files.is_empty() && !self.cleanup_failed;
        if self.requests.is_empty() && !is_save_due && !is_recovery_due && !can_clean_up {
            return None;
        }

        let Some(text) = document.file_text(0) else {
            self.recovery_problem = Some(FileError::Other("the document has no text".into()));
            self.last_change = None;
            self.first_unrecorded = None;
            return None;
        };
        let is_unsaved = self.is_unsaved(&text);
        if !is_unsaved {
            self.settle();
        }
        let request = self.requests.pop_front();
        let task = match &request {
            None | Some(Request::Save | Request::Close) if !is_unsaved => Task::CleanUp,
            None if !is_save_due => Task::Record,
            Some(Request::Close) if self.conflict.is_some() => Task::Check,
            None | Some(Request::Save | Request::Close) => self.save_task(),
            Some(Request::SaveAs { path, can_replace }) => Task::SaveAs {
                path: path.clone(),
                can_replace: *can_replace,
            },
            Some(Request::Check) => Task::Check,
            Some(Request::Take(other)) => Task::KeepCopies {
                of_file: matches!(other, OtherText::Recovered { .. }) && !self.is_known_kept,
                reason: Reason::NotKept,
            },
            Some(Request::CloseWithoutSaving) => Task::KeepCopies {
                of_file: false,
                reason: Reason::ClosedWithoutSaving,
            },
        };
        if is_save_due || matches!(task, Task::Save) {
            self.last_change = None;
        }
        let first_unrecorded = self.first_unrecorded.take();
        let has_nothing_to_do = match task {
            Task::Record => first_unrecorded.is_none(),
            Task::CleanUp => self.recovery_files.is_empty(),
            _ => false,
        };
        if has_nothing_to_do && request.is_none() {
            return None;
        }
        let next_recovery = self.next_recovery;
        self.next_recovery = next_recovery.saturating_add(Work::MOST_RECOVERY_COPIES);
        self.is_working = true;
        Some(Work {
            id: self.id,
            path: self.path.clone(),
            known: self.known.clone(),
            text: text.into(),
            is_unsaved,
            changes: self.changes,
            first_unrecorded,
            next_recovery,
            recovery_files: self.recovery_files.clone(),
            recording: None,
            request,
            task,
        })
    }

    fn save_task(&self) -> Task {
        if self.path.is_none() || self.conflict.is_some() {
            Task::Record
        } else if self.known.is_none() || self.is_gone {
            Task::Check
        } else {
            Task::Save
        }
    }

    /// Takes in the result of some work. The document is the one the writer has now, with
    /// everything typed since.
    pub fn finish(
        &mut self,
        finished: Finished,
        now: Instant,
        document: &Document,
    ) -> Option<Event> {
        self.is_working = false;
        self.cleanup_failed = finished.tried_cleanup && !finished.recovery_files.is_empty();
        self.recovery_files = finished.recovery_files;
        match finished.recording {
            Some(Ok(())) => {
                self.recovery_problem = None;
                self.recovery_failed = None;
            }
            Some(Err(error)) => {
                self.recovery_problem = Some(error);
                self.recovery_failed = Some(now);
                if !matches!(finished.result, Ok(Outcome::Saved { .. })) {
                    self.first_unrecorded = finished.first_unrecorded;
                }
            }
            None => {}
        }

        let has_changed_since = self.changes != finished.changes;
        let mut problem = None;
        let mut event = None;
        match finished.result {
            Ok(Outcome::Nothing) => {}
            Ok(Outcome::Saved { path, text }) => {
                self.path = Some(path);
                self.has_read(text);
                self.save_problem = None;
                if !has_changed_since {
                    self.settle();
                }
            }
            Ok(Outcome::Found(contents)) => {
                event = self.compare(contents, now, document).map(Event::Reload);
            }
            Ok(Outcome::Copied) => {
                if let Some(Request::Take(OtherText::Recovered { .. })) = finished.request {
                    self.is_known_kept = true;
                }
                return match finished.request {
                    Some(request) if has_changed_since => {
                        self.requests.push_front(request);
                        None
                    }
                    Some(Request::Take(other)) => Some(Event::Reload(self.take(other, now))),
                    _ => Some(Event::Closed),
                };
            }
            Err(error) => problem = Some(error),
        }
        self.answer(finished.request, problem, event, now)
    }

    fn answer(
        &mut self,
        request: Option<Request>,
        problem: Option<Problem>,
        event: Option<Event>,
        now: Instant,
    ) -> Option<Event> {
        let is_closing = matches!(request, Some(Request::Close));
        match request {
            None | Some(Request::Save | Request::Check | Request::Close) => {
                if let Some(problem) = &problem {
                    self.file_failed(problem.clone(), now);
                }
            }
            Some(_) => {
                if self.is_changed && problem.is_some() {
                    // The newest recovery copy can name the file that the draft didn't get.
                    self.first_unrecorded.get_or_insert(now);
                }
                let conflict = self.conflict.as_ref().map(|_| Problem::Conflict);
                return event.or(problem.or(conflict).map(Event::Refused));
            }
        }
        if !is_closing {
            return event;
        }
        if event.is_none() {
            if !self.is_changed {
                return Some(Event::Closed);
            }
            let conflict = self.conflict.as_ref().map(|_| Problem::Conflict);
            let no_file = self.path.is_none().then_some(Problem::NoFile);
            if let Some(problem) = problem.or(conflict).or(no_file) {
                return Some(Event::Refused(problem));
            }
        }
        self.requests.push_front(Request::Close);
        event
    }

    fn is_unsaved(&self, text: &str) -> bool {
        self.is_changed
            && match &self.known {
                Some(known) if !self.is_gone => **known != *text,
                _ => !text.is_empty(),
            }
    }

    /// The text of the document is in the file, or there is none.
    fn settle(&mut self) {
        self.is_changed = false;
        self.last_change = None;
        self.first_unrecorded = None;
        self.recovery_failed = None;
        self.save_problem = None;
    }

    fn has_read(&mut self, contents: Arc<str>) {
        self.is_known_kept &= self.known.as_ref() == Some(&contents);
        self.known = Some(contents);
        self.is_gone = false;
        self.conflict = None;
    }

    /// Works out what the contents of the file mean, and returns them if they go in the document.
    fn compare(
        &mut self,
        contents: Arc<str>,
        now: Instant,
        document: &Document,
    ) -> Option<Arc<str>> {
        use FileError::{Gone, NoPermission, NotText};
        if let Some(Problem::File(Gone | NoPermission | NotText)) = self.save_problem {
            self.save_problem = None;
        }
        self.is_gone = false;
        let text = document.file_text(0)?;
        if *contents == *text {
            self.has_read(contents);
            self.settle();
        } else if self.known.as_ref() == Some(&contents) {
            self.conflict = None;
            self.last_change.get_or_insert(now);
        } else if self.known.as_deref() == Some(text.as_str()) {
            self.has_read(contents.clone());
            self.settle();
            return Some(contents);
        } else {
            self.conflict = Some(contents);
        }
        None
    }

    fn take(&mut self, other: OtherText, now: Instant) -> Arc<str> {
        match other {
            OtherText::OfFile(text) => {
                self.has_read(text.clone());
                self.settle();
                text
            }
            OtherText::Recovered { text, mut files } => {
                files.append(&mut self.recovery_files);
                self.recovery_files = files;
                self.changed(now);
                text
            }
        }
    }

    fn file_failed(&mut self, problem: Problem, now: Instant) {
        if problem == Problem::File(FileError::Gone) {
            self.is_gone = true;
            if !self.is_changed {
                self.is_changed = true;
                self.first_unrecorded = Some(now);
            }
        }
        self.save_problem = Some(problem);
    }
}

/// Some reading and writing for one draft. It doesn't need the draft, so typing can go on.
#[must_use = "the draft waits for the result of `run`"]
#[derive(Debug)]
pub struct Work {
    id: u64,
    path: Option<PathBuf>,
    known: Option<Arc<str>>,
    text: Arc<str>,
    is_unsaved: bool,
    changes: u64,
    /// Set if the text isn't in a recovery copy yet.
    first_unrecorded: Option<Instant>,
    next_recovery: u64,
    recovery_files: Vec<String>,
    /// How writing recovery copies went, if there were any to write.
    recording: Option<Result<(), FileError>>,
    request: Option<Request>,
    task: Task,
}

#[derive(Debug)]
enum Task {
    /// Nothing but the recovery copy that all work starts with.
    Record,
    CleanUp,
    Save,
    SaveAs {
        path: PathBuf,
        can_replace: bool,
    },
    Check,
    KeepCopies {
        of_file: bool,
        reason: Reason,
    },
}

/// The result of some work, for `Draft::finish`.
#[must_use = "give it to `Draft::finish`"]
#[derive(Debug)]
pub struct Finished {
    changes: u64,
    first_unrecorded: Option<Instant>,
    recording: Option<Result<(), FileError>>,
    recovery_files: Vec<String>,
    tried_cleanup: bool,
    request: Option<Request>,
    result: Result<Outcome, Problem>,
}

#[derive(Debug)]
enum Outcome {
    Nothing,
    /// The file has this text now.
    Saved {
        path: PathBuf,
        text: Arc<str>,
    },
    /// Nothing was written, because the file has this.
    Found(Arc<str>),
    /// There are copies of everything that goes.
    Copied,
}

impl Work {
    /// A draft that's saved as another file gets one under each path.
    const MOST_RECOVERY_COPIES: u64 = 2;

    /// Reads and writes. This can take long, so it belongs on a background thread.
    pub fn run(mut self, files: &dyn FileAccess) -> Finished {
        if self.first_unrecorded.is_some() {
            let known = self.known.clone();
            let known = known.as_deref().map(str::as_bytes);
            self.record(files, self.path.clone(), known);
        }
        let result = self.run_task(files);
        let tried_cleanup = match (&result, &self.request) {
            (Ok(Outcome::Saved { .. }), _) => true,
            (Ok(Outcome::Copied), Some(Request::CloseWithoutSaving)) => true,
            _ => matches!(self.task, Task::CleanUp),
        };
        let mut recovery_files = self.recovery_files;
        if tried_cleanup {
            recovery_files = recovery::remove(files, recovery_files);
        } else if let Some(Ok(())) = self.recording {
            let newest = recovery_files.pop();
            recovery_files = recovery::remove(files, recovery_files);
            recovery_files.extend(newest);
        }
        Finished {
            changes: self.changes,
            first_unrecorded: self.first_unrecorded,
            recording: self.recording,
            recovery_files,
            tried_cleanup,
            request: self.request,
            result,
        }
    }

    fn run_task(&mut self, files: &dyn FileAccess) -> Result<Outcome, Problem> {
        match &self.task {
            Task::Record | Task::CleanUp => Ok(Outcome::Nothing),
            Task::Save => self.save(files),
            Task::SaveAs { path, can_replace } => {
                let (path, can_replace) = (path.clone(), *can_replace);
                self.save_as(files, path, can_replace)
            }
            Task::Check => self.read(files),
            Task::KeepCopies { of_file, reason } => {
                let owner = Owner::new(self.path.as_deref(), self.id);
                if let Some(known) = self.known.as_ref().filter(|_| *of_file) {
                    copies::keep(files, owner, known.as_bytes(), Reason::Opened)
                        .map_err(Problem::Copy)?;
                }
                if self.is_unsaved {
                    copies::keep(files, owner, self.text.as_bytes(), *reason)
                        .map_err(Problem::Copy)?;
                }
                Ok(Outcome::Copied)
            }
        }
    }

    fn save(&self, files: &dyn FileAccess) -> Result<Outcome, Problem> {
        let (Some(path), Some(known)) = (&self.path, &self.known) else {
            return Ok(Outcome::Nothing);
        };
        match files.replace_draft(path, known.as_bytes(), self.text.as_bytes()) {
            Ok(()) => Ok(Outcome::Saved {
                path: path.clone(),
                text: self.text.clone(),
            }),
            Err(FileError::ChangedElsewhere) => self.read(files),
            Err(error) => Err(Problem::File(error)),
        }
    }

    fn read(&self, files: &dyn FileAccess) -> Result<Outcome, Problem> {
        let Some(path) = &self.path else {
            return Ok(Outcome::Nothing);
        };
        let contents = files.read_draft(path).and_then(into_text);
        contents.map(Outcome::Found).map_err(Problem::File)
    }

    fn save_as(
        &mut self,
        files: &dyn FileAccess,
        path: PathBuf,
        can_replace: bool,
    ) -> Result<Outcome, Problem> {
        let is_same_path = self.path.as_ref() == Some(&path);
        let existing = match files.read_draft(&path) {
            Ok(existing) => Some(existing),
            Err(FileError::Gone) => None,
            Err(error) => return Err(Problem::File(error)),
        };
        let text = self.text.clone();
        let is_done = existing.as_deref() == Some(text.as_bytes());
        if let Some(existing) = existing.as_deref().filter(|_| !is_done) {
            let known = self.known.as_ref().filter(|_| is_same_path);
            if known.is_none_or(|known| known.as_bytes() != existing) {
                if !can_replace && is_same_path {
                    return self.read(files);
                }
                if !can_replace {
                    return Err(Problem::File(FileError::AlreadyExists));
                }
                copies::keep(files, Owner::File(&path), existing, Reason::Replaced)
                    .map_err(Problem::Copy)?;
            }
        }
        if !is_done && !is_same_path && self.is_unsaved {
            // Without this one, a crash right after the save would offer the text for recovery as
            // if it had never been saved.
            self.record(files, Some(path.clone()), existing.as_deref());
        }
        match existing.filter(|_| !is_done) {
            Some(existing) => files.replace_draft(&path, &existing, text.as_bytes()),
            None if is_done => Ok(()),
            None => files.create_draft(&path, text.as_bytes()),
        }
        .map_err(Problem::File)?;
        Ok(Outcome::Saved { path, text })
    }

    fn record(&mut self, files: &dyn FileAccess, path: Option<PathBuf>, file: Option<&[u8]>) {
        let name = recovery::name(self.id, self.next_recovery);
        self.next_recovery = self.next_recovery.saturating_add(1);
        let copy = Copy {
            path,
            file: file.map(fingerprint),
            text: self.text.clone(),
        };
        let result = files.create_app_file(&name, &copy.encode());
        if result.is_ok() {
            self.recovery_files.push(name);
        }
        self.recording = Some(result);
    }
}

fn into_text(contents: Vec<u8>) -> Result<Arc<str>, FileError> {
    let text = String::from_utf8(contents).map_err(|_| FileError::NotText)?;
    Ok(text.into())
}
