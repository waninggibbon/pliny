use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Instant,
};

use futures_util::{FutureExt as _, future::Shared};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, TaskExt as _,
};
use pliny_core::{
    Asked, Draft, Event, FileAccess, FileError, Finished, Problem, Recovered, SAVE_PAUSE, Theirs,
};
use pliny_doc::{
    Document, FormatState, Formats, ParagraphStyle, SelectedStyle, ViewMode, Viewpoint, Words,
};
use pliny_editor::{Editor, EditorEvent, Tokens};
use pliny_theme::Colors;

use crate::bars::WordCount;

/// One open draft with its text, and everything that keeps the text safe. It goes on by itself
/// whether or not it's on screen.
///
/// It emits what only the window can do something about, and calls `notify` when anything else
/// that shows has changed.
pub(crate) struct OpenDraft {
    files: Arc<dyn FileAccess>,
    draft: Draft,
    editor: Entity<Editor>,
    _editor_events: [Subscription; 2],

    /// Where the draft's words are, unless that isn't known yet for the text as it is now.
    words: Option<Words>,
    /// Finds the words. The next change to the text cancels it.
    counting: Option<Task<()>>,
    /// What the bottom row shows, which can be from right before the last change.
    word_count: Option<WordCount>,
    /// What the text at the cursor or in the selection has. It can be from right before the last
    /// change.
    formats: FormatState,
    /// Reads the formats. The next change to the text or the selection cancels it.
    reading: Option<Task<()>>,

    working: Option<Working>,
    /// Calls `go_on` when something is due.
    next_due: Option<Task<()>>,
    /// Ends the run of typing that one undo takes back.
    pause: Option<Task<()>>,

    /// What the draft was asked and hasn't answered yet.
    pending: Option<Pending>,
    /// Goes away with the next edit or move.
    passing_problem: Option<SharedString>,
    /// Why the last answer to a conflict didn't work.
    conflict_problem: Option<Problem>,
}

/// Work on another thread. The result stays here if the draft goes before it's taken.
type Working = Shared<Task<Arc<Mutex<Option<Finished>>>>>;

#[derive(Clone, Debug)]
pub(crate) enum Pending {
    SaveAs(PathBuf),
    KeepMine,
    KeepTheirs,
}

#[derive(Clone, Debug)]
pub(crate) enum DraftEvent {
    /// The writer did something in the text, and the draft knows about it.
    Edited(EditorEvent),
    /// The draft has this file now.
    SavedAs(PathBuf),
    /// See `Event::Closed`.
    Closed,
    /// See `Event::Refused`. A conflict's own bar shows why an answer to it was refused, so that
    /// isn't an event.
    Refused {
        asked: Asked,
        problem: Problem,
        pending: Option<Pending>,
    },
}

impl EventEmitter<DraftEvent> for OpenDraft {}

impl Focusable for OpenDraft {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl OpenDraft {
    pub fn new(
        files: Arc<dyn FileAccess>,
        draft: Draft,
        text: &str,
        mode: ViewMode,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Self {
        let document = Document::new([text]);
        let editor =
            cx.new(|cx| Editor::new(document, mode, Tokens::new(colors), Rc::new(|_| None), cx));
        let editor_events = [
            cx.subscribe(&editor, Self::on_editor_event),
            cx.subscribe(&editor, Self::on_editor_problem),
        ];
        let mut this = Self {
            files,
            draft,
            editor,
            _editor_events: editor_events,
            words: None,
            counting: None,
            word_count: None,
            formats: FormatState {
                formats: Formats::default(),
                is_bulleted_list: false,
                is_numbered_list: false,
                style: SelectedStyle::Shared(ParagraphStyle::Text),
            },
            reading: None,
            working: None,
            next_due: None,
            pause: None,
            pending: None,
            passing_problem: None,
            conflict_problem: None,
        };
        this.read_text(cx);
        this
    }

    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    pub fn path(&self) -> Option<&Path> {
        self.draft.path()
    }

    pub fn is_saved(&self) -> bool {
        self.draft.is_saved()
    }

    pub fn conflict(&self) -> Option<&Theirs> {
        self.draft.conflict()
    }

    /// Whether the file isn't there any more. Only `save_as` creates it again.
    pub fn is_file_gone(&self) -> bool {
        self.draft.save_problem() == Some(&Problem::File(FileError::Gone))
    }

    pub fn word_count(&self) -> Option<WordCount> {
        self.word_count
    }

    pub fn formats(&self) -> &FormatState {
        &self.formats
    }

    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    pub fn saved_state(&self) -> &'static str {
        match self.draft.path() {
            None if self.draft.is_saved() => "New draft",
            None => "Not in a file yet",
            Some(_) if self.draft.is_saved() => "Saved",
            Some(_) if self.draft.conflict().is_some() || self.draft.save_problem().is_some() => {
                "Not saved"
            }
            Some(_) => "Not saved yet",
        }
    }

    pub fn problem(&self) -> Option<SharedString> {
        if let Some(problem) = &self.passing_problem {
            return Some(problem.clone());
        }
        let save_problem = self.draft.save_problem();
        if let Some(problem) = self.conflict_problem.as_ref().or(save_problem) {
            return Some(match problem {
                Problem::File(FileError::Gone) => {
                    "The file or its folder is gone. Save to create it again.".into()
                }
                Problem::File(error) => format!("Not saved: {error}").into(),
                problem => problem.to_string().into(),
            });
        }
        if let Some(error) = self.draft.recovery_problem() {
            return Some(format!("A crash could lose text now: {error}").into());
        }
        let error = self.draft.copy_problem()?;
        let message = format!("Pliny has no copy of the draft as you opened it: {error}");
        Some(message.into())
    }

    /// Counts the words again and reads the formats, away from the thread that draws the window.
    /// This has to follow every change to the text.
    fn read_text(&mut self, cx: &mut Context<Self>) {
        self.words = None;
        let texts = texts(self.editor.read(cx).document());
        let counting = cx.background_spawn(async move { Words::of_sections(texts) });
        self.counting = Some(cx.spawn(async move |this, cx| {
            let words = counting.await;
            log(this.update(cx, |this, cx| {
                this.words = Some(words);
                this.show_word_count(cx);
            }));
        }));
        self.show_word_count(cx);
        self.read_formats(cx);
    }

    fn show_word_count(&mut self, cx: &mut Context<Self>) {
        let selection = self.editor.read(cx).viewpoint().selection();
        let word_count = match &self.words {
            Some(words) => Some(WordCount {
                all: words.count(),
                selected: (!selection.is_cursor())
                    .then(|| words.count_between(selection.start(), selection.end())),
            }),
            None => self.word_count.map(|count| WordCount {
                selected: count.selected.filter(|_| !selection.is_cursor()),
                ..count
            }),
        };
        if self.word_count != word_count {
            self.word_count = word_count;
            cx.notify();
        }
    }

    /// Reads what the toolbar shows, away from the thread that draws the window. This has to follow
    /// every change to the text, the selection and what's typed next.
    fn read_formats(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let viewpoint: Viewpoint = editor.viewpoint().clone();
        let texts = texts(editor.document());
        let reading = cx.background_spawn(async move {
            // A copy of the draft itself would take its whole undo history along.
            let document = Document::new(texts.iter().map(String::as_str));
            viewpoint.format_state(&document)
        });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let state = reading.await;
            log(this.update(cx, |this, cx| match state {
                Ok(state) if state != this.formats => {
                    this.formats = state;
                    cx.notify();
                }
                Ok(_) => {}
                Err(error) => eprintln!("The toolbar can't show the format: {error}"),
            }));
        }));
    }

    /// Lets the draft do what's due. This has to follow every call to the draft.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let work = self.draft.next_work(now, self.editor.read(cx).document());
        if let Some(work) = work {
            let files = self.files.clone();
            let working = cx
                .background_spawn(async move { Arc::new(Mutex::new(Some(work.run(&*files)))) })
                .shared();
            self.working = Some(working.clone());
            cx.spawn(async move |this, cx| {
                let finished = take(&*working.await);
                this.update(cx, |this, cx| this.finish(finished, cx))
            })
            .detach_and_log_err(cx);
        }
        self.next_due = self.draft.next_due().map(|due| {
            let wait = due.saturating_duration_since(now);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                log(this.update(cx, |this, cx| this.go_on(cx)));
            })
        });
        if self.draft.conflict().is_none() {
            self.conflict_problem = None;
        }
        cx.notify();
    }

    fn finish(&mut self, finished: Option<Finished>, cx: &mut Context<Self>) {
        self.working = None;
        let Some(finished) = finished else {
            return;
        };
        let now = cx.background_executor().now();
        let document = self.editor.read(cx).document();
        match self.draft.finish(finished, now, document) {
            None => {}
            Some(Event::Reload(text)) => {
                if matches!(self.pending, Some(Pending::KeepTheirs)) {
                    self.pending = None;
                }
                let reloaded = self
                    .editor
                    .update(cx, |editor, cx| editor.reload(0, &text, cx));
                if let Err(error) = reloaded {
                    self.passing_problem = Some(format!("Nothing changed: {error}").into());
                }
                self.read_text(cx);
            }
            Some(Event::SavedAs) => {
                if let Some(Pending::SaveAs(path)) = self.pending.take() {
                    cx.emit(DraftEvent::SavedAs(path));
                }
            }
            Some(Event::Closed) => cx.emit(DraftEvent::Closed),
            Some(Event::Refused { asked, problem }) => self.refused(asked, problem, cx),
        }
        self.go_on(cx);
    }

    fn refused(&mut self, asked: Asked, problem: Problem, cx: &mut Context<Self>) {
        let pending = match asked {
            Asked::SaveAs | Asked::KeepMine | Asked::KeepTheirs => self.pending.take(),
            _ => None,
        };
        match (asked, problem) {
            (Asked::KeepMine | Asked::KeepTheirs, Problem::NoConflict) => {}
            (Asked::KeepMine | Asked::KeepTheirs, problem) => self.conflict_problem = Some(problem),
            (asked, problem) => cx.emit(DraftEvent::Refused {
                asked,
                problem,
                pending,
            }),
        }
    }

    fn on_editor_event(&mut self, _: Entity<Editor>, event: &EditorEvent, cx: &mut Context<Self>) {
        if self.passing_problem.take().is_some() {
            cx.notify();
        }
        match event {
            EditorEvent::CursorMoved => {
                self.show_word_count(cx);
                self.read_formats(cx);
            }
            EditorEvent::ViewpointChanged => self.read_formats(cx),
            EditorEvent::TextChanged => {
                self.read_text(cx);
                self.draft.changed(cx.background_executor().now());
                self.pause = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SAVE_PAUSE).await;
                    log(this.update(cx, |this, cx| {
                        this.editor.update(cx, |editor, _| editor.end_run());
                    }));
                }));
                self.go_on(cx);
            }
        }
        cx.emit(DraftEvent::Edited(*event));
    }

    fn on_editor_problem(
        &mut self,
        _: Entity<Editor>,
        problem: &pliny_editor::Problem,
        cx: &mut Context<Self>,
    ) {
        self.passing_problem = Some(problem.to_string().into());
        cx.notify();
    }

    /// Puts unfinished text from an input method in the draft. Returns whether there was some.
    pub fn finish_composition(&mut self, cx: &mut Context<Self>) -> bool {
        let editor = &self.editor;
        let has_changed = editor.update(cx, |editor, cx| editor.finish_composition(cx));
        if has_changed {
            // The editor's own event comes only after this update.
            self.draft.changed(cx.background_executor().now());
        }
        has_changed
    }

    pub fn check_file(&mut self, cx: &mut Context<Self>) {
        self.draft.check_file();
        self.go_on(cx);
    }

    /// Only for a draft with a file.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        self.draft.save();
        self.go_on(cx);
    }

    /// The answer is `SavedAs` or `Refused`.
    pub fn save_as(&mut self, path: PathBuf, can_replace: bool, cx: &mut Context<Self>) {
        self.pending = Some(Pending::SaveAs(path.clone()));
        self.draft.save_as(path, can_replace);
        self.go_on(cx);
    }

    pub fn keep_mine(&mut self, cx: &mut Context<Self>) {
        self.pending = Some(Pending::KeepMine);
        self.conflict_problem = None;
        self.draft.keep_mine();
        self.go_on(cx);
    }

    pub fn keep_theirs(&mut self, cx: &mut Context<Self>) {
        self.pending = Some(Pending::KeepTheirs);
        self.conflict_problem = None;
        self.draft.keep_theirs();
        self.go_on(cx);
    }

    /// Goes on with text from before a crash. The answer is `Refused`, or the text is there.
    pub fn recover(&mut self, recovered: &Recovered, cx: &mut Context<Self>) {
        self.draft.recover(recovered);
        self.go_on(cx);
    }

    /// Saves first. The answer is `Closed` or `Refused`.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.draft.close();
        self.go_on(cx);
    }

    /// The answer is `Closed` or `Refused`.
    pub fn close_without_saving(&mut self, cx: &mut Context<Self>) {
        self.draft.close_without_saving();
        self.go_on(cx);
    }

    /// The first half of what's left to do when the system quits Pliny. The recovery copy is there
    /// before this returns.
    pub fn record_now(&mut self, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        let document = self.editor.read(cx).document();
        if let Err(error) = self.draft.record_now(document, &*self.files) {
            eprintln!("Pliny couldn't write a recovery copy before it quit: {error}");
        }
    }

    /// The other half, which doesn't need this draft any more.
    pub fn save_and_go(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let document = self.editor.read(cx).document().clone();
        let mut draft = std::mem::replace(&mut self.draft, Draft::new(0));
        let working = self.working.take();
        let files = self.files.clone();
        let now = cx.background_executor().now();
        cx.background_spawn(async move {
            if let Some(working) = working
                && let Some(finished) = take(&*working.await)
            {
                save_and_close(&mut draft, Some(finished), now, &document, &*files);
            } else {
                save_and_close(&mut draft, None, now, &document, &*files);
            }
        })
    }
}

fn texts(document: &Document) -> Vec<String> {
    (0..document.section_count())
        .filter_map(|section| document.section_text(section))
        .collect()
}

/// Goes on until the draft says whether it could close.
fn save_and_close(
    draft: &mut Draft,
    mut finished: Option<Finished>,
    now: Instant,
    document: &Document,
    files: &dyn FileAccess,
) {
    draft.close();
    loop {
        let event = finished.and_then(|finished| draft.finish(finished, now, document));
        if let Some(
            Event::Closed
            | Event::Refused {
                asked: Asked::Close,
                ..
            },
        ) = event
        {
            return;
        }
        let Some(work) = draft.next_work(now, document) else {
            return;
        };
        finished = Some(work.run(files));
    }
}

fn take(finished: &Mutex<Option<Finished>>) -> Option<Finished> {
    finished.lock().ok()?.take()
}

pub(crate) fn log(result: anyhow::Result<()>) {
    if let Err(error) = result {
        eprintln!("Pliny's draft or window is gone: {error:#}");
    }
}
