use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use futures_util::{FutureExt as _, future::Shared};
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Pixels, PlatformDisplay, PromptButton, PromptLevel,
    Render, SharedString, Styled as _, Subscription, Task, TaskExt as _, Window, WindowAppearance,
    div,
};
use pliny_core::{
    Asked, Draft, Event, FileAccess, FileError, FileSince, Finished, Opened, Problem, Recoverable,
    Recovered, SAVE_PAUSE, WindowPlace,
};
use pliny_doc::{Document, ViewMode, Words};
use pliny_editor::{Editor, EditorEvent, Tokens};
use pliny_theme::{Colors, Shade};

use crate::{
    bars::{self, ConflictButtons, WindowTokens, WordCount},
    mac_files::real_path,
    settings::OpenSettings,
    toolbar::Tools,
};

const UNTITLED: &str = "Untitled";

/// Any other ending can be part of a title, such as "Why I left Next.js".
const TEXT_EXTENSIONS: [&str; 7] = ["md", "markdown", "mdown", "mkd", "mdx", "txt", "text"];

/// How much of a new draft tells the writer which one it was.
const QUOTED_CHARACTERS: usize = 60;

/// The window with one draft.
pub(crate) struct DraftWindow {
    files: Arc<dyn FileAccess>,
    documents: PathBuf,
    last_folder: Option<PathBuf>,
    last_id: u64,
    settings: Entity<OpenSettings>,
    /// How the system shows the window. It's the chosen appearance, unless that's to match the
    /// system.
    shade: Shade,
    pub tokens: WindowTokens,
    pub draft: Draft,
    pub editor: Entity<Editor>,
    editor_events: [Subscription; 2],
    _window_events: [Subscription; 5],
    conflict_buttons: ConflictButtons,
    pub tools: Tools,

    /// Where the draft's words are, unless that isn't known yet for the text as it is now.
    words: Option<Words>,
    /// Finds the words. The next change to the text cancels it.
    counting: Option<Task<()>>,
    /// What the bottom row shows, which can be from right before the last change.
    pub word_count: Option<WordCount>,

    working: Option<Working>,
    /// Calls `go_on` when something is due.
    next_due: Option<Task<()>>,
    /// Ends the run of typing that one undo takes back.
    pause: Option<Task<()>>,
    opening: Option<Task<()>>,

    /// What the draft was asked and hasn't answered yet.
    pending: Option<Pending>,
    /// What happens once the draft is closed.
    leaving: Option<Leaving>,
    /// Whether a question or a file panel is open.
    is_asking: bool,
    panel: Option<Panel>,
    /// Text from before a crash that the writer hasn't answered about, with the one in question
    /// first.
    offers: VecDeque<Recovered>,

    /// Goes away with the next edit or move.
    passing_problem: Option<SharedString>,
    /// Why the last answer to a conflict didn't work.
    conflict_problem: Option<Problem>,
    launch_problem: Option<SharedString>,
    /// The window's title, and whether the close button shows the unsaved dot.
    pub shown_title: Option<(SharedString, bool)>,
}

/// Work on another thread. The result stays here if the window goes before it's taken.
type Working = Shared<Task<Arc<Mutex<Option<Finished>>>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pending {
    SaveAs(PathBuf),
    KeepMine,
    KeepTheirs,
}

/// An open file panel. The writer can go back to the text without answering it.
struct Panel {
    name: &'static str,
    /// Whether a command was refused because of it.
    is_in_the_way: bool,
}

enum Leaving {
    /// Pliny quits once its window is gone.
    Close,
    New,
    Open(Box<Opened>),
    /// The same, and then puts text from before a crash in it.
    Recover(Box<Opened>, Option<Recovered>),
}

struct Question {
    message: String,
    detail: String,
    answers: Vec<(PromptButton, Answer)>,
}

#[derive(Clone, Debug)]
enum Answer {
    ChooseFile,
    SaveAs { path: PathBuf, can_replace: bool },
    Close,
    CloseWithoutSaving,
    Recover,
    Decline,
    DecideLater,
    Cancel,
}

impl DraftWindow {
    pub fn new(
        files: Arc<dyn FileAccess>,
        documents: PathBuf,
        found: Recoverable,
        folder_problem: Option<String>,
        settings: Entity<OpenSettings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let id = new_id(0);
        let shade = shade_of(window.appearance());
        let colors = settings.read(cx).get().theme.colors(shade);
        let (editor, editor_events) = new_editor("", ViewMode::Hidden, colors, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        let window_events = [
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.draft.check_file();
                    this.go_on(window, cx);
                }
            }),
            cx.on_app_quit(|this, cx| this.save_what_it_can(cx)),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.appearance_changed(window.appearance(), cx);
            }),
            cx.observe(&settings, |this, _, cx| this.show_theme(cx)),
            cx.observe_window_bounds(window, |this, window, cx| this.remember_place(window, cx)),
        ];
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.close(window, cx)).is_err()
        });
        let folder_problem = folder_problem.map(|error| {
            format!("Pliny can't use its folder, so a crash could lose text: {error}").into()
        });
        let found_problem = found
            .problem
            .map(|error| format!("Text from before a crash can't be read: {error}").into());
        let mut this = Self {
            files,
            documents,
            last_folder: None,
            last_id: id,
            settings,
            shade,
            tokens: WindowTokens::new(colors),
            draft: Draft::new(id),
            editor,
            editor_events,
            _window_events: window_events,
            conflict_buttons: ConflictButtons::new(cx),
            tools: Tools::new(cx),
            words: None,
            counting: None,
            word_count: None,
            working: None,
            next_due: None,
            pause: None,
            opening: None,
            pending: None,
            leaving: None,
            is_asking: false,
            panel: None,
            offers: found.drafts.into(),
            passing_problem: None,
            conflict_problem: None,
            launch_problem: folder_problem.or(found_problem),
            shown_title: None,
        };
        this.read_text(cx);
        this.show_state(window, cx);
        this.offer_next(window, cx);
        this
    }

    pub fn appearance_changed(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        self.shade = shade_of(appearance);
        self.show_theme(cx);
    }

    fn colors(&self, cx: &App) -> Colors {
        self.settings.read(cx).get().theme.colors(self.shade)
    }

    fn show_theme(&mut self, cx: &mut Context<Self>) {
        let colors = self.colors(cx);
        self.tokens = WindowTokens::new(colors);
        let tokens = Tokens::new(colors);
        self.editor
            .update(cx, |editor, cx| editor.set_tokens(tokens, cx));
        cx.notify();
    }

    fn remember_place(&mut self, window: &Window, cx: &mut Context<Self>) {
        let place = place_of(window, cx);
        self.settings
            .update(cx, |settings, cx| settings.window_moved(place, cx));
    }

    /// Counts the words again and reads the formats, away from the thread that draws the window.
    /// This has to follow every change to the text.
    fn read_text(&mut self, cx: &mut Context<Self>) {
        self.words = None;
        let document = self.editor.read(cx).document();
        let sections = 0..document.section_count();
        let texts: Vec<String> = sections
            .filter_map(|section| document.section_text(section))
            .collect();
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

    /// Lets the draft do what's due. This has to follow every call to the draft.
    fn go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let work = self.draft.next_work(now, self.editor.read(cx).document());
        if let Some(work) = work {
            let files = self.files.clone();
            let working = cx
                .background_spawn(async move { Arc::new(Mutex::new(Some(work.run(&*files)))) })
                .shared();
            self.working = Some(working.clone());
            cx.spawn_in(window, async move |this, cx| {
                let finished = take(&*working.await);
                this.update_in(cx, |this, window, cx| this.finish(finished, window, cx))
            })
            .detach_and_log_err(cx);
        }
        self.next_due = self.draft.next_due().map(|due| {
            let wait = due.saturating_duration_since(now);
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(wait).await;
                log(this.update_in(cx, |this, window, cx| this.go_on(window, cx)));
            })
        });
        self.show_state(window, cx);
    }

    fn finish(&mut self, finished: Option<Finished>, window: &mut Window, cx: &mut Context<Self>) {
        self.working = None;
        let Some(finished) = finished else {
            return;
        };
        let now = cx.background_executor().now();
        let document = self.editor.read(cx).document();
        match self.draft.finish(finished, now, document) {
            None => {}
            Some(Event::Reload(text)) => {
                if self.pending == Some(Pending::KeepTheirs) {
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
                    self.last_folder = path.parent().map(Into::into);
                    if self.leaving.is_some() {
                        self.draft.close();
                    }
                }
            }
            Some(Event::Closed) => self.leave(window, cx),
            Some(Event::Refused { asked, problem }) => self.refused(asked, problem, window, cx),
        }
        self.go_on(window, cx);
    }

    fn show_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = (self.name().into(), !self.draft.is_saved());
        if self.shown_title.as_ref() != Some(&title) {
            window.set_window_title(&title.0);
            window.set_window_edited(title.1);
            self.shown_title = Some(title);
        }
        let conflict = self.draft.conflict();
        let is_focus_gone = self.conflict_buttons.have_lost_focus(conflict, window);
        if conflict.is_none() {
            self.conflict_problem = None;
        }
        if is_focus_gone {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    fn name(&self) -> String {
        self.draft.path().map_or_else(|| UNTITLED.into(), file_name)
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

    pub fn problem(&self, cx: &App) -> Option<SharedString> {
        let panel = self.panel.as_ref().filter(|panel| panel.is_in_the_way);
        let Some(panel) = panel else {
            return self.own_problem(cx);
        };
        let mut message = format!(
            "The {} panel is still open. Choose a file there first, or cancel it.",
            panel.name
        );
        if let Some(problem) = self.own_problem(cx) {
            message.push(' ');
            message.push_str(&problem);
        }
        Some(message.into())
    }

    fn own_problem(&self, cx: &App) -> Option<SharedString> {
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
        if let Some(error) = self.draft.copy_problem() {
            let message = format!("Pliny has no copy of the draft as you opened it: {error}");
            return Some(message.into());
        }
        let settings_problem = self.settings.read(cx).problem();
        match (&self.launch_problem, settings_problem) {
            (Some(launch), Some(settings)) => Some(format!("{launch}. {settings}").into()),
            (launch, settings) => launch.as_ref().or(settings).cloned(),
        }
    }

    fn on_editor_event(
        &mut self,
        _: &Entity<Editor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.passing_problem.take().is_some() {
            cx.notify();
        }
        match event {
            EditorEvent::CursorMoved => {
                self.show_word_count(cx);
                self.read_formats(cx);
                self.selection_moved(window, cx);
            }
            EditorEvent::ViewpointChanged => self.read_formats(cx),
            EditorEvent::TextChanged => {
                self.read_text(cx);
                self.text_changed(window, cx);
                self.draft.changed(cx.background_executor().now());
                self.pause = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SAVE_PAUSE).await;
                    log(this.update(cx, |this, cx| {
                        this.editor.update(cx, |editor, _| editor.end_run());
                    }));
                }));
                self.go_on(window, cx);
            }
        }
    }

    fn on_editor_problem(
        &mut self,
        _: &Entity<Editor>,
        problem: &pliny_editor::Problem,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.passing_problem = Some(problem.to_string().into());
        cx.notify();
    }

    /// Puts unfinished text from an input method in the draft. Returns whether there was some.
    fn finish_composition(&mut self, cx: &mut Context<Self>) -> bool {
        let editor = &self.editor;
        let has_changed = editor.update(cx, |editor, cx| editor.finish_composition(cx));
        if has_changed {
            // The editor's own event comes only after this update.
            self.draft.changed(cx.background_executor().now());
        }
        has_changed
    }

    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.editor.focus_handle(cx), cx);
    }

    pub fn is_in_editor(&self, window: &Window, cx: &App) -> bool {
        self.editor.focus_handle(cx).is_focused(window)
    }

    pub fn focus_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let is_in_editor = self.is_in_editor(window, cx);
        if is_in_editor && self.draft.conflict().is_some() {
            window.focus(&self.conflict_buttons.keep_mine, cx);
        } else if is_in_editor || self.conflict_buttons.have_focus(window) {
            self.focus_toolbar(window, cx);
        } else {
            self.focus_editor(window, cx);
        }
    }

    /// Whether the writer has to answer something first, or Pliny has to finish something. A
    /// question covers the window, but a panel can be behind it, so the bottom line names that.
    fn is_busy(&mut self, cx: &mut Context<Self>) -> bool {
        self.point_to_panel(cx);
        self.is_asking || self.leaving.is_some() || self.pending.is_some() || self.opening.is_some()
    }

    fn point_to_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.panel {
            panel.is_in_the_way = true;
            cx.notify();
        }
    }

    fn panel_opens(&mut self, name: &'static str) {
        self.is_asking = true;
        self.panel = Some(Panel {
            name,
            is_in_the_way: false,
        });
    }

    fn panel_closed(&mut self, cx: &mut Context<Self>) {
        self.is_asking = false;
        self.panel = None;
        cx.notify();
    }

    pub fn start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.close_for(Leaving::New, window, cx);
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.point_to_panel(cx);
        self.close_for(Leaving::Close, window, cx);
    }

    fn close_for(&mut self, leaving: Leaving, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_asking || self.leaving.is_some() {
            return;
        }
        self.opening = None;
        self.leaving = Some(leaving);
        self.finish_composition(cx);
        // A draft that's being saved as another file closes after that.
        if !matches!(self.pending, Some(Pending::SaveAs(_))) {
            self.draft.close();
        }
        self.go_on(window, cx);
    }

    /// The draft is closed, so it can go.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.finish_composition(cx) {
            self.draft.close();
            return;
        }
        match self.leaving.take() {
            None => {}
            Some(Leaving::Close) => window.remove_window(),
            Some(Leaving::New) => {
                let draft = Draft::new(self.next_id());
                self.show(draft, "", window, cx);
            }
            Some(Leaving::Open(opened)) => {
                self.offers = opened.recovered.into();
                self.show(opened.draft, &opened.text, window, cx);
                self.offer_next(window, cx);
            }
            Some(Leaving::Recover(opened, recovered)) => {
                self.show(opened.draft, &opened.text, window, cx);
                if let Some(recovered) = recovered {
                    self.draft.recover(&recovered);
                    self.offers = [recovered].into();
                }
            }
        }
    }

    /// Shows another draft in place of the one that's closed.
    fn show(&mut self, draft: Draft, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.editor.read(cx).viewpoint().mode();
        (self.editor, self.editor_events) = new_editor(text, mode, self.colors(cx), window, cx);
        self.focus_editor(window, cx);
        if let Some(path) = draft.path() {
            self.last_folder = path.parent().map(Into::into);
        }
        self.draft = draft;
        // Another app can have changed the file while the last draft was closing.
        self.draft.check_file();
        self.pause = None;
        self.passing_problem = None;
        self.word_count = None;
        self.close_menu(window, cx);
        self.selection_moved(window, cx);
        self.read_text(cx);
    }

    fn next_id(&mut self) -> u64 {
        self.last_id = new_id(self.last_id);
        self.last_id
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_gone = self.draft.save_problem() == Some(&Problem::File(FileError::Gone));
        match self.draft.path().map(Path::to_path_buf) {
            None => self.save_as_another(window, cx),
            Some(path) if is_gone => {
                if !self.is_busy(cx) {
                    let question = Question {
                        message: format!("“{}” is gone", file_name(&path)),
                        detail: "It was moved, renamed or deleted, or its disk isn't there. The \
                                 text is still here."
                            .into(),
                        answers: vec![
                            (
                                PromptButton::ok("Create It Again"),
                                Answer::SaveAs {
                                    path,
                                    can_replace: false,
                                },
                            ),
                            another_file(),
                            cancel(),
                        ],
                    };
                    self.ask(question, window, cx);
                }
            }
            Some(_) => {
                self.draft.save();
                self.go_on(window, cx);
            }
        }
    }

    pub fn save_as_another(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.choose_file(window, cx);
        }
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel_opens("save");
        let own_folder = self.draft.path().and_then(Path::parent);
        let folder = own_folder
            .or(self.last_folder.as_deref())
            .unwrap_or(&self.documents);
        let name = self
            .draft
            .path()
            .map_or_else(|| format!("{UNTITLED}.md"), file_name);
        let choosing = cx.prompt_for_new_path(folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = match choosing.await {
                Ok(Ok(Some(path))) => {
                    let resolving = cx.background_spawn(async move {
                        let (path, is_named_by_writer) = with_extension(path);
                        // Saving says what's wrong with a folder that can't be found.
                        (real_path(&path).unwrap_or(path), is_named_by_writer)
                    });
                    Ok(Some(resolving.await))
                }
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => Ok(None),
            };
            this.update_in(cx, |this, window, cx| {
                this.panel_closed(cx);
                match chosen {
                    Ok(Some((path, can_replace))) => {
                        this.save_as(path, can_replace, window, cx);
                        return;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let message = format!("The save panel can't open: {error:#}");
                        this.passing_problem = Some(message.into());
                    }
                }
                this.leaving = None;
            })
        })
        .detach_and_log_err(cx);
    }

    fn save_as(
        &mut self,
        path: PathBuf,
        can_replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending = Some(Pending::SaveAs(path.clone()));
        self.draft.save_as(path, can_replace);
        self.go_on(window, cx);
    }

    pub fn keep_mine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.pending = Some(Pending::KeepMine);
            self.conflict_problem = None;
            self.draft.keep_mine();
            self.go_on(window, cx);
        }
    }

    pub fn keep_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.pending = Some(Pending::KeepTheirs);
            self.conflict_problem = None;
            self.draft.keep_theirs();
            self.go_on(window, cx);
        }
    }

    pub fn choose_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(cx) {
            return;
        }
        self.panel_opens("open");
        let choosing = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = choosing.await;
            this.update_in(cx, |this, window, cx| {
                this.panel_closed(cx);
                match chosen {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            this.open(path, window, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        let message = format!("The open panel can't open: {error:#}");
                        this.passing_problem = Some(message.into());
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
            })
        })
        .detach_and_log_err(cx);
    }

    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_id();
        let files = self.files.clone();
        let own_path = self.draft.path().map(Path::to_path_buf);
        let name = file_name(&path);
        let reading = cx.background_spawn(async move {
            let path = real_path(&path)?;
            if Some(&path) == own_path.as_ref() {
                return Ok(None);
            }
            Draft::open(id, path, &*files).map(Some)
        });
        self.opening = Some(cx.spawn_in(window, async move |this, cx| {
            let opened = reading.await;
            log(this.update_in(cx, |this, window, cx| {
                this.opening = None;
                match opened {
                    Ok(Some(opened)) => {
                        this.close_for(Leaving::Open(Box::new(opened)), window, cx);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let message = format!("“{name}” can't be opened: {error}");
                        this.passing_problem = Some(message.into());
                        cx.notify();
                    }
                }
            }));
        }));
    }

    fn refused(
        &mut self,
        asked: Asked,
        problem: Problem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.name();
        let pending = match asked {
            Asked::SaveAs | Asked::KeepMine | Asked::KeepTheirs => self.pending.take(),
            _ => None,
        };
        let question = match (asked, problem) {
            (Asked::KeepMine | Asked::KeepTheirs, Problem::NoConflict) => return,
            (Asked::KeepMine | Asked::KeepTheirs, problem) => {
                self.conflict_problem = Some(problem);
                return;
            }
            (Asked::SaveAs, problem) => {
                let Some(Pending::SaveAs(path)) = pending else {
                    return;
                };
                save_as_question(path, &problem)
            }
            (Asked::Recover, problem) => Question {
                message: format!("The text of “{name}” can't be recovered now"),
                detail: format!("{problem}. It stays where it is until you decide."),
                answers: vec![
                    (PromptButton::ok("Try Again"), Answer::Recover),
                    decide_later(),
                ],
            },
            (Asked::Close, Problem::NoFile) => Question {
                message: "Do you want to save this draft?".into(),
                detail: "It isn't in a file yet. If you don't save it, Pliny keeps a copy in its \
                         own folder."
                    .into(),
                answers: vec![
                    (PromptButton::ok("Save…"), Answer::ChooseFile),
                    (PromptButton::new("Don't Save"), Answer::CloseWithoutSaving),
                    cancel(),
                ],
            },
            (Asked::Close, Problem::Conflict) => Question {
                message: format!("Another app changed “{name}” too"),
                detail: "Cancel to choose which text to keep. If you close without saving, Pliny \
                         keeps a copy of yours in its own folder."
                    .into(),
                answers: vec![another_file(), close_without_saving(), cancel()],
            },
            (Asked::Close, problem) => Question {
                message: format!("“{name}” can't be saved"),
                detail: format!(
                    "{problem}. If you close without saving, Pliny keeps a copy in its own folder."
                ),
                answers: vec![
                    (PromptButton::ok("Try Again"), Answer::Close),
                    another_file(),
                    close_without_saving(),
                    cancel(),
                ],
            },
            (Asked::CloseWithoutSaving, problem) => Question {
                message: "Pliny can't close the draft without losing text".into(),
                detail: format!("{problem}."),
                answers: vec![
                    (PromptButton::ok("Try Again"), Answer::CloseWithoutSaving),
                    another_file(),
                    cancel(),
                ],
            },
        };
        self.ask(question, window, cx);
    }

    fn ask(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        self.is_asking = true;
        let (buttons, answers): (Vec<_>, Vec<_>) = question.answers.into_iter().unzip();
        let answering = window.prompt(
            PromptLevel::Warning,
            &question.message,
            Some(&question.detail),
            &buttons,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let index = answering.await.ok();
            let answer = index.and_then(|index| answers.into_iter().nth(index));
            this.update_in(cx, |this, window, cx| {
                this.is_asking = false;
                this.answer(answer.unwrap_or(Answer::Cancel), window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn answer(&mut self, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        match answer {
            Answer::ChooseFile => self.choose_file(window, cx),
            Answer::SaveAs { path, can_replace } => self.save_as(path, can_replace, window, cx),
            Answer::Close => self.draft.close(),
            Answer::CloseWithoutSaving => self.draft.close_without_saving(),
            Answer::Recover => self.recover(window, cx),
            Answer::Decline => self.decline(window, cx),
            Answer::DecideLater => {
                self.offers.pop_front();
                self.offer_next(window, cx);
            }
            Answer::Cancel => self.leaving = None,
        }
        self.go_on(window, cx);
    }

    /// Asks about the next text from before a crash.
    fn offer_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(recovered) = self.offers.front() {
            let question = recovery_question(recovered, self.offers.len().saturating_sub(1));
            self.ask(question, window, cx);
        }
    }

    /// Goes on with recovered text. What else there is to recover waits for the next launch,
    /// because there's only one window.
    fn recover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recovered) = self.offers.front().cloned() else {
            return;
        };
        if self.draft.path().is_some() && self.draft.path() == recovered.path.as_deref() {
            self.draft.recover(&recovered);
            return;
        }
        self.is_asking = true;
        let id = self.next_id();
        let files = self.files.clone();
        cx.spawn_in(window, async move |this, cx| {
            let opening = cx.background_spawn({
                let path = recovered.path.clone();
                async move { path.map(|path| Draft::open(id, path, &*files)) }
            });
            let opened = opening.await;
            this.update_in(cx, |this, window, cx| {
                this.is_asking = false;
                let (opened, recovered) = match opened {
                    Some(Ok(mut opened)) => {
                        let is_same = |it: &Recovered| it.text == recovered.text;
                        let found = std::mem::take(&mut opened.recovered);
                        (opened, found.into_iter().find(is_same))
                    }
                    Some(Err(_)) | None => {
                        let now = cx.background_executor().now();
                        let opened = Opened {
                            draft: Draft::from_recovered(id, &recovered, now),
                            text: recovered.text,
                            recovered: Vec::new(),
                        };
                        (opened, None)
                    }
                };
                // Something can be typed by now.
                this.close_for(Leaving::Recover(Box::new(opened), recovered), window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn decline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recovered) = self.offers.front().cloned() else {
            return;
        };
        self.is_asking = true;
        let files = self.files.clone();
        let declining = cx.background_spawn(async move { recovered.decline(&*files) });
        cx.spawn_in(window, async move |this, cx| {
            let declined = declining.await;
            this.update_in(cx, |this, window, cx| {
                this.is_asking = false;
                if let Err(error) = declined {
                    let question = Question {
                        message: "Pliny can't keep the text as a copy now".into(),
                        detail: format!("The problem: {error}. Nothing is lost."),
                        answers: vec![
                            (PromptButton::ok("Try Again"), Answer::Decline),
                            decide_later(),
                        ],
                    };
                    this.ask(question, window, cx);
                    return;
                }
                this.offers.pop_front();
                this.offer_next(window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    /// The system quits Pliny without asking, and doesn't wait long. The recovery copy is there
    /// before this returns, and saving gets the time that's left.
    pub fn save_what_it_can(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.finish_composition(cx);
        let document = self.editor.read(cx).document().clone();
        let recorded = self.draft.record_now(&document, &*self.files);
        if let Err(error) = recorded {
            eprintln!("Pliny couldn't write a recovery copy before it quit: {error}");
        }
        let mut draft = std::mem::replace(&mut self.draft, Draft::new(self.last_id));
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
        eprintln!("Pliny's window is gone: {error:#}");
    }
}

/// The time in nanoseconds since 1970, or one more than the last id.
fn new_id(last_id: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let nanoseconds = now.ok().and_then(|it| u64::try_from(it.as_nanos()).ok());
    nanoseconds
        .unwrap_or_default()
        .max(last_id.saturating_add(1))
}

fn shade_of(appearance: WindowAppearance) -> Shade {
    match appearance {
        WindowAppearance::Light | WindowAppearance::VibrantLight => Shade::Light,
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Shade::Dark,
    }
}

/// Stays the same when the display is connected again.
pub(crate) fn display_name(display: &dyn PlatformDisplay) -> Option<String> {
    display.uuid().ok().map(|id| id.to_string())
}

/// In full screen, the place to go back to.
fn place_of(window: &Window, cx: &App) -> WindowPlace {
    let display = window
        .display(cx)
        .and_then(|display| display_name(&*display));
    let bounds = window.window_bounds().get_bounds();
    let whole = |pixels: Pixels| pixels.as_f32().round();
    WindowPlace {
        left: whole(bounds.origin.x) as i32,
        top: whole(bounds.origin.y) as i32,
        width: whole(bounds.size.width) as u32,
        height: whole(bounds.size.height) as u32,
        display: display.unwrap_or_default(),
    }
}

fn new_editor(
    text: &str,
    mode: ViewMode,
    colors: Colors,
    window: &mut Window,
    cx: &mut Context<DraftWindow>,
) -> (Entity<Editor>, [Subscription; 2]) {
    let document = Document::new([text]);
    let editor =
        cx.new(|cx| Editor::new(document, mode, Tokens::new(colors), Rc::new(|_| None), cx));
    let events = [
        cx.subscribe_in(&editor, window, DraftWindow::on_editor_event),
        cx.subscribe_in(&editor, window, DraftWindow::on_editor_problem),
    ];
    (editor, events)
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// Adds `.md` to a name without the ending of a text file. Returns whether the name is the writer's
/// own, which the panel has asked about if there's such a file.
fn with_extension(path: PathBuf) -> (PathBuf, bool) {
    let is_known = path.extension().is_some_and(|extension| {
        TEXT_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    });
    if is_known {
        return (path, true);
    }
    let mut path = path.into_os_string();
    path.push(".md");
    (path.into(), false)
}

fn another_file() -> (PromptButton, Answer) {
    let label = "Save as Another File…";
    (PromptButton::new(label), Answer::ChooseFile)
}

fn close_without_saving() -> (PromptButton, Answer) {
    let label = "Close Without Saving";
    (PromptButton::new(label), Answer::CloseWithoutSaving)
}

fn cancel() -> (PromptButton, Answer) {
    (PromptButton::cancel("Cancel"), Answer::Cancel)
}

fn decide_later() -> (PromptButton, Answer) {
    (PromptButton::cancel("Decide Later"), Answer::DecideLater)
}

fn save_as_question(path: PathBuf, problem: &Problem) -> Question {
    let name = file_name(&path);
    if *problem == Problem::File(FileError::AlreadyExists) {
        let replace = Answer::SaveAs {
            path,
            can_replace: true,
        };
        return Question {
            message: format!("There's already a file named “{name}”"),
            detail: "If you replace it, Pliny keeps a copy of it in its own folder.".into(),
            answers: vec![
                another_file(),
                (PromptButton::new("Replace"), replace),
                cancel(),
            ],
        };
    }
    let again = Answer::SaveAs {
        path,
        can_replace: false,
    };
    Question {
        message: format!("The draft can't be saved as “{name}”"),
        detail: format!("{problem}."),
        answers: vec![
            (PromptButton::ok("Try Again"), again),
            another_file(),
            cancel(),
        ],
    }
}

fn recovery_question(recovered: &Recovered, more: usize) -> Question {
    let which = recovered.path.as_deref().map(file_name);
    let message = match which {
        Some(name) => format!("Pliny closed before it could save “{name}”"),
        None => "Pliny closed before you saved a new draft".into(),
    };
    let mut detail = match &recovered.file {
        FileSince::Unchanged => "The file hasn't changed since then.".into(),
        FileSince::Changed => "The file has changed since then. If you recover your text, Pliny \
                               keeps a copy of what's in the file now."
            .into(),
        FileSince::Gone => "The file is gone since then.".into(),
        FileSince::NoFile => format!("It starts with “{}”.", beginning(&recovered.text)),
        FileSince::Unreadable(error) => format!("The file can't be read now: {error}."),
    };
    detail.push_str(" If you don't recover it, Pliny keeps it as a copy in its own folder.");
    match more {
        0 => {}
        1 => detail.push_str(" There's text of one more draft, which waits if you recover this."),
        more => detail.push_str(&format!(
            " There's text of {more} more drafts, which wait if you recover this."
        )),
    }
    Question {
        message,
        detail,
        answers: vec![
            (PromptButton::ok("Recover"), Answer::Recover),
            (PromptButton::new("Don't Recover"), Answer::Decline),
            decide_later(),
        ],
    }
}

/// The start of the first line that has text.
fn beginning(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty());
    let line = line.unwrap_or_default();
    let mut beginning: String = line.chars().take(QUOTED_CHARACTERS).collect();
    if beginning.len() < line.len() {
        beginning.push('…');
    }
    beginning
}

impl Render for DraftWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let conflict_bar = self.draft.conflict().map(|theirs| {
            bars::conflict_bar(theirs, &self.conflict_buttons, &self.tokens, cx).into_any_element()
        });
        let shows_selection_bar = self.shows_selection_bar(window, cx);
        let selection_bar = shows_selection_bar.then(|| self.selection_bar(window, cx));
        let content = div()
            .id("window")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(bars::top_row(
                self.name().into(),
                window.is_fullscreen(),
                &self.tokens,
            ))
            .child(self.toolbar(window, cx))
            .children(conflict_bar)
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
            .child(bars::bottom_row(
                self.word_count,
                self.problem(cx),
                self.saved_state(),
                window.viewport_size().width,
                &self.tokens,
            ))
            .children(selection_bar)
            .children(self.menu_backdrop(cx));
        self.with_tool_keys(content, shows_selection_bar, cx)
    }
}
