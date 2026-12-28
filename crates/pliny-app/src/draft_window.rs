use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Pixels, PlatformDisplay, PromptButton, PromptLevel,
    Render, SharedString, Styled as _, Subscription, Task, TaskExt as _, Window, WindowAppearance,
    div,
};
use pliny_core::{
    Asked, Draft, FileAccess, FileError, FileSince, Opened, Problem, Recoverable, Recovered,
    WindowPlace,
};
use pliny_doc::ViewMode;
use pliny_editor::{Editor, EditorEvent, Tokens};
use pliny_theme::{Colors, Shade};

use crate::{
    bars::{self, ConflictButtons, WindowTokens},
    mac_files::real_path,
    open_draft::{DraftEvent, OpenDraft, Pending, log},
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
    pub draft: Entity<OpenDraft>,
    draft_events: [Subscription; 2],
    _window_events: [Subscription; 5],
    conflict_buttons: ConflictButtons,
    pub tools: Tools,

    opening: Option<Task<()>>,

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
    launch_problem: Option<SharedString>,
    /// The window's title, and whether the close button shows the unsaved dot.
    pub shown_title: Option<(SharedString, bool)>,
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
        let draft = Draft::new(id);
        let draft =
            cx.new(|cx| OpenDraft::new(files.clone(), draft, "", ViewMode::Hidden, colors, cx));
        let draft_events = follow(&draft, window, cx);
        window.focus(&draft.focus_handle(cx), cx);
        let window_events = [
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.draft.update(cx, OpenDraft::check_file);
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
            draft,
            draft_events,
            _window_events: window_events,
            conflict_buttons: ConflictButtons::new(cx),
            tools: Tools::new(cx),
            opening: None,
            leaving: None,
            is_asking: false,
            panel: None,
            offers: found.drafts.into(),
            passing_problem: None,
            launch_problem: folder_problem.or(found_problem),
            shown_title: None,
        };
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
        self.editor(cx)
            .update(cx, |editor, cx| editor.set_tokens(tokens, cx));
        cx.notify();
    }

    fn remember_place(&mut self, window: &Window, cx: &mut Context<Self>) {
        let place = place_of(window, cx);
        self.settings
            .update(cx, |settings, cx| settings.window_moved(place, cx));
    }

    fn show_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft.read(cx);
        let title = (self.name(cx).into(), !draft.is_saved());
        if self.shown_title.as_ref() != Some(&title) {
            window.set_window_title(&title.0);
            window.set_window_edited(title.1);
            self.shown_title = Some(title);
        }
        let conflict = draft.conflict();
        let is_focus_gone = self.conflict_buttons.have_lost_focus(conflict, window);
        if is_focus_gone {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    pub fn editor(&self, cx: &App) -> Entity<Editor> {
        self.draft.read(cx).editor().clone()
    }

    fn name(&self, cx: &App) -> String {
        let path = self.draft.read(cx).path();
        path.map_or_else(|| UNTITLED.into(), file_name)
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
        if let Some(problem) = self.draft.read(cx).problem() {
            return Some(problem);
        }
        let settings_problem = self.settings.read(cx).problem();
        match (&self.launch_problem, settings_problem) {
            (Some(launch), Some(settings)) => Some(format!("{launch}. {settings}").into()),
            (launch, settings) => launch.as_ref().or(settings).cloned(),
        }
    }

    fn on_draft_event(
        &mut self,
        _: &Entity<OpenDraft>,
        event: &DraftEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DraftEvent::Edited(event) => {
                self.passing_problem = None;
                match event {
                    EditorEvent::CursorMoved => self.selection_moved(window, cx),
                    EditorEvent::TextChanged => self.text_changed(window, cx),
                    EditorEvent::ViewpointChanged => {}
                }
                cx.notify();
            }
            DraftEvent::SavedAs(path) => {
                self.last_folder = path.parent().map(Into::into);
                if self.leaving.is_some() {
                    self.draft.update(cx, OpenDraft::close);
                }
            }
            DraftEvent::Closed => self.leave(window, cx),
            DraftEvent::Refused {
                asked,
                problem,
                pending,
            } => self.refused(*asked, problem, pending.as_ref(), window, cx),
        }
    }

    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.draft.focus_handle(cx), cx);
    }

    pub fn is_in_editor(&self, window: &Window, cx: &App) -> bool {
        self.draft.focus_handle(cx).is_focused(window)
    }

    pub fn focus_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let is_in_editor = self.is_in_editor(window, cx);
        if is_in_editor && self.draft.read(cx).conflict().is_some() {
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
        self.is_asking
            || self.leaving.is_some()
            || self.draft.read(cx).pending().is_some()
            || self.opening.is_some()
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

    pub fn start_new(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.close_for(Leaving::New, cx);
        }
    }

    pub fn close(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.point_to_panel(cx);
        self.close_for(Leaving::Close, cx);
    }

    fn close_for(&mut self, leaving: Leaving, cx: &mut Context<Self>) {
        if self.is_asking || self.leaving.is_some() {
            return;
        }
        self.opening = None;
        self.leaving = Some(leaving);
        self.draft.update(cx, |draft, cx| {
            // A draft that's being saved as another file closes after that.
            if matches!(draft.pending(), Some(Pending::SaveAs(_))) {
                draft.finish_composition(cx);
            } else {
                draft.close(cx);
            }
        });
    }

    /// The draft is closed, so it can go.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.update(cx, OpenDraft::finish_composition) {
            self.draft.update(cx, OpenDraft::close);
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
                    self.draft
                        .update(cx, |draft, cx| draft.recover(&recovered, cx));
                    self.offers = [recovered].into();
                }
            }
        }
    }

    /// Shows another draft in place of the one that's closed.
    fn show(&mut self, draft: Draft, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.editor(cx).read(cx).viewpoint().mode();
        if let Some(path) = draft.path() {
            self.last_folder = path.parent().map(Into::into);
        }
        let (files, colors) = (self.files.clone(), self.colors(cx));
        self.draft = cx.new(|cx| OpenDraft::new(files, draft, text, mode, colors, cx));
        self.draft_events = follow(&self.draft, window, cx);
        self.focus_editor(window, cx);
        // Another app can have changed the file while the last draft was closing.
        self.draft.update(cx, OpenDraft::check_file);
        self.passing_problem = None;
        self.close_menu(window, cx);
        self.selection_moved(window, cx);
    }

    fn next_id(&mut self) -> u64 {
        self.last_id = new_id(self.last_id);
        self.last_id
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft.read(cx);
        let is_gone = draft.is_file_gone();
        match draft.path().map(Path::to_path_buf) {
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
            Some(_) => self.draft.update(cx, OpenDraft::save),
        }
    }

    pub fn save_as_another(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.choose_file(window, cx);
        }
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel_opens("save");
        let own_path = self.draft.read(cx).path();
        let own_folder = own_path.and_then(Path::parent);
        let folder = own_folder
            .or(self.last_folder.as_deref())
            .unwrap_or(&self.documents);
        let name = own_path.map_or_else(|| format!("{UNTITLED}.md"), file_name);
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
            this.update_in(cx, |this, _, cx| {
                this.panel_closed(cx);
                match chosen {
                    Ok(Some((path, can_replace))) => {
                        this.save_as(path, can_replace, cx);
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

    fn save_as(&mut self, path: PathBuf, can_replace: bool, cx: &mut Context<Self>) {
        self.draft
            .update(cx, |draft, cx| draft.save_as(path, can_replace, cx));
    }

    pub fn keep_mine(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.draft.update(cx, OpenDraft::keep_mine);
        }
    }

    pub fn keep_theirs(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy(cx) {
            self.draft.update(cx, OpenDraft::keep_theirs);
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
        let own_path = self.draft.read(cx).path().map(Path::to_path_buf);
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
            log(this.update_in(cx, |this, _, cx| {
                this.opening = None;
                match opened {
                    Ok(Some(opened)) => {
                        this.close_for(Leaving::Open(Box::new(opened)), cx);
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
        problem: &Problem,
        pending: Option<&Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.name(cx);
        let question = match (asked, problem) {
            (Asked::KeepMine | Asked::KeepTheirs, _) => return,
            (Asked::SaveAs, problem) => {
                let Some(Pending::SaveAs(path)) = pending else {
                    return;
                };
                save_as_question(path.clone(), problem)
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
            Answer::SaveAs { path, can_replace } => self.save_as(path, can_replace, cx),
            Answer::Close => self.draft.update(cx, OpenDraft::close),
            Answer::CloseWithoutSaving => self.draft.update(cx, OpenDraft::close_without_saving),
            Answer::Recover => self.recover(window, cx),
            Answer::Decline => self.decline(window, cx),
            Answer::DecideLater => {
                self.offers.pop_front();
                self.offer_next(window, cx);
            }
            Answer::Cancel => self.leaving = None,
        }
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
        let path = self.draft.read(cx).path();
        if path.is_some() && path == recovered.path.as_deref() {
            self.draft
                .update(cx, |draft, cx| draft.recover(&recovered, cx));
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
            this.update_in(cx, |this, _, cx| {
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
                this.close_for(Leaving::Recover(Box::new(opened), recovered), cx);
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
        self.draft.update(cx, OpenDraft::record_now);
        self.draft.update(cx, OpenDraft::save_and_go)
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

fn follow(
    draft: &Entity<OpenDraft>,
    window: &mut Window,
    cx: &mut Context<DraftWindow>,
) -> [Subscription; 2] {
    [
        cx.subscribe_in(draft, window, DraftWindow::on_draft_event),
        cx.observe_in(draft, window, |this, _, window, cx| {
            this.show_state(window, cx);
        }),
    ]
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
        let draft = self.draft.clone();
        let conflict_bar = draft.read(cx).conflict().cloned().map(|theirs| {
            bars::conflict_bar(&theirs, &self.conflict_buttons, &self.tokens, cx).into_any_element()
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
                self.name(cx).into(),
                window.is_fullscreen(),
                &self.tokens,
            ))
            .child(self.toolbar(window, cx))
            .children(conflict_bar)
            .child(div().flex_1().min_h_0().child(self.editor(cx)))
            .child(bars::bottom_row(
                draft.read(cx).word_count(),
                self.problem(cx),
                draft.read(cx).saved_state(),
                window.viewport_size().width,
                &self.tokens,
            ))
            .children(selection_bar)
            .children(self.menu_backdrop(cx));
        self.with_tool_keys(content, shows_selection_bar, cx)
    }
}
