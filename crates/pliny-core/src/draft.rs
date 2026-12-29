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
/// and the time that writing the copy takes, which has to stay under two seconds together. It can
/// lose more only if another app replaced what was just saved and Pliny hasn't looked yet.
pub const RECOVERY_INTERVAL: Duration = Duration::from_millis(1500);

/// What one open draft has saved, what it hasn't, and what's due when.
///
/// It doesn't own the document, has no clock and never touches a file. The app does this, on the
/// thread that owns the document:
///
/// 1. It calls `changed` after every change to the text, and the other methods when the writer
///    asks for something.
/// 2. After each of those calls it calls `next_work`. If there's some, it runs that on a background
///    thread, always to the end, and gives the result to `finish`. It does what the event says and
///    calls `next_work` again right away, which looks whether the document got the text.
/// 3. If there's none, it calls `next_work` again at the time that `next_due` gives.
/// 4. After `finish` it shows what `is_saved`, `conflict` and the three problems say now.
///
/// The document has one section, which is the whole file. A file can only be open in one draft at a
/// time.
#[derive(Debug)]
pub struct Draft {
    id: u64,
    /// A new draft has none.
    file: Option<DraftFile>,
    /// What the file had when it was opened, as long as there's no copy of it, and why.
    uncopied: Option<(Arc<str>, FileError)>,
    /// Text from the last event, until the document has it.
    given: Option<Given>,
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
    /// Written by `record_now` while other work was running, which knows nothing of them.
    recorded_meanwhile: Vec<String>,
    next_recovery: u64,
    /// Some recovery copies that aren't needed any more couldn't be removed.
    cleanup_failed: bool,
    requests: VecDeque<Request>,
    is_working: bool,
    save_problem: Option<Problem>,
    recovery_problem: Option<FileError>,
}

#[derive(Clone, Debug)]
struct DraftFile {
    path: PathBuf,
    state: FileState,
}

/// How a draft's file relates to its document.
#[derive(Clone, Debug)]
enum FileState {
    /// It had this when Pliny last read or wrote it, and the document may replace that.
    Seen(Arc<str>),
    /// It's gone, or Pliny couldn't read it yet. Only what it had before may be replaced.
    Missing(Option<Arc<str>>),
    /// Another app wrote something that the document doesn't have. `last` is what it had before.
    Conflict {
        theirs: Theirs,
        last: Option<Arc<str>>,
    },
}

impl FileState {
    /// What the file had when Pliny and it last agreed.
    fn last(&self) -> Option<&Arc<str>> {
        match self {
            Self::Seen(text) => Some(text),
            Self::Missing(last) | Self::Conflict { last, .. } => last.as_ref(),
        }
    }
}

/// What another app wrote to a draft's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Theirs {
    Text(Arc<str>),
    /// It isn't UTF-8. `keep_theirs` is refused, and `keep_mine` keeps a copy of its exact bytes.
    NotText,
}

impl Theirs {
    fn new(contents: Vec<u8>) -> Self {
        into_text(contents).map_or(Self::NotText, Self::Text)
    }

    fn is(&self, text: &str) -> bool {
        matches!(self, Self::Text(theirs) if **theirs == *text)
    }
}

#[derive(Debug)]
struct Given {
    text: Arc<str>,
    at: Instant,
    /// The recovery copies it's from, which go once the text is safe somewhere else.
    recovery_files: Vec<String>,
}

#[derive(Debug)]
pub struct Opened {
    pub draft: Draft,
    /// The exact text of the file, to make the document with.
    pub text: Arc<str>,
    /// Text from before a crash that isn't in the file, the newest first. Ask the writer about
    /// each, and answer with `Draft::recover` or `Recovered::decline`. What has no answer is found
    /// again the next time.
    ///
    /// Leave out what has the id of another open draft. That one can have tried to save as this
    /// file, and its text isn't from before a crash.
    pub recovered: Vec<Recovered>,
}

/// What the app has to do after some work.
#[must_use = "the writer's text can depend on it"]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Give this text to `Document::reload` now, before the writer can type. If the document
    /// doesn't have it at the next `next_work`, the draft goes on with the text it had, and what
    /// another app wrote is a conflict.
    Reload(Arc<str>),
    /// `save_as` or `keep_mine` worked. `path` says which file the draft has now.
    SavedAs,
    /// All of the text is in the file or in a kept copy, so the document can go.
    Closed,
    /// Something the writer asked for wasn't done. Nothing is lost, and the draft goes on as
    /// before.
    Refused { asked: Asked, problem: Problem },
}

/// The method of `Draft` that something was asked with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    SaveAs,
    KeepMine,
    KeepTheirs,
    Recover,
    Close,
    CloseWithoutSaving,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The draft's file can't be read or written.
    File(FileError),
    /// Text that would have been replaced can't be copied to Pliny's app folder first.
    Copy(FileError),
    /// Another app changed the file too, and the writer has to choose. See `Draft::conflict`.
    Conflict,
    /// There's nothing to choose, because the file or the text changed again.
    NoConflict,
    /// The draft is new and has no file yet.
    NoFile,
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => write!(formatter, "The draft's file can't be used: {error}"),
            Self::Copy(error) => write!(formatter, "Pliny can't keep a copy: {error}"),
            Self::Conflict => formatter.write_str("Another app changed the draft too"),
            Self::NoConflict => formatter.write_str("There's no conflict any more"),
            Self::NoFile => formatter.write_str("The draft has no file yet"),
        }
    }
}

impl Error for Problem {}

#[derive(Clone, Debug)]
enum Request {
    Save,
    SaveAs {
        path: PathBuf,
        can_replace: bool,
    },
    Check,
    KeepMine,
    /// Set once there's a copy of the other app's text.
    KeepTheirs {
        is_copied: bool,
    },
    Recover {
        text: Arc<str>,
        files: Vec<String>,
        is_copied: bool,
    },
    Close,
    CloseWithoutSaving,
}

impl Draft {
    /// A new draft without a file. The document starts empty.
    ///
    /// The id has to be higher than that of any other draft that ever used the same app folder.
    /// The time in nanoseconds since 1970 will do.
    pub fn new(id: u64) -> Self {
        Self {
            id,
            file: None,
            uncopied: None,
            given: None,
            changes: 0,
            is_changed: false,
            last_change: None,
            first_unrecorded: None,
            recovery_failed: None,
            recovery_files: Vec::new(),
            recorded_meanwhile: Vec::new(),
            next_recovery: 1,
            cleanup_failed: false,
            requests: VecDeque::new(),
            is_working: false,
            save_problem: None,
            recovery_problem: None,
        }
    }

    /// Reads a draft, keeps a copy of it as it is, and looks for text from before a crash. This
    /// reads and writes files, so it belongs on a background thread. The id is as for `new`.
    ///
    /// If only the app folder has a problem, the draft still opens, and `recovery_problem` and
    /// `copy_problem` have it.
    pub fn open(id: u64, path: PathBuf, files: &dyn FileAccess) -> Result<Opened, FileError> {
        let text = into_text(files.read_draft(&path)?)?;
        let contents = text.as_bytes();
        let recoverable = recovery::find_for(files, &path, contents);
        let copying = copies::keep(files, Owner::File(&path), contents, Reason::Opened);
        let draft = Self {
            file: Some(DraftFile {
                path,
                state: FileState::Seen(text.clone()),
            }),
            uncopied: copying.err().map(|error| (text.clone(), error)),
            recovery_problem: recoverable.problem,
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
            file: recovered.path.clone().map(|path| DraftFile {
                path,
                state: FileState::Missing(None),
            }),
            save_problem: is_gone.then_some(Problem::File(FileError::Gone)),
            is_changed: true,
            first_unrecorded: Some(now),
            recovery_files: recovered.files.clone(),
            ..Self::new(id)
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn path(&self) -> Option<&Path> {
        Some(&self.file.as_ref()?.path)
    }

    fn state(&self) -> Option<&FileState> {
        Some(&self.file.as_ref()?.state)
    }

    /// Whether all of the text is in the file, as far as Pliny knows. A new draft without text has
    /// nothing to save either. After undoing back to what's in the file, this takes until the next
    /// pause.
    pub fn is_saved(&self) -> bool {
        !self.is_changed && self.given.is_none()
    }

    /// What another app wrote to the file that the document doesn't have. Nothing is saved until
    /// the writer chooses, with `keep_mine`, `keep_theirs` or `save_as` another file.
    pub fn conflict(&self) -> Option<&Theirs> {
        match self.state()? {
            FileState::Conflict { theirs, .. } if self.given.is_none() => Some(theirs),
            _ => None,
        }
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

    /// Why there's no copy of the draft as it was when it was opened. It's tried again before every
    /// save, but a save doesn't wait for it.
    pub fn copy_problem(&self) -> Option<&FileError> {
        self.uncopied.as_ref().map(|(_, error)| error)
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
        if self.file.is_none() {
            self.save_problem = Some(Problem::NoFile);
        } else {
            self.requests.push_back(Request::Save);
        }
    }

    /// Saves the draft as another file, or creates its own again, and goes on with that one.
    ///
    /// If there's a file already, it's refused with `AlreadyExists` unless the writer agreed to
    /// replace that. Then a copy of the old one is kept. The answer is `SavedAs` or `Refused`.
    pub fn save_as(&mut self, path: PathBuf, can_replace: bool) {
        self.requests
            .push_back(Request::SaveAs { path, can_replace });
    }

    /// Looks whether another app changed the file. Call it when the window becomes active and when
    /// something says that the file changed. Pliny's own saves don't count.
    pub fn check_file(&mut self) {
        if self.file.is_some() {
            self.requests.push_back(Request::Check);
        }
    }

    /// Ends a conflict by saving the text of the document. A copy of the file is kept first. The
    /// answer is `SavedAs` or `Refused`, with `NoConflict` if the conflict is already over.
    pub fn keep_mine(&mut self) {
        self.requests.push_back(Request::KeepMine);
    }

    /// Ends a conflict with what's in the file. Copies of both texts are kept first. The answer is
    /// `Reload` or `Refused`, with `NoConflict` if the conflict is already over.
    pub fn keep_theirs(&mut self) {
        let request = Request::KeepTheirs { is_copied: false };
        self.requests.push_back(request);
    }

    /// Goes on with text that `open` found, which then counts as unsaved. Copies of both texts are
    /// kept first. The answer is `Reload` or `Refused`.
    pub fn recover(&mut self, recovered: &Recovered) {
        self.requests.push_back(Request::Recover {
            text: recovered.text.clone(),
            files: recovered.files.clone(),
            is_copied: false,
        });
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

    /// Work that keeps the draft from reading or writing its file while that file, or a folder
    /// it's in, gets another name. Give it to `rename`, and the result to `finish` as always.
    /// Until then `next_work` has nothing, so no save goes to the old path and none is lost.
    ///
    /// There's none for a draft without a file, or while other work is running or something that
    /// was asked still waits. Try again after the next `finish`.
    pub fn hold_for_rename(&mut self, document: &Document) -> Option<Work> {
        if !self.is_free() || self.file.is_none() {
            return None;
        }
        let text = document.file_text(0)?;
        let is_unsaved = self.is_unsaved(&text);
        if !is_unsaved {
            self.settle();
        }
        self.is_working = true;
        Some(self.work(text.into(), is_unsaved, None, Task::Follow(None)))
    }

    /// Whether no work is running and nothing that was asked waits for its turn.
    pub fn is_free(&self) -> bool {
        !self.is_working && self.requests.is_empty() && self.given.is_none()
    }

    /// When to call `next_work` again if there was nothing to do.
    pub fn next_due(&self) -> Option<Instant> {
        if self.is_working {
            return None;
        }
        let save = self.last_change.and_then(|it| it.checked_add(SAVE_PAUSE));
        let given = self.given.as_ref().map(|given| given.at);
        let dues = [given, save, self.recovery_due()];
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
        if let Some(given) = self.given.take() {
            self.take(given, now, document);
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
        let copy_incoming = |text: &Arc<str>, is_copied: &bool, reason| {
            let incoming = (!is_copied).then(|| text.clone());
            incoming.map(|text| (text, reason))
        };
        let task = match &request {
            None | Some(Request::Save | Request::Close) if !is_unsaved => Task::CleanUp,
            None if !is_save_due => Task::Record,
            None | Some(Request::Save) => self.save_task(),
            Some(Request::Close) => match self.state() {
                Some(FileState::Conflict { .. }) => Task::Check,
                _ => self.save_task(),
            },
            Some(Request::SaveAs { path, can_replace }) => Task::SaveAs {
                path: path.clone(),
                can_replace: *can_replace,
            },
            Some(Request::Check) => Task::Check,
            Some(Request::KeepMine) => match (self.conflict(), self.path()) {
                (Some(_), Some(path)) => Task::SaveAs {
                    path: path.into(),
                    can_replace: true,
                },
                _ => Task::Refuse(Problem::NoConflict),
            },
            Some(Request::KeepTheirs { is_copied }) => match self.conflict() {
                None => Task::Refuse(Problem::NoConflict),
                Some(Theirs::NotText) => Task::Refuse(Problem::File(FileError::NotText)),
                Some(Theirs::Text(theirs)) => Task::KeepCopies {
                    outgoing: Some(Reason::NotKept),
                    incoming: copy_incoming(theirs, is_copied, Reason::FromAnotherApp),
                },
            },
            Some(Request::Recover {
                text, is_copied, ..
            }) => Task::KeepCopies {
                outgoing: Some(Reason::NotKept),
                incoming: copy_incoming(text, is_copied, Reason::Recovered),
            },
            Some(Request::CloseWithoutSaving) => Task::KeepCopies {
                outgoing: is_unsaved.then_some(Reason::ClosedWithoutSaving),
                incoming: None,
            },
        };
        let is_saving = matches!(request, None | Some(Request::Save | Request::Close));
        if is_saving && (is_save_due || matches!(task, Task::Save)) {
            self.last_change = None;
        }
        let has_nothing_to_do = match task {
            Task::Record => self.first_unrecorded.is_none(),
            Task::CleanUp => self.recovery_files.is_empty(),
            _ => false,
        };
        if has_nothing_to_do && request.is_none() {
            self.first_unrecorded = None;
            return None;
        }
        self.is_working = true;
        Some(self.work(text.into(), is_unsaved, request, task))
    }

    fn work(
        &mut self,
        text: Arc<str>,
        is_unsaved: bool,
        request: Option<Request>,
        task: Task,
    ) -> Work {
        let next_recovery = self.next_recovery;
        self.next_recovery = next_recovery.saturating_add(Work::MOST_RECOVERY_COPIES);
        Work {
            id: self.id,
            file: self.file.clone(),
            uncopied: self.uncopied.clone(),
            text,
            is_unsaved,
            changes: self.changes,
            first_unrecorded: self.first_unrecorded.take(),
            next_recovery,
            recovery_files: self.recovery_files.clone(),
            recording: None,
            request,
            task,
        }
    }

    /// Writes a recovery copy before it returns, for when the system quits the app and nothing
    /// says how long that takes. Other work can still be running. The older copies go once this one
    /// is complete. It writes nothing if all of the text is saved.
    ///
    /// The draft can go on after this, to try to save as well. That removes the copy if it works.
    pub fn record_now(
        &mut self,
        document: &Document,
        files: &dyn FileAccess,
    ) -> Result<(), FileError> {
        let Some(text) = document.file_text(0) else {
            return Err(FileError::Other("the document has no text".into()));
        };
        // Work that's running can still put older text in the file.
        let could_be_unsaved = self.is_working || self.is_unsaved(&text);
        if !could_be_unsaved || (self.file.is_none() && text.is_empty()) {
            return Ok(());
        }
        let mut work = self.work(text.into(), true, None, Task::Record);
        work.record(files);
        work.recording.unwrap_or(Ok(()))?;
        let recorded = work.recovery_files.pop();
        let left = recovery::remove(files, work.recovery_files);
        if self.is_working {
            self.recorded_meanwhile.extend(recorded);
        } else {
            self.recovery_files = left;
            self.recovery_files.extend(recorded);
        }
        Ok(())
    }

    fn save_task(&self) -> Task {
        match self.state() {
            None | Some(FileState::Conflict { .. }) => Task::Record,
            Some(FileState::Missing(_)) => Task::Check,
            Some(FileState::Seen(_)) => Task::Save,
        }
    }

    /// Takes in the result of some work. The document is the one the writer has now, with
    /// everything typed since.
    #[must_use = "the writer's text can depend on it"]
    pub fn finish(
        &mut self,
        finished: Finished,
        now: Instant,
        document: &Document,
    ) -> Option<Event> {
        self.is_working = false;
        self.cleanup_failed = finished.tried_cleanup && !finished.recovery_files.is_empty();
        self.recovery_files = finished.recovery_files;
        let has_moved = matches!(finished.result, Ok(Outcome::Moved(_)));
        let is_recording_missing = matches!(finished.recording, Some(Err(_)));
        let has_old_copies = !self.recorded_meanwhile.is_empty()
            || is_recording_missing && !self.recovery_files.is_empty();
        self.recovery_files.append(&mut self.recorded_meanwhile);
        self.uncopied = finished.uncopied;
        let is_recorded = matches!(finished.recording, Some(Ok(())));
        match finished.recording {
            Some(Ok(())) => {
                self.recovery_problem = None;
                self.recovery_failed = None;
            }
            Some(Err(error)) => {
                self.recovery_problem = Some(error);
                self.recovery_failed = Some(now);
                if !matches!(finished.result, Ok(Outcome::Saved { .. })) {
                    let first = finished.first_unrecorded.or(self.first_unrecorded);
                    self.first_unrecorded = first;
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
                let state = FileState::Seen(text);
                self.file = Some(DraftFile { path, state });
                self.save_problem = None;
                if !has_changed_since {
                    self.settle();
                }
            }
            Ok(Outcome::Moved(path)) => {
                if let Some(file) = &mut self.file {
                    file.path = path;
                }
            }
            Ok(Outcome::Found { contents, copying }) => {
                let copying = copying.filter(|_| !has_changed_since);
                event = self.compare(contents, copying, now, document);
            }
            Ok(Outcome::Copied) if has_changed_since => {
                let request = finished.request?;
                self.requests.push_front(request.with_incoming_copied());
                return None;
            }
            Ok(Outcome::Copied) => return self.replace(finished.request?, now),
            Err(error) => problem = Some(error),
        }
        if is_recorded && !has_changed_since {
            self.first_unrecorded = None;
        }
        if has_moved && has_old_copies {
            // The newest copy would recover the text to a path where there's no file any more.
            self.first_unrecorded.get_or_insert(now);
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
        let conflict = self.conflict().map(|_| Problem::Conflict);
        let Some(asked) = request.as_ref().and_then(Request::asked) else {
            if let Some(problem) = problem {
                self.file_failed(problem, now);
            }
            return event;
        };
        let problem = match request {
            Some(Request::Close) => {
                if let Some(problem) = &problem {
                    self.file_failed(problem.clone(), now);
                }
                if !self.is_changed {
                    return Some(Event::Closed);
                }
                let no_file = self.file.is_none().then_some(Problem::NoFile);
                let refusal = problem.or(conflict).or(no_file);
                if refusal.is_none() {
                    self.requests.push_front(Request::Close);
                }
                refusal
            }
            Some(Request::SaveAs { path, .. }) => {
                let Some(problem) = problem.or(conflict) else {
                    return Some(Event::SavedAs);
                };
                if let Some(DraftFile { path: own, state }) = &mut self.file
                    && let FileState::Seen(last) = state
                    && *own == path
                {
                    // It can have failed because the file isn't what it was.
                    *state = FileState::Missing(Some(last.clone()));
                    self.requests.push_front(Request::Check);
                    self.unsettle(now);
                }
                if self.is_changed {
                    // The newest recovery copy can name the file that the draft didn't get.
                    self.first_unrecorded.get_or_insert(now);
                }
                Some(problem)
            }
            Some(Request::KeepMine) if problem.is_none() => return Some(Event::SavedAs),
            _ => problem,
        };
        problem.map(|problem| Event::Refused { asked, problem })
    }

    fn is_unsaved(&self, text: &str) -> bool {
        match self.state() {
            None | Some(FileState::Missing(_)) => !text.is_empty(),
            Some(FileState::Seen(contents)) => **contents != *text,
            Some(FileState::Conflict { theirs, .. }) => !theirs.is(text),
        }
    }

    /// The text of the document is in the file, or there is none.
    fn settle(&mut self) {
        if let Some(DraftFile { state, .. }) = &mut self.file
            && let FileState::Conflict {
                theirs: Theirs::Text(theirs),
                ..
            } = state
        {
            *state = FileState::Seen(theirs.clone());
        }
        self.is_changed = false;
        self.last_change = None;
        self.first_unrecorded = None;
        self.recovery_failed = None;
        self.save_problem = None;
    }

    /// The file doesn't have the text any more, though the writer changed nothing.
    fn unsettle(&mut self, now: Instant) {
        if !self.is_changed {
            self.is_changed = true;
            self.first_unrecorded = Some(now);
        }
    }

    /// Works out what the contents of the file mean. The document gets them only if copies of both
    /// were made.
    fn compare(
        &mut self,
        contents: Theirs,
        copying: Option<Result<(), FileError>>,
        now: Instant,
        document: &Document,
    ) -> Option<Event> {
        use FileError::{Gone, NoPermission};
        if let Some(Problem::File(Gone | NoPermission) | Problem::Copy(_)) = self.save_problem {
            self.save_problem = None;
        }
        let text = document.file_text(0)?;
        let file = self.file.as_mut()?;
        let last = file.state.last().cloned();
        let theirs = match contents {
            Theirs::Text(contents) if *contents == *text => {
                file.state = FileState::Seen(contents);
                self.settle();
                return None;
            }
            Theirs::Text(contents) if Some(&contents) == last.as_ref() => {
                file.state = FileState::Seen(contents);
                self.last_change.get_or_insert(now);
                return None;
            }
            theirs => theirs,
        };
        file.state = FileState::Conflict {
            theirs: theirs.clone(),
            last,
        };
        match (theirs, copying) {
            (Theirs::Text(text), Some(Ok(()))) => return Some(self.give(text, Vec::new(), now)),
            (_, Some(Err(error))) => self.save_problem = Some(Problem::Copy(error)),
            _ => {}
        }
        self.unsettle(now);
        None
    }

    /// There are copies of everything that goes now.
    fn replace(&mut self, request: Request, now: Instant) -> Option<Event> {
        match request {
            Request::CloseWithoutSaving => Some(Event::Closed),
            Request::Recover { text, files, .. } => Some(self.give(text, files, now)),
            _ => match self.conflict().cloned() {
                Some(Theirs::Text(theirs)) => Some(self.give(theirs, Vec::new(), now)),
                _ => None,
            },
        }
    }

    fn give(&mut self, text: Arc<str>, recovery_files: Vec<String>, at: Instant) -> Event {
        self.given = Some(Given {
            text: text.clone(),
            at,
            recovery_files,
        });
        Event::Reload(text)
    }

    /// Goes on with the text of the last event if the document got it, and with its own otherwise.
    fn take(&mut self, given: Given, now: Instant, document: &Document) {
        self.changed(now);
        let text = document.file_text(0);
        if text.is_none_or(|text| *text != *given.text) {
            return;
        }
        let own = std::mem::replace(&mut self.recovery_files, given.recovery_files);
        self.recovery_files.extend(own);
        if !self.is_unsaved(&given.text) {
            self.settle();
        }
    }

    fn file_failed(&mut self, problem: Problem, now: Instant) {
        if let Some(file) = &mut self.file
            && problem == Problem::File(FileError::Gone)
        {
            file.state = FileState::Missing(file.state.last().cloned());
            self.unsettle(now);
        }
        self.save_problem = Some(problem);
    }
}

impl Request {
    /// Nothing for the ones that get no answer.
    fn asked(&self) -> Option<Asked> {
        Some(match self {
            Self::Save | Self::Check => return None,
            Self::SaveAs { .. } => Asked::SaveAs,
            Self::KeepMine => Asked::KeepMine,
            Self::KeepTheirs { .. } => Asked::KeepTheirs,
            Self::Recover { .. } => Asked::Recover,
            Self::Close => Asked::Close,
            Self::CloseWithoutSaving => Asked::CloseWithoutSaving,
        })
    }

    fn with_incoming_copied(mut self) -> Self {
        if let Self::KeepTheirs { is_copied } | Self::Recover { is_copied, .. } = &mut self {
            *is_copied = true;
        }
        self
    }
}

/// Some reading and writing for one draft. It doesn't need the draft, so typing can go on.
#[must_use = "the draft waits for the result of `run`"]
#[derive(Debug)]
pub struct Work {
    id: u64,
    file: Option<DraftFile>,
    uncopied: Option<(Arc<str>, FileError)>,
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
    /// Waits for a rename, and then has the path that the draft's file got, if it got another.
    Follow(Option<PathBuf>),
    /// Of the document's text, and of what takes its place.
    KeepCopies {
        outgoing: Option<Reason>,
        incoming: Option<(Arc<str>, Reason)>,
    },
    Refuse(Problem),
}

/// The result of some work, for `Draft::finish`.
#[must_use = "give it to `Draft::finish`"]
#[derive(Debug)]
pub struct Finished {
    changes: u64,
    first_unrecorded: Option<Instant>,
    recording: Option<Result<(), FileError>>,
    recovery_files: Vec<String>,
    uncopied: Option<(Arc<str>, FileError)>,
    tried_cleanup: bool,
    request: Option<Request>,
    result: Result<Outcome, Problem>,
}

#[cfg(test)]
impl Finished {
    pub fn asked(&self) -> Option<Asked> {
        self.request.as_ref()?.asked()
    }
}

#[derive(Debug)]
enum Outcome {
    Nothing,
    /// The file has this text now.
    Saved {
        path: PathBuf,
        text: Arc<str>,
    },
    /// Nothing was written, because the file has this. If the document may get it, `copying` says
    /// whether there are copies of both texts.
    Found {
        contents: Theirs,
        copying: Option<Result<(), FileError>>,
    },
    /// There are copies of everything that goes.
    Copied,
    /// The file has this path now, and the same contents.
    Moved(PathBuf),
}

impl Work {
    /// A draft that's saved as another file gets one under each path.
    const MOST_RECOVERY_COPIES: u64 = 2;

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        Some(&self.file.as_ref()?.path)
    }

    /// Ends work from `Draft::hold_for_rename`. `path` is what the draft's file is called now, or
    /// nothing if it's called what it was. With another path, the recovery copies get that one
    /// too.
    pub(crate) fn follow(mut self, files: &dyn FileAccess, path: Option<PathBuf>) -> Finished {
        if let (Some(path), Some(file)) = (path, &mut self.file) {
            file.path = path.clone();
            self.task = Task::Follow(Some(path));
        }
        self.run(files)
    }

    /// Reads and writes. This can take long, so it belongs on a background thread.
    pub fn run(mut self, files: &dyn FileAccess) -> Finished {
        let has_moved = matches!(self.task, Task::Follow(Some(_)));
        let has_old_path = has_moved && self.is_unsaved && !self.recovery_files.is_empty();
        if self.first_unrecorded.is_some() || has_old_path {
            self.record(files);
        }
        if !matches!(self.task, Task::Record | Task::CleanUp) {
            let uncopied = self.uncopied.take();
            self.uncopied = uncopied.and_then(|(text, _)| {
                let error = self.keep(files, &text, Reason::Opened).err()?;
                Some((text, error))
            });
        }
        let result = self.run_task(files);
        // What the writer saved long ago can be only in the document now.
        let could_be_alone = match &result {
            Ok(Outcome::Found { contents, copying }) => {
                !contents.is(&self.text) && !matches!(copying, Some(Ok(())))
            }
            Err(Problem::File(FileError::Gone)) => true,
            Err(_) => matches!(self.task, Task::SaveAs { .. }),
            _ => false,
        };
        if could_be_alone && !self.is_unsaved {
            self.record(files);
        }
        let tried_cleanup = match (&result, &self.request) {
            (Ok(Outcome::Saved { .. }), _) => true,
            (Ok(Outcome::Copied), Some(Request::CloseWithoutSaving)) => true,
            (Ok(Outcome::Moved(_)), _) => !self.is_unsaved,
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
            uncopied: self.uncopied,
            tried_cleanup,
            request: self.request,
            result,
        }
    }

    fn run_task(&mut self, files: &dyn FileAccess) -> Result<Outcome, Problem> {
        match &self.task {
            Task::Record | Task::CleanUp | Task::Follow(None) => Ok(Outcome::Nothing),
            Task::Follow(Some(path)) => Ok(Outcome::Moved(path.clone())),
            Task::Save => self.save(files),
            Task::SaveAs { path, can_replace } => {
                let (path, can_replace) = (path.clone(), *can_replace);
                self.save_as(files, path, can_replace)
            }
            Task::Check => self.read(files),
            Task::KeepCopies { outgoing, incoming } => {
                let outgoing = outgoing.map(|reason| (&self.text, reason));
                let incoming = incoming.as_ref().map(|(text, reason)| (text, *reason));
                [outgoing, incoming]
                    .into_iter()
                    .flatten()
                    .try_for_each(|(text, reason)| self.keep(files, text, reason))
                    .map_err(Problem::Copy)?;
                Ok(Outcome::Copied)
            }
            Task::Refuse(problem) => Err(problem.clone()),
        }
    }

    fn keep(&self, files: &dyn FileAccess, text: &str, reason: Reason) -> Result<(), FileError> {
        if text.is_empty() {
            return Ok(());
        }
        let path = self.file.as_ref().map(|file| file.path.as_path());
        copies::keep(files, Owner::new(path, self.id), text.as_bytes(), reason)
    }

    fn save(&self, files: &dyn FileAccess) -> Result<Outcome, Problem> {
        let Some(DraftFile {
            path,
            state: FileState::Seen(contents),
        }) = &self.file
        else {
            return Ok(Outcome::Nothing);
        };
        match files.replace_draft(path, contents.as_bytes(), self.text.as_bytes()) {
            Ok(()) => Ok(Outcome::Saved {
                path: path.clone(),
                text: self.text.clone(),
            }),
            Err(FileError::ChangedElsewhere) => self.read(files),
            Err(error) => Err(Problem::File(error)),
        }
    }

    fn read(&self, files: &dyn FileAccess) -> Result<Outcome, Problem> {
        let Some(DraftFile { path, state }) = &self.file else {
            return Ok(Outcome::Nothing);
        };
        let contents = Theirs::new(files.read_draft(path).map_err(Problem::File)?);
        let can_reload = !self.is_unsaved && matches!(state, FileState::Seen(_));
        let copying = match &contents {
            Theirs::Text(theirs) if can_reload && *theirs != self.text => {
                let outgoing = self.keep(files, &self.text, Reason::Reloaded);
                Some(outgoing.and_then(|()| self.keep(files, theirs, Reason::FromAnotherApp)))
            }
            _ => None,
        };
        Ok(Outcome::Found { contents, copying })
    }

    fn save_as(
        &mut self,
        files: &dyn FileAccess,
        path: PathBuf,
        can_replace: bool,
    ) -> Result<Outcome, Problem> {
        let own = self.file.as_ref().filter(|file| file.path == path);
        let last = own.and_then(|file| file.state.last());
        let is_own = own.is_some();
        let existing = match files.read_draft(&path) {
            Ok(existing) => Some(existing),
            Err(FileError::Gone) => None,
            Err(error) => return Err(Problem::File(error)),
        };
        let text = self.text.clone();
        let is_done = existing.as_deref() == Some(text.as_bytes());
        if let Some(existing) = existing.as_ref().filter(|_| !is_done)
            && last.is_none_or(|last| last.as_bytes() != existing)
        {
            if !can_replace && is_own {
                let contents = Theirs::new(existing.clone());
                let copying = None;
                return Ok(Outcome::Found { contents, copying });
            }
            if !can_replace {
                return Err(Problem::File(FileError::AlreadyExists));
            }
            copies::keep(files, Owner::File(&path), existing, Reason::Replaced)
                .map_err(Problem::Copy)?;
        }
        if !is_done && !is_own && self.is_unsaved {
            // Without this one, a crash right after the save would offer the text for recovery as
            // if it had never been saved.
            self.record_for(files, Some(path.clone()), existing.as_deref());
        }
        match existing.filter(|_| !is_done) {
            Some(existing) => files.replace_draft(&path, &existing, text.as_bytes()),
            None if is_done => Ok(()),
            None => files.create_draft(&path, text.as_bytes()),
        }
        .map_err(Problem::File)?;
        Ok(Outcome::Saved { path, text })
    }

    fn record(&mut self, files: &dyn FileAccess) {
        let file = self.file.as_ref();
        let last = file.and_then(|file| file.state.last()).cloned();
        let path = file.map(|file| file.path.clone());
        self.record_for(files, path, last.as_deref().map(str::as_bytes));
    }

    fn record_for(&mut self, files: &dyn FileAccess, path: Option<PathBuf>, file: Option<&[u8]>) {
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
