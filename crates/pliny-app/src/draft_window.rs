use std::{
    collections::{HashSet, VecDeque},
    mem,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::{FutureExt as _, future::join_all};
use gpui::{
    App, AppContext as _, AsyncWindowContext, ClickEvent, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _,
    PathPromptOptions, Pixels, PlatformDisplay, PromptButton, PromptLevel, Render, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, Task,
    TaskExt as _, WeakEntity, Window, WindowAppearance, deferred, div, prelude::FluentBuilder as _,
};
use pliny_core::{
    Asked, Draft, FileAccess, FileError, FileSince, LastTab, LastTabs, MARKDOWN_ENDINGS, Opened,
    Problem, ProjectSettings, Recovered, Renamed, Settings, WindowPlace, find_project_settings,
    moved_path,
};
use pliny_doc::{Substitutions, ViewMode};
use pliny_editor::{Editor, EditorEvent, Paste, PasteAndMatchStyle, SwitchView, Tokens};
use pliny_theme::Shade;

use crate::{
    bars::{self, ConflictButtons, WindowTokens},
    clipboard::Clipboard,
    controls::{Icon, IconButton, MENU_PRIORITY, backdrop, shortcut},
    find_bar::FindBar,
    focus_mode::{self, FocusMode},
    launch::ShowOrHideSidebar,
    link_field::LinkField,
    mac_files::{real_path, unlinked},
    open_draft::{CloseState, DraftEvent, OpenDraft, Pending, Working, log},
    planets::Horizon,
    settings::{OpenSettings, SavingTabs, TabMemory},
    sidebar::{CurrentDraft, Moved, OpenDrafts, RenameRequest, Sidebar, SidebarEvent},
    spelling::Spelling,
    substitutions::SystemSubstitutions,
    tab_row::{TabRow, draft_title},
    toolbar::{Tools, step},
    view_options::{Options, ViewOptions},
};

pub(crate) const UNTITLED: &str = "Untitled";

/// Endings of text files besides markdown. Any other one can be part of a title, such as "Why I left
/// Next.js".
const PLAIN_ENDINGS: [&str; 2] = ["txt", "text"];

/// How much of a new draft tells the writer which one it was.
const QUOTED_CHARACTERS: usize = 60;

/// How long a change to the tabs, or to a place in a draft, can wait before it's saved for the next
/// time.
const REMEMBER_PAUSE: Duration = Duration::from_secs(2);

/// The window with its open drafts. Each draft looks after its own text and file. The window has
/// the tabs, asks the writer what a draft can't decide, and draws what's around the text.
pub(crate) struct DraftWindow {
    files: Arc<dyn FileAccess>,
    system: System,
    /// What the system puts in place of some keys typed in prose, as of the last time the window
    /// became active. They're changed in System Settings, which is another app, so that's when
    /// most changes arrive. Replacements that sync from another device can come in between.
    substitutions: Arc<Substitutions>,
    /// Whether they're read once the next frame is drawn.
    is_reading_substitutions: bool,
    /// What drafts get in a project that turns substitutions off.
    no_substitutions: Arc<Substitutions>,
    /// The folders in the sidebar whose settings are read. Each is a project.
    projects: Vec<Project>,
    reading_projects: Option<Task<()>>,
    documents: PathBuf,
    last_folder: Option<PathBuf>,
    last_id: u64,
    pub settings: Entity<OpenSettings>,
    /// How the system shows the window. It's the chosen appearance, unless that's to match the
    /// system.
    shade: Shade,
    pub tokens: WindowTokens,
    editor_tokens: Tokens,
    /// From left to right. There's always at least one.
    pub tabs: Vec<Tab>,
    /// The draft that shows. It's in one of the tabs.
    pub draft: Entity<OpenDraft>,
    pub tab_row: TabRow,
    pub sidebar: Entity<Sidebar>,
    /// Below the sidebar.
    pub horizon: Entity<Horizon>,
    /// Whether the sidebar lies over the text in a window that's too narrow for both. It goes away
    /// once the text has the focus.
    is_sidebar_over: bool,
    _window_events: [Subscription; 8],
    _sidebar_events: [Subscription; 2],
    conflict_buttons: ConflictButtons,
    pub tools: Tools,
    pub view_options: ViewOptions,
    pub focus_mode: FocusMode,
    pub find: FindBar,
    pub link: LinkField,

    openings: Vec<Opening>,
    /// A draft or folder that's getting another name from the sidebar.
    renaming: Option<Renaming>,
    /// The number of the last tab that showed when Pliny closed, until some tab shows again.
    last_shown: Option<usize>,
    tab_memory: Entity<TabMemory>,
    remembering: Option<Task<()>>,

    /// While there's one, at least one of its drafts is `CloseState::Asked`. That draft's next event
    /// goes on with it, and so does the writer's answer to a question.
    closing: Option<Closing>,
    /// Whether a question or a file panel is open.
    is_asking: bool,
    panel: Option<Panel>,
    /// The ones that wait until nothing else is asked.
    questions: VecDeque<Question>,
    /// Text from before a crash that the writer still has to be asked about.
    offers: VecDeque<Recovered>,
    /// The ids of recovered text that the writer was asked about. The files of the text can still
    /// be there when a draft opens.
    offered: HashSet<u64>,

    /// Goes away with the next edit or move.
    passing_problem: Option<SharedString>,
    launch_problem: Option<SharedString>,
    /// The window's title, and whether the close button shows the unsaved dot.
    pub shown_title: Option<(SharedString, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SidebarPlace {
    Hidden,
    Beside,
    /// Over the text, in a window that's too narrow for both.
    Over,
}

/// A folder in the sidebar with what Pliny remembers for it.
struct Project {
    /// Without links, as the paths of open drafts are.
    folder: PathBuf,
    settings: ProjectSettings,
}

/// An open file panel. The writer can go back to the text without answering it.
struct Panel {
    name: &'static str,
    /// Whether a command was refused because of it.
    is_in_the_way: bool,
}

pub(crate) struct Tab {
    pub draft: Entity<OpenDraft>,
    /// Tells new drafts apart, from 1 on.
    pub number: usize,
    /// Where it was among the last tabs, if it's from there.
    last: Option<usize>,
    _events: [Subscription; 3],
}

/// A file that's being read on another thread, to open it in a tab.
struct Opening {
    id: u64,
    path: PathBuf,
    /// Where it was among the last tabs, if it's from there.
    last: Option<(usize, LastTab)>,
    /// Text from before a crash that goes in the draft.
    recovered: Option<Recovered>,
    /// Whether its tab shows once it's open.
    shows: bool,
    _reading: Task<()>,
}

enum Found {
    Opened(Box<Opened>),
    InTab(Entity<OpenDraft>),
}

/// A rename that the sidebar asked for and has no answer to yet.
struct Renaming {
    request: RenameRequest,
    stage: RenameStage,
    /// What was to be opened in the renamed folder while its name changed.
    waiting_to_open: Vec<ToOpen>,
    _task: Task<()>,
}

/// What `DraftWindow::start_opening` was asked for.
struct ToOpen {
    path: PathBuf,
    last: Option<(usize, LastTab)>,
    recovered: Option<Recovered>,
}

enum RenameStage {
    /// Finding the path without links, which the drafts in tabs have.
    Resolving,
    /// Until no draft at that path, or in it, reads or writes its file. `unlinked` is nothing if
    /// the path leads to a link, and then no draft is in it.
    Waiting { unlinked: Option<PathBuf> },
    /// The drafts wait until the name has changed.
    Running { unlinked: Option<PathBuf> },
}

impl Renaming {
    /// Whether a path is the one that gets another name, or in it.
    fn has(&self, path: &Path) -> bool {
        let (RenameStage::Waiting { unlinked } | RenameStage::Running { unlinked }) = &self.stage
        else {
            return path.starts_with(&self.request.from);
        };
        let unlinked = unlinked.as_deref();
        path.starts_with(&self.request.from) || unlinked.is_some_and(|it| path.starts_with(it))
    }

    fn is_running(&self) -> bool {
        matches!(self.stage, RenameStage::Running { .. })
    }
}

/// What a rename did, and the result of the work that each draft in it waited with.
type RenameDone = Arc<(
    Result<Renamed, FileError>,
    Vec<Arc<Mutex<Option<pliny_core::Finished>>>>,
)>;

/// What closes once every draft in it is closed.
#[derive(Clone)]
enum Closing {
    Tab(Entity<OpenDraft>),
    /// Pliny quits once its window is gone.
    Window,
}

struct Question {
    /// The draft it's about, whose tab shows with it.
    draft: Option<Entity<OpenDraft>>,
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
    Recover(Box<Recovered>),
    Decline(Box<Recovered>),
    DecideLater(u64),
    Cancel,
}

/// What the app takes from the system it runs on.
#[derive(Clone)]
pub(crate) struct System {
    pub clipboard: Rc<dyn Clipboard>,
    pub spelling: Rc<dyn Spelling>,
    pub substitutions: Rc<dyn SystemSubstitutions>,
}

pub(crate) struct Start {
    pub system: System,
    pub recovered: Vec<Recovered>,
    pub last_tabs: LastTabs,
    pub problem: Option<String>,
}

impl DraftWindow {
    pub fn new(
        files: Arc<dyn FileAccess>,
        documents: PathBuf,
        start: Start,
        settings: Entity<OpenSettings>,
        tab_memory: Entity<TabMemory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let id = new_id(0);
        let shade = shade_of(window.appearance());
        let (tokens, editor_tokens) = tokens(settings.read(cx).get(), shade);
        let mode = settings.read(cx).get().mode;
        let draft = Draft::new(id);
        let spelling = start.system.spelling.clone();
        let draft = cx.new(|cx| {
            let (files, tokens) = (files.clone(), editor_tokens.clone());
            OpenDraft::new(files, spelling.clone(), draft, "", mode, tokens, cx)
        });
        let events = follow(&draft, window, cx);
        window.focus(&draft.focus_handle(cx), cx);
        let this = cx.weak_entity();
        let window_events = [
            cx.intercept_keystrokes({
                let this = this.clone();
                move |_, _, cx| log(this.update(cx, |this, _| this.focus_mode.key_pressed()))
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.turn_or_rest(window, cx);
                if window.is_window_active() {
                    this.read_substitutions_after_frame(window, cx);
                    for draft in this.drafts() {
                        draft.update(cx, OpenDraft::check_file);
                    }
                    this.sidebar.update(cx, Sidebar::look);
                }
            }),
            window.observe_window_visibility({
                let this = this.clone();
                move |_, window, cx| {
                    log(this.update(cx, |this, cx| this.turn_or_rest(window, cx)));
                }
            }),
            cx.on_app_quit(|this, cx| this.save_what_it_can(cx)),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.appearance_changed(window.appearance(), cx);
            }),
            cx.observe(&settings, |this, _, cx| this.show_settings(cx)),
            cx.observe(&tab_memory, |_, _, cx| cx.notify()),
            cx.observe_window_bounds(window, |this, window, cx| {
                this.remember_place(window, cx);
                this.close_menu(window, cx);
                this.sidebar_place_changed(window, cx);
                if let Some(index) = this.index_of(&this.draft) {
                    this.tab_row.scroll_to(index);
                }
            }),
        ];
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.close(window, cx)).is_err()
        });
        let open = OpenDrafts {
            words: Vec::new(),
            current: current_draft(&draft, 1, cx),
        };
        let folders = settings.read(cx).get().folders.clone();
        let sidebar = cx.new(|cx| Sidebar::new(files.clone(), folders, open, tokens.clone(), cx));
        let horizon = cx.new(|_| Horizon::new(tokens.clone()));
        let sidebar_events = [
            cx.subscribe_in(&sidebar, window, Self::on_sidebar_event),
            cx.observe_in(&sidebar, window, |_, sidebar, window, cx| {
                sidebar.update(cx, |sidebar, cx| {
                    if sidebar.has_lost_focus(window) {
                        sidebar.focus(window, cx);
                    }
                });
            }),
        ];
        let find = FindBar::new(&tokens, window, cx);
        let link = LinkField::new(&tokens, cx);
        let mut this = Self {
            files,
            system: start.system,
            substitutions: Arc::default(),
            is_reading_substitutions: false,
            no_substitutions: Arc::default(),
            projects: Vec::new(),
            reading_projects: None,
            documents,
            last_folder: None,
            last_id: id,
            settings,
            shade,
            tokens,
            editor_tokens,
            tabs: vec![Tab {
                draft: draft.clone(),
                number: 1,
                last: None,
                _events: events,
            }],
            draft,
            tab_row: TabRow::default(),
            sidebar,
            horizon,
            is_sidebar_over: false,
            _window_events: window_events,
            _sidebar_events: sidebar_events,
            conflict_buttons: ConflictButtons::new(cx),
            tools: Tools::new(cx),
            view_options: ViewOptions::new(cx),
            focus_mode: FocusMode::new(),
            find,
            link,
            openings: Vec::new(),
            renaming: None,
            last_shown: Some(start.last_tabs.active),
            tab_memory,
            remembering: None,
            closing: None,
            is_asking: false,
            panel: None,
            questions: VecDeque::new(),
            offers: start.recovered.into(),
            offered: HashSet::new(),
            passing_problem: None,
            launch_problem: start.problem.map(Into::into),
            shown_title: None,
        };
        for (index, tab) in start.last_tabs.tabs.into_iter().enumerate() {
            let path = tab.path.clone();
            this.start_opening(path, Some((index, tab)), None, window, cx);
        }
        this.read_projects(cx);
        this.read_substitutions_after_frame(window, cx);
        this.show_state(window, cx);
        this.ask_next(window, cx);
        this
    }

    /// Reading them can take as long as a frame the first time, so it waits until one is drawn.
    fn read_substitutions_after_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if mem::replace(&mut self.is_reading_substitutions, true) {
            return;
        }
        let this = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            log(this.update(cx, |this, cx| this.read_substitutions(cx)));
        });
    }

    fn read_substitutions(&mut self, cx: &mut Context<Self>) {
        self.is_reading_substitutions = false;
        let read = self.system.substitutions.read();
        if *self.substitutions != read {
            self.substitutions = Arc::new(read);
            self.give_substitutions(cx);
        }
    }

    /// Reads the settings of every folder in the sidebar, each on another thread.
    fn read_projects(&mut self, cx: &mut Context<Self>) {
        let folders = self.settings.read(cx).get().folders.clone();
        if folders.is_empty() {
            self.projects = Vec::new();
            self.reading_projects = None;
            self.give_substitutions(cx);
            return;
        }
        let reading = folders.into_iter().map(|folder| {
            cx.background_spawn({
                let files = self.files.clone();
                async move {
                    let (settings, problem) = find_project_settings(&*files, &folder);
                    let name = file_name(&folder);
                    let folder = real_path(&folder).unwrap_or(folder);
                    (Project { folder, settings }, problem.map(|it| (name, it)))
                }
            })
        });
        let reading: Vec<_> = reading.collect();
        self.reading_projects = Some(cx.spawn(async move |this, cx| {
            let mut projects = Vec::new();
            let mut first_problem = None;
            for reading in reading {
                let (project, problem) = reading.await;
                projects.push(project);
                first_problem = first_problem.or(problem);
            }
            log(this.update(cx, |this, cx| {
                if let Some((name, problem)) = first_problem {
                    let message = format!("The settings of “{name}” can't be read: {problem}");
                    this.passing_problem = Some(message.into());
                }
                this.projects = projects;
                this.reading_projects = None;
                this.give_substitutions(cx);
                cx.notify();
            }));
        }));
    }

    /// The project of a draft, which is the folder in the sidebar that it's in.
    fn project_of(&self, draft: &Path) -> Option<&Project> {
        let mut projects = self.projects.iter();
        projects.find(|project| draft.starts_with(&project.folder))
    }

    /// Gives each draft what the system puts in place of some keys, unless the draft is in a
    /// project that turns that off.
    fn give_substitutions(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let draft = tab.draft.read(cx);
            let project = draft.path().and_then(|path| self.project_of(path));
            let is_off = project.is_some_and(|project| !project.settings.substitutes_text);
            let wanted = if is_off {
                &self.no_substitutions
            } else {
                &self.substitutions
            };
            let editor = draft.editor().clone();
            if !Arc::ptr_eq(editor.read(cx).viewpoint().substitutions(), wanted) {
                let wanted = wanted.clone();
                editor.update(cx, |editor, _| editor.set_substitutions(wanted));
            }
        }
    }

    pub fn appearance_changed(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        self.shade = shade_of(appearance);
        self.show_settings(cx);
    }

    fn show_settings(&mut self, cx: &mut Context<Self>) {
        let (tokens, editor_tokens) = tokens(self.settings.read(cx).get(), self.shade);
        if self.tokens != tokens {
            self.tokens = tokens;
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_tokens(self.tokens.clone(), cx)
            });
            self.horizon.update(cx, |horizon, cx| {
                horizon.set_tokens(self.tokens.clone(), cx)
            });
            self.find.set_tokens(&self.tokens, cx);
            self.link.set_tokens(&self.tokens, cx);
        }
        if self.editor_tokens != editor_tokens {
            self.editor_tokens = editor_tokens;
            for draft in self.drafts() {
                let editor = draft.read(cx).editor().clone();
                editor.update(cx, |editor, cx| {
                    editor.set_tokens(self.editor_tokens.clone(), cx);
                });
            }
        }
        cx.notify();
    }

    /// Hides or fades the markdown symbols of the draft that shows, and of every new tab from now
    /// on.
    pub fn set_symbols(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.settings.update(cx, |settings, cx| {
            settings.change(|settings| settings.mode = mode, cx);
        });
        let editor = self.editor(cx);
        if editor.read(cx).viewpoint().mode() != mode {
            self.view_options.is_changing_symbols = true;
            editor.update(cx, |editor, cx| editor.set_mode(mode, cx));
        }
    }

    /// Pastes in the draft, with the formatting that another app copied if `keeps_formatting`.
    /// A field such as the find bar's pastes for itself.
    fn paste(&mut self, keeps_formatting: bool, window: &Window, cx: &mut Context<Self>) {
        if !self.is_in_editor(window, cx) {
            return;
        }
        cx.stop_propagation();
        let plain_text = cx.read_from_clipboard().and_then(|item| item.text());
        let plain_text = plain_text.unwrap_or_default();
        let formatted = keeps_formatting
            .then(|| self.system.clipboard.formatted(&plain_text))
            .flatten();
        if plain_text.is_empty() && formatted.is_none() {
            return;
        }
        self.draft
            .update(cx, |draft, cx| draft.paste(plain_text, formatted, cx));
    }

    fn switch_symbols(&mut self, _: &SwitchView, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let mode = match self.editor(cx).read(cx).viewpoint().mode() {
            ViewMode::Hidden => ViewMode::Faded,
            ViewMode::Faded => ViewMode::Hidden,
        };
        self.set_symbols(mode, cx);
    }

    fn remember_place(&mut self, window: &Window, cx: &mut Context<Self>) {
        let place = place_of(window, cx);
        self.settings
            .update(cx, |settings, cx| settings.window_moved(place, cx));
    }

    fn show_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_unsaved = self.tabs.iter().any(|tab| !tab.draft.read(cx).is_saved());
        let title = (self.name(&self.draft, cx).into(), has_unsaved);
        if self.shown_title.as_ref() != Some(&title) {
            window.set_window_title(&title.0);
            window.set_window_edited(title.1);
            self.shown_title = Some(title);
        }
        let open = self.open_drafts(cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.show_drafts(open, cx));
        self.give_substitutions(cx);
        let conflict = self.draft.read(cx).conflict();
        let is_focus_gone = self.conflict_buttons.have_lost_focus(conflict, window);
        if is_focus_gone {
            self.focus_editor(window, cx);
        }
        if !self.offers.is_empty() {
            self.ask_next(window, cx);
        }
        cx.notify();
    }

    fn open_drafts(&self, cx: &App) -> OpenDrafts {
        let words = self.tabs.iter().filter_map(|tab| {
            let draft = tab.draft.read(cx);
            Some((draft.path()?.to_path_buf(), draft.word_count()?.all))
        });
        let index = self.index_of(&self.draft);
        let tab = index.and_then(|index| self.tabs.get(index));
        OpenDrafts {
            words: words.collect(),
            current: current_draft(&self.draft, tab.map_or(1, |tab| tab.number), cx),
        }
    }

    /// The open drafts, in the order of their tabs.
    pub fn drafts(&self) -> Vec<Entity<OpenDraft>> {
        self.tabs.iter().map(|tab| tab.draft.clone()).collect()
    }

    pub fn editor(&self, cx: &App) -> Entity<Editor> {
        self.draft.read(cx).editor().clone()
    }

    fn index_of(&self, draft: &Entity<OpenDraft>) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.draft == *draft)
    }

    fn name(&self, draft: &Entity<OpenDraft>, cx: &App) -> String {
        if let Some(path) = draft.read(cx).path() {
            return file_name(path);
        }
        let index = self.index_of(draft).and_then(|index| self.tabs.get(index));
        untitled(index.map_or(1, |tab| tab.number))
    }

    /// Every file that a draft has, or is being saved as.
    fn draft_files(&self, cx: &App) -> Vec<(Entity<OpenDraft>, PathBuf)> {
        let mut files = Vec::new();
        for tab in &self.tabs {
            let draft = tab.draft.read(cx);
            let paths = draft.path().into_iter().chain(draft.next_path());
            files.extend(paths.map(|path| (tab.draft.clone(), path.to_path_buf())));
        }
        files
    }

    /// The draft whose path is spelled exactly like this. Another one can still have the file, which
    /// `draft_with` finds out.
    fn draft_at(&self, path: &Path, cx: &App) -> Option<Entity<OpenDraft>> {
        let files = self.draft_files(cx);
        let found = files.into_iter().find(|(_, file)| file == path);
        found.map(|(draft, _)| draft)
    }

    /// The draft that has a file, or is being saved as that file. It asks the disk on another
    /// thread, and is right until the next `await`.
    async fn draft_with(
        this: &WeakEntity<Self>,
        path: &Path,
        other_than: Option<&Entity<OpenDraft>>,
        cx: &mut AsyncWindowContext,
    ) -> anyhow::Result<Option<Entity<OpenDraft>>> {
        let mut drafts = this.read_with(cx, |this, cx| this.draft_files(cx))?;
        loop {
            let others = drafts.iter().filter(|(draft, _)| Some(draft) != other_than);
            let others: Vec<_> = others.cloned().collect();
            let paths: Vec<_> = others.iter().map(|(_, path)| path.clone()).collect();
            let files = this.read_with(cx, |this, _| this.files.clone())?;
            let path = path.to_path_buf();
            let finding = cx.background_spawn(async move {
                let mut paths = paths.iter();
                paths.position(|other| files.is_same_draft(&path, other))
            });
            let found = finding.await;
            let drafts_now = this.read_with(cx, |this, cx| this.draft_files(cx))?;
            if drafts_now == drafts {
                let found = found.and_then(|index| others.into_iter().nth(index));
                return Ok(found.map(|(draft, _)| draft));
            }
            drafts = drafts_now;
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

    /// In focus mode, this has the problems of the other drafts too, because their tabs are hidden.
    pub fn shown_problem(&self, cx: &App) -> Option<SharedString> {
        let problem = self.problem(cx);
        if !self.focus_mode.is_on() {
            return problem;
        }
        let others = self.tabs.iter().filter(|tab| tab.draft != self.draft);
        let others = others.filter_map(|tab| {
            let draft = tab.draft.read(cx);
            let conflict = draft.conflict().map(|_| bars::CONFLICT.into());
            let problem = draft.lasting_problem().or(conflict)?;
            Some(format!("“{}”: {problem}", self.name(&tab.draft, cx)).into())
        });
        let problems: Vec<SharedString> = problem.into_iter().chain(others).collect();
        (!problems.is_empty()).then(|| problems.join(". ").into())
    }

    fn own_problem(&self, cx: &App) -> Option<SharedString> {
        if let Some(problem) = &self.passing_problem {
            return Some(problem.clone());
        }
        if let Some(problem) = self.draft.read(cx).problem() {
            return Some(problem);
        }
        let settings_problem = self.settings.read(cx).problem();
        let settings_problem = settings_problem.or(self.tab_memory.read(cx).problem());
        match (&self.launch_problem, settings_problem) {
            (Some(launch), Some(settings)) => Some(format!("{launch}. {settings}").into()),
            (launch, settings) => launch.as_ref().or(settings).cloned(),
        }
    }

    fn on_draft_event(
        &mut self,
        draft: &Entity<OpenDraft>,
        event: &DraftEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DraftEvent::Edited(event) => {
                if *draft != self.draft {
                    return;
                }
                self.passing_problem = None;
                let is_changing_symbols = mem::take(&mut self.view_options.is_changing_symbols);
                match event {
                    EditorEvent::CursorMoved if is_changing_symbols => {}
                    EditorEvent::CursorMoved => self.selection_moved(window, cx),
                    EditorEvent::TextChanged => {
                        self.text_changed(window, cx);
                        self.text_typed(window, cx);
                    }
                    EditorEvent::ViewpointChanged => {}
                }
                cx.notify();
            }
            DraftEvent::SavedAs(path) => {
                self.last_folder = path.parent().map(Into::into);
                self.sidebar.update(cx, Sidebar::look);
                self.remember_soon(cx);
            }
            DraftEvent::Closed => self.go_on_closing(window, cx),
            DraftEvent::Refused {
                asked,
                problem,
                pending,
            } => self.refused(draft, *asked, problem, pending.as_ref(), window, cx),
        }
    }

    /// Puts away a sidebar that lies over the text.
    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_sidebar_over {
            self.is_sidebar_over = false;
            cx.notify();
        }
        window.focus(&self.draft.focus_handle(cx), cx);
    }

    pub fn is_in_editor(&self, window: &Window, cx: &App) -> bool {
        self.draft.focus_handle(cx).is_focused(window)
    }

    pub fn focus_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.show_tools(window, cx);
        let place = self.sidebar_place(window, cx);
        let is_in_editor = self.is_in_editor(window, cx);
        let is_in_toolbar = self.is_in_toolbar(window);
        let is_in_sidebar = self.sidebar.read(cx).has_focus(window, cx);
        if is_in_editor && self.draft.read(cx).conflict().is_some() {
            window.focus(&self.conflict_buttons.keep_mine, cx);
        } else if is_in_editor || self.conflict_buttons.have_focus(window) {
            self.focus_toolbar(window, cx);
        } else if is_in_toolbar && place != SidebarPlace::Hidden {
            self.focus_sidebar(window, cx);
        } else if is_in_toolbar || is_in_sidebar && place == SidebarPlace::Beside {
            self.focus_view_button(window, cx);
        } else {
            self.focus_editor(window, cx);
        }
    }

    fn has_space_for_sidebar(&self, window: &Window) -> bool {
        let draft_width = window.viewport_size().width - self.tokens.sidebar_width;
        draft_width >= self.tokens.draft_least_width
    }

    pub fn sidebar_place(&self, window: &Window, cx: &App) -> SidebarPlace {
        if self.focus_mode.is_on() {
            return SidebarPlace::Hidden;
        }
        if !self.has_space_for_sidebar(window) {
            return if self.is_sidebar_over {
                SidebarPlace::Over
            } else {
                SidebarPlace::Hidden
            };
        }
        if self.settings.read(cx).get().is_sidebar_hidden {
            SidebarPlace::Hidden
        } else {
            SidebarPlace::Beside
        }
    }

    /// The width of everything beside the sidebar.
    pub fn draft_width(&self, window: &Window, cx: &App) -> Pixels {
        let width = window.viewport_size().width;
        match self.sidebar_place(window, cx) {
            SidebarPlace::Beside => width - self.tokens.sidebar_width,
            SidebarPlace::Hidden | SidebarPlace::Over => width,
        }
    }

    fn focus_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.focus(window, cx));
    }

    /// In a window that's too narrow, this doesn't change the setting. In focus mode, it shows the
    /// sidebar and brings everything else back too.
    pub fn show_or_hide_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.focus_mode.is_on() {
            self.leave_focus_mode(cx);
            if self.sidebar_place(window, cx) == SidebarPlace::Beside {
                return;
            }
        }
        if self.has_space_for_sidebar(window) {
            self.settings.update(cx, |settings, cx| {
                settings.change(
                    |settings| settings.is_sidebar_hidden = !settings.is_sidebar_hidden,
                    cx,
                );
            });
            self.sidebar_place_changed(window, cx);
        } else if self.is_sidebar_over {
            self.focus_editor(window, cx);
        } else {
            self.is_sidebar_over = true;
            self.focus_sidebar(window, cx);
            cx.notify();
        }
    }

    /// Nothing that's hidden keeps the focus.
    fn sidebar_place_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_space_for_sidebar(window) {
            self.is_sidebar_over = false;
        }
        let is_hidden = self.sidebar_place(window, cx) == SidebarPlace::Hidden;
        if is_hidden && self.sidebar.read(cx).has_focus(window, cx) {
            self.focus_editor(window, cx);
        }
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Open(path) => {
                if !self.is_busy(cx) {
                    self.open(path.clone(), window, cx);
                }
            }
            SidebarEvent::GoToPart { draft, part } => {
                if self.draft.entity_id() == *draft {
                    let page_margin = self.tokens.page_margin;
                    self.draft
                        .update(cx, |draft, cx| draft.go_to_part(*part, page_margin, cx));
                    self.focus_editor(window, cx);
                }
            }
            SidebarEvent::ChoosePlanet(event) => {
                self.open_options(Options::Planet, event, window, cx);
            }
            SidebarEvent::NewDraft => self.start_new(window, cx),
            SidebarEvent::ChooseFolder => self.choose_folder(window, cx),
            SidebarEvent::FoldersChanged => self.folders_changed(cx),
            SidebarEvent::Rename(request) => self.rename(request, window, cx),
            SidebarEvent::Problem(problem) => {
                self.passing_problem = Some(problem.clone());
                cx.notify();
            }
            SidebarEvent::ShowCurrent | SidebarEvent::Leave => self.focus_editor(window, cx),
        }
    }

    /// Whether the writer has to answer something first, or Pliny has to finish something. A
    /// question covers the window, but a panel can be behind it, so the bottom line names that.
    fn is_busy(&mut self, cx: &mut Context<Self>) -> bool {
        self.point_to_panel(cx);
        self.is_asking || self.closing.is_some()
    }

    /// The same for something that only the draft that shows has to be ready for.
    fn is_draft_busy(&mut self, cx: &mut Context<Self>) -> bool {
        self.is_busy(cx) || self.draft.read(cx).has_pending()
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
        if self.is_busy(cx) {
            return;
        }
        let draft = self.add_empty(window, cx);
        self.show(&draft, window, cx);
    }

    fn add_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<OpenDraft> {
        let draft = Draft::new(self.next_id());
        self.add(draft, "", None, window, cx)
    }

    /// Closes the window. The tabs come back the next time.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_closing(Closing::Window, window, cx);
    }

    /// Closes the tab that shows. An empty draft takes the place of the only one.
    pub fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft.clone();
        self.close_draft(draft, window, cx);
    }

    pub fn close_draft(
        &mut self,
        draft: Entity<OpenDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_closing(Closing::Tab(draft), window, cx);
    }

    fn start_closing(&mut self, closing: Closing, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(cx) {
            return;
        }
        if let Closing::Tab(draft) = &closing
            && self.tabs.len() == 1
            && draft.read(cx).is_untouched(cx)
        {
            self.focus_editor(window, cx);
            return;
        }
        self.closing = Some(closing);
        self.go_on_closing(window, cx);
    }

    /// Closes once every draft can go at the same moment, and asks the ones that can't yet. That
    /// includes a draft that changed after its answer, or whose tab was just added. They all stay
    /// until then, so that Cancel can go back to every one of them.
    fn go_on_closing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(closing) = self.closing.clone() else {
            return;
        };
        let drafts = match &closing {
            Closing::Tab(draft) => vec![draft.clone()],
            Closing::Window => self.drafts(),
        };
        let mut are_closed = true;
        for draft in &drafts {
            draft.update(cx, |draft, cx| {
                draft.finish_composition(cx);
                if draft.close_state() == CloseState::Open {
                    draft.close(cx);
                }
                are_closed &= draft.close_state() == CloseState::Closed;
            });
        }
        if !are_closed {
            return;
        }
        self.closing = None;
        match closing {
            Closing::Tab(draft) => self.remove(&draft, window, cx),
            Closing::Window => {
                self.remember(cx);
                window.remove_window();
            }
        }
    }

    fn cancel_closing(&mut self, cx: &mut Context<Self>) {
        if self.closing.take().is_none() {
            return;
        }
        for draft in self.drafts() {
            draft.update(cx, OpenDraft::stay_open);
        }
        self.questions
            .retain(|question| !question.answers.iter().any(|(_, it)| it.is_for_closing()));
    }

    /// Takes a closed draft out of the window.
    fn remove(&mut self, draft: &Entity<OpenDraft>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(draft) else {
            return;
        };
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.add_empty(window, cx);
        }
        let beside = self.tabs.get(index).or(self.tabs.last());
        if *draft == self.draft
            && let Some(beside) = beside.map(|tab| tab.draft.clone())
        {
            self.show(&beside, window, cx);
        }
        self.show_state(window, cx);
        self.sidebar.update(cx, Sidebar::look);
        self.remember_soon(cx);
        self.go_on_renaming(window, cx);
    }

    /// Adds a tab, which doesn't show yet. One of the last tabs goes where it was, and any other
    /// one to the end.
    fn add(
        &mut self,
        draft: Draft,
        text: &str,
        last: Option<(usize, LastTab)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<OpenDraft> {
        let index = match &last {
            Some((last, _)) => self.place_among_last(*last),
            None => self.tabs.len(),
        };
        let mode = last.as_ref().map(|(_, tab)| tab.mode);
        let mode = mode.unwrap_or(self.settings.read(cx).get().mode);
        let place = last.as_ref().map(|(_, tab)| tab.place);
        let (files, tokens) = (self.files.clone(), self.editor_tokens.clone());
        let spelling = self.system.spelling.clone();
        let draft = cx.new(|cx| {
            let mut draft = OpenDraft::new(files, spelling, draft, text, mode, tokens, cx);
            if let Some(place) = place {
                draft.go_back_to(place, cx);
            }
            // Another app can have changed the file since it was read.
            draft.check_file(cx);
            draft
        });
        let is_free = |number: &usize| {
            let mut new = self
                .tabs
                .iter()
                .filter(|tab| tab.draft.read(cx).path().is_none());
            new.all(|tab| tab.number != *number)
        };
        let number = (1..).find(is_free).unwrap_or(1);
        let tab = Tab {
            _events: follow(&draft, window, cx),
            draft: draft.clone(),
            number,
            last: last.map(|(last, _)| last),
        };
        self.tabs.insert(index, tab);
        self.remember_soon(cx);
        draft
    }

    /// Where a tab goes that was at some place among the last ones.
    fn place_among_last(&self, last: usize) -> usize {
        let is_before = |tab: &Tab| tab.last.is_some_and(|it| it < last);
        let before = self.tabs.iter().rposition(is_before);
        before.map_or(0, |index| index + 1)
    }

    pub fn show(&mut self, draft: &Entity<OpenDraft>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(draft) else {
            return;
        };
        self.last_shown = None;
        if *draft != self.draft {
            self.draft.update(cx, OpenDraft::finish_composition);
            let shown_before = std::mem::replace(&mut self.draft, draft.clone());
            self.find_in_shown_draft(&shown_before, cx);
            self.close_menu(window, cx);
            self.selection_moved(window, cx);
            self.show_tools(window, cx);
            self.remember_soon(cx);
        }
        self.tab_row.scroll_to(index);
        self.focus_editor(window, cx);
        self.show_state(window, cx);
    }

    /// Shows a draft without leaving behind a new one that nobody has done anything in. A tab that
    /// was just added at the end goes where that one was.
    fn show_opened(
        &mut self,
        draft: &Entity<OpenDraft>,
        is_added: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.draft.clone();
        let is_untouched = before != *draft && before.read(cx).is_untouched(cx);
        if is_untouched && let Some(to) = self.index_of(&before) {
            let replaced = self.tabs.remove(to);
            if is_added && let Some(from) = self.index_of(draft) {
                let mut tab = self.tabs.remove(from);
                tab.number = replaced.number;
                self.tabs.insert(to, tab);
            }
        }
        self.show(draft, window, cx);
    }

    fn step_tab(&mut self, is_next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.index_of(&self.draft).unwrap_or(0);
        self.show_tab(step(index, self.tabs.len(), is_next), window, cx);
    }

    pub fn show_next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(true, window, cx);
    }

    pub fn show_previous_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(false, window, cx);
    }

    /// Does nothing if there's no such tab, or if a question about the one that shows is open.
    pub fn show_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let is_question_open = self.is_asking && self.panel.is_none();
        let draft = self.tabs.get(index).map(|tab| tab.draft.clone());
        if let Some(draft) = draft.filter(|_| !is_question_open) {
            self.show(&draft, window, cx);
        }
    }

    /// Moves a tab to where another one is, which makes room for it.
    pub fn move_tab(&mut self, draft: &Entity<OpenDraft>, index: usize, cx: &mut Context<Self>) {
        let Some(from) = self.index_of(draft) else {
            return;
        };
        let tab = self.tabs.remove(from);
        self.tabs.insert(index.min(self.tabs.len()), tab);
        // The tabs that are still opening go by these numbers, which the writer just overruled.
        if self.openings.iter().all(|opening| opening.last.is_none()) {
            self.tabs.iter_mut().for_each(|tab| tab.last = None);
        }
        self.remember_soon(cx);
        cx.notify();
    }

    fn remember_soon(&mut self, cx: &mut Context<Self>) {
        if self.remembering.is_some() {
            return;
        }
        self.remembering = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REMEMBER_PAUSE).await;
            log(this.update(cx, |this, cx| {
                this.remember(cx);
            }));
        }));
    }

    fn remember(&mut self, cx: &mut Context<Self>) -> Option<SavingTabs> {
        self.remembering = None;
        let tabs = self.last_tabs(cx);
        self.tab_memory
            .update(cx, |memory, cx| memory.keep(tabs, cx))
    }

    /// The tabs that have a file, and the ones that are still opening again.
    fn last_tabs(&self, cx: &App) -> LastTabs {
        let mut tabs = Vec::new();
        for tab in &self.tabs {
            let draft = tab.draft.read(cx);
            let path = draft.path().map(Path::to_path_buf);
            let now = path.map(|path| LastTab {
                path,
                mode: draft.mode(cx),
                place: draft.place(cx),
            });
            tabs.push((tab.last, tab.draft == self.draft, now));
        }
        for (last, tab) in self.openings.iter().filter_map(|it| it.last.as_ref()) {
            let before = tabs
                .iter()
                .rposition(|(it, ..)| it.is_some_and(|it| it < *last));
            let index = before.map_or(0, |index| index + 1);
            let shows = self.last_shown == Some(*last);
            tabs.insert(index, (Some(*last), shows, Some(tab.clone())));
        }
        let tabs = tabs
            .into_iter()
            .filter_map(|(_, shows, tab)| Some((shows, tab?)));
        let (shows, tabs): (Vec<_>, Vec<_>) = tabs.unzip();
        LastTabs {
            tabs,
            active: shows.into_iter().position(|shows| shows).unwrap_or(0),
        }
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
                if !self.is_draft_busy(cx) {
                    let question = Question {
                        draft: Some(self.draft.clone()),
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
        if !self.is_draft_busy(cx) {
            self.choose_file(self.draft.clone(), window, cx);
        }
    }

    fn choose_file(
        &mut self,
        draft: Entity<OpenDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panel_opens("save");
        let own_path = draft.read(cx).path();
        let own_folder = own_path.and_then(Path::parent);
        let folder = own_folder
            .or(self.sidebar.read(cx).folder_for_new_file())
            .or(self.last_folder.as_deref())
            .unwrap_or(&self.documents);
        let name = self.name(&draft, cx);
        let name = own_path.map_or_else(|| format!("{name}.md"), |_| name.clone());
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
            let mut other = None;
            if let Ok(Some((path, _))) = &chosen {
                other = Self::draft_with(&this, path, Some(&draft), cx).await?;
            }
            this.update_in(cx, |this, window, cx| {
                this.panel_closed(cx);
                match chosen {
                    Ok(Some((path, can_replace))) => {
                        this.save_as(draft, path, can_replace, other.is_some(), window, cx);
                        this.ask_next(window, cx);
                        return;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let message = format!("The save panel can't open: {error:#}");
                        this.passing_problem = Some(message.into());
                    }
                }
                this.cancel_closing(cx);
                this.ask_next(window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    /// Saves a draft as the file of an answer, unless another one has that by now.
    fn save_as_answered(
        &mut self,
        draft: Entity<OpenDraft>,
        path: PathBuf,
        can_replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_asking = true;
        cx.spawn_in(window, async move |this, cx| {
            let other = Self::draft_with(&this, &path, Some(&draft), cx).await?;
            this.update_in(cx, |this, window, cx| {
                this.is_asking = false;
                this.save_as(draft, path, can_replace, other.is_some(), window, cx);
                this.ask_next(window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn save_as(
        &mut self,
        draft: Entity<OpenDraft>,
        path: PathBuf,
        can_replace: bool,
        is_in_other_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let renaming = self.renaming.as_ref();
        if renaming.is_some_and(|it| it.is_running() && it.has(&path)) {
            let message = "Pliny is giving that folder another name. Save again in a moment.";
            self.passing_problem = Some(message.into());
            self.cancel_closing(cx);
            cx.notify();
            return;
        }
        if is_in_other_tab {
            let question = Question {
                draft: Some(draft),
                message: format!("“{}” is open in another tab", file_name(&path)),
                detail: "Two tabs can't have the same file. Close that tab first if you want to \
                         replace the file."
                    .into(),
                answers: vec![another_file(), cancel()],
            };
            self.ask(question, window, cx);
            return;
        }
        draft.update(cx, |draft, cx| draft.save_as(path, can_replace, cx));
    }

    pub fn keep_mine(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_draft_busy(cx) {
            self.draft.update(cx, OpenDraft::keep_mine);
        }
    }

    pub fn keep_theirs(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_draft_busy(cx) {
            self.draft.update(cx, OpenDraft::keep_theirs);
        }
    }

    pub fn choose_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_path(false, Self::open, window, cx);
    }

    /// Chooses a folder for the sidebar to list as well.
    pub fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_path(true, Self::add_folder, window, cx);
    }

    /// Shows the sidebar with the folder in it, and goes to the folder's row.
    fn add_folder(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.update(cx, |settings, cx| {
            settings.change(|settings| settings.is_sidebar_hidden = false, cx);
        });
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.add_folder(path, cx));
        if self.sidebar_place(window, cx) == SidebarPlace::Hidden {
            self.show_or_hide_sidebar(window, cx);
        }
        if self.sidebar_place(window, cx) != SidebarPlace::Hidden {
            self.focus_sidebar(window, cx);
        }
    }

    /// Opens the field for the name of the draft that shows, in the sidebar.
    pub fn rename_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(cx) {
            return;
        }
        if self.draft.read(cx).path().is_none() {
            let message = "This draft has no file to rename yet. Save it first.";
            self.passing_problem = Some(message.into());
            cx.notify();
            return;
        }
        self.settings.update(cx, |settings, cx| {
            settings.change(|settings| settings.is_sidebar_hidden = false, cx);
        });
        if self.sidebar_place(window, cx) == SidebarPlace::Hidden {
            self.show_or_hide_sidebar(window, cx);
        }
        if self.sidebar_place(window, cx) != SidebarPlace::Hidden {
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.rename_current(window, cx));
        }
    }

    /// Gives a draft or a folder the name that the writer typed in the sidebar, once nothing
    /// reads or writes the drafts that it's about.
    fn rename(&mut self, request: &RenameRequest, window: &mut Window, cx: &mut Context<Self>) {
        let is_question_open = self.is_asking && self.panel.is_none();
        let refusal = if self.renaming.is_some() {
            Some("Pliny is still giving something else its name.")
        } else if self.closing.is_some() || is_question_open || !self.questions.is_empty() {
            Some("Pliny has a question for you first.")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            let open = self.open_drafts(cx);
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.renamed(request, Err(refusal.into()), open, window, cx);
            });
            return;
        }
        let open = self.draft_files(cx).into_iter().map(|(_, path)| path);
        let open: Vec<PathBuf> = open.collect();
        let resolving = cx.background_spawn({
            let (files, from, name) = (
                self.files.clone(),
                request.from.clone(),
                request.name.clone(),
            );
            async move {
                let unlinked = unlinked(&from)?;
                let old = unlinked.as_deref().unwrap_or(&from);
                let new = old.with_file_name(name);
                // The file of a draft in a tab can be gone, and then the disk has nothing against
                // the name.
                let is_in_tab = |path: &PathBuf| {
                    !path.starts_with(old)
                        && (path.starts_with(&new) || files.is_same_draft(&new, path))
                };
                if open.iter().any(is_in_tab) {
                    return Err(FileError::AlreadyExists);
                }
                Ok(unlinked)
            }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let unlinked = resolving.await;
            log(this.update_in(cx, |this, window, cx| match unlinked {
                Ok(unlinked) => {
                    if let Some(renaming) = &mut this.renaming {
                        renaming.stage = RenameStage::Waiting { unlinked };
                    }
                    this.go_on_renaming(window, cx);
                }
                Err(error) => this.renamed(&Err(error), &[], window, cx),
            }));
        });
        self.renaming = Some(Renaming {
            request: request.clone(),
            stage: RenameStage::Resolving,
            waiting_to_open: Vec::new(),
            _task: task,
        });
    }

    /// Starts the rename that waits, unless a draft that it's about is busy with its file or a
    /// file in it is still being opened. This has to follow everything that can end that.
    fn go_on_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = &self.renaming else {
            return;
        };
        let RenameStage::Waiting { unlinked } = &renaming.stage else {
            return;
        };
        if self.openings.iter().any(|it| renaming.has(&it.path)) {
            return;
        }
        let mut inside = Vec::new();
        let new = unlinked.as_deref().unwrap_or(&renaming.request.from);
        let new = new.with_file_name(&renaming.request.name);
        let mut is_new_in_tab = false;
        for tab in &self.tabs {
            let draft = tab.draft.read(cx);
            let is_inside = draft.path().is_some_and(|path| renaming.has(path));
            let will_be_inside = draft.next_path().is_some_and(|path| renaming.has(path));
            if will_be_inside || is_inside && !draft.is_free() {
                return;
            }
            let mut paths = draft.path().into_iter().chain(draft.next_path());
            is_new_in_tab |= !is_inside && paths.any(|path| path.starts_with(&new));
            if is_inside {
                inside.push(tab.draft.clone());
            }
        }
        if is_new_in_tab {
            self.renamed(&Err(FileError::AlreadyExists), &[], window, cx);
            return;
        }
        let (request, unlinked) = (renaming.request.clone(), unlinked.clone());
        let held = inside.into_iter().filter_map(|draft| {
            let work = draft.update(cx, OpenDraft::hold_for_rename)?;
            Some((draft, work))
        });
        let (drafts, held): (Vec<_>, Vec<_>) = held.unzip();
        let renaming = cx.background_spawn({
            let (files, unlinked) = (self.files.clone(), unlinked.clone());
            async move {
                let is_project = request.is_listed_folder;
                let (from, name) = (&request.from, &request.name);
                let (renamed, finished) =
                    pliny_core::rename(&*files, from, name, unlinked.as_deref(), is_project, held);
                let finished = finished
                    .into_iter()
                    .map(|it| Arc::new(Mutex::new(Some(it))));
                let done: RenameDone = Arc::new((renamed, finished.collect()));
                done
            }
        });
        let renaming = renaming.shared();
        let mut working = Vec::new();
        for (index, draft) in drafts.iter().enumerate() {
            let own: Working = cx
                .background_spawn({
                    let renaming = renaming.clone();
                    async move { renaming.await.1.get(index).cloned().unwrap_or_default() }
                })
                .shared();
            working.push(own.clone());
            draft.update(cx, |draft, cx| draft.wait_for(own, cx));
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            let done = renaming.await;
            for working in working {
                working.await;
            }
            log(this.update_in(cx, |this, window, cx| {
                this.renamed(&done.0, &drafts, window, cx);
            }));
        });
        if let Some(renaming) = &mut self.renaming {
            renaming.stage = RenameStage::Running { unlinked };
            // This can be running in the task that it replaces.
            mem::replace(&mut renaming._task, task).detach();
        }
    }

    /// Takes in how a rename went. After one that worked, everything in the window that had the
    /// old path has the new one before anything is drawn. `drafts` are the ones that waited.
    fn renamed(
        &mut self,
        result: &Result<Renamed, FileError>,
        drafts: &[Entity<OpenDraft>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        for draft in drafts {
            draft.update(cx, OpenDraft::finish_now);
        }
        let Renaming {
            request,
            stage,
            mut waiting_to_open,
            _task: task,
        } = renaming;
        let result = match result {
            Ok(renamed) => {
                let unlinked = match stage {
                    RenameStage::Running { unlinked } => unlinked,
                    RenameStage::Resolving | RenameStage::Waiting { .. } => None,
                };
                let unlinked = unlinked.map(|from| {
                    let to = from.with_file_name(&request.name);
                    (from, to)
                });
                if let Some((from, to)) = &unlinked {
                    let moved = |path: &Path| moved_path(path, from, to);
                    if let Some(folder) = self.last_folder.as_deref().and_then(moved) {
                        self.last_folder = Some(folder);
                    }
                    for project in &mut self.projects {
                        if let Some(folder) = moved(&project.folder) {
                            project.folder = folder;
                        }
                    }
                    for waiting in &mut waiting_to_open {
                        if let Some(path) = moved(&waiting.path) {
                            waiting.path = path;
                        }
                    }
                }
                for recovered in &renamed.recovered {
                    let mut offers = self.offers.iter_mut();
                    if let Some(offer) = offers.find(|offer| offer.id() == recovered.id()) {
                        *offer = recovered.clone();
                    }
                }
                if let Some(problem) = &renamed.problem {
                    let message = format!(
                        "Some of what Pliny keeps for itself still has the old name: {problem}"
                    );
                    self.passing_problem = Some(message.into());
                }
                Ok(Moved {
                    to: renamed.to.clone(),
                    unlinked,
                })
            }
            Err(FileError::AlreadyExists) => Err("That name is taken.".into()),
            Err(error) => Err(format!("Pliny can't change the name: {error}.").into()),
        };
        let has_worked = result.is_ok();
        let open = self.open_drafts(cx);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.renamed(&request, result, open, window, cx);
        });
        if has_worked {
            self.remember(cx);
        }
        self.show_state(window, cx);
        // The task that runs this ends with it.
        task.detach();
        for waiting in waiting_to_open {
            let ToOpen {
                path,
                last,
                recovered,
            } = waiting;
            self.start_opening(path, last, recovered, window, cx);
        }
    }

    /// Remembers the folders in the sidebar, and reads the settings of each.
    fn folders_changed(&mut self, cx: &mut Context<Self>) {
        let folders = self.sidebar.read(cx).folders();
        self.settings.update(cx, |settings, cx| {
            settings.change(|settings| settings.folders = folders, cx);
        });
        self.read_projects(cx);
    }

    fn choose_path(
        &mut self,
        is_folder: bool,
        open: fn(&mut Self, PathBuf, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy(cx) {
            return;
        }
        self.panel_opens("open");
        let choosing = cx.prompt_for_paths(PathPromptOptions {
            files: !is_folder,
            directories: is_folder,
            multiple: false,
            prompt: is_folder.then(|| "Add".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = choosing.await;
            this.update_in(cx, |this, window, cx| {
                this.panel_closed(cx);
                match chosen {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            open(this, path, window, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        let message = format!("The open panel can't open: {error:#}");
                        this.passing_problem = Some(message.into());
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
                this.ask_next(window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    /// Opens a file in a tab, or goes to the tab that has it.
    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.last_shown = None;
        if let Some(opening) = self.openings.iter_mut().find(|it| it.path == path) {
            opening.shows = true;
        } else {
            self.start_opening(path, None, None, window, cx);
        }
    }

    /// Reads a file on another thread. A slow disk holds up other files only while a draft from it is
    /// open, because that could be the same file.
    fn start_opening(
        &mut self,
        path: PathBuf,
        last: Option<(usize, LastTab)>,
        recovered: Option<Recovered>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(renaming) = &mut self.renaming
            && renaming.is_running()
            && renaming.has(&path)
        {
            renaming.waiting_to_open.push(ToOpen {
                path,
                last,
                recovered,
            });
            return;
        }
        let id = self.next_id();
        let files = self.files.clone();
        let shows = last.is_none();
        let reading = cx.spawn_in(window, {
            let path = path.clone();
            async move |this, cx| {
                let found = Self::find_draft(&this, id, path, files, cx).await;
                log(found.and_then(|found| {
                    this.update_in(cx, |this, window, cx| this.opened(id, found, window, cx))
                }));
            }
        });
        self.openings.push(Opening {
            id,
            path,
            last,
            recovered,
            shows,
            _reading: reading,
        });
    }

    /// The tab that has a file, or else the file itself. It's right until the next `await`.
    async fn find_draft(
        this: &WeakEntity<Self>,
        id: u64,
        path: PathBuf,
        files: Arc<dyn FileAccess>,
        cx: &mut AsyncWindowContext,
    ) -> anyhow::Result<Result<Found, FileError>> {
        if let Some(draft) = Self::draft_with(this, &path, None, cx).await? {
            return Ok(Ok(Found::InTab(draft)));
        }
        let opening = cx.background_spawn({
            let path = path.clone();
            async move { Draft::open(id, real_path(&path)?, &*files) }
        });
        let opened = opening.await;
        // Another tab can have got the file while this one was read.
        Ok(match Self::draft_with(this, &path, None, cx).await? {
            Some(draft) => Ok(Found::InTab(draft)),
            None => opened.map(|opened| Found::Opened(Box::new(opened))),
        })
    }

    fn opened(
        &mut self,
        id: u64,
        found: Result<Found, FileError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.openings.iter().position(|opening| opening.id == id) else {
            return;
        };
        let opening = self.openings.remove(index);
        self.go_on_renaming(window, cx);
        let is_added = !matches!(found, Ok(Found::InTab(_))) && opening.last.is_none();
        let (draft, recovered) = match (found, opening.recovered) {
            (Ok(Found::InTab(draft)), recovered) => {
                draft.update(cx, OpenDraft::check_file);
                (draft, recovered)
            }
            (Ok(Found::Opened(opened)), recovered) => {
                let Opened {
                    draft,
                    text,
                    recovered: offers,
                } = *opened;
                self.add_offers(offers, cx);
                (self.add(draft, &text, opening.last, window, cx), recovered)
            }
            (Err(_), Some(recovered)) => {
                let now = cx.background_executor().now();
                let draft = Draft::from_recovered(id, &recovered, now);
                (self.add(draft, &recovered.text, None, window, cx), None)
            }
            (Err(error), None) => {
                self.cannot_open(&opening.path, &error, opening.last.is_some());
                cx.notify();
                self.show_last(window, cx);
                self.ask_next(window, cx);
                return;
            }
        };
        if let Some(recovered) = recovered {
            draft.update(cx, |draft, cx| draft.recover(recovered, cx));
        }
        if let Some(path) = draft.read(cx).path().filter(|_| opening.shows) {
            self.last_folder = path.parent().map(Into::into);
        }
        // While something is asked, its own tab has to stay in front.
        if opening.shows && !self.is_asking {
            self.show_opened(&draft, is_added, window, cx);
        }
        self.show_last(window, cx);
        self.ask_next(window, cx);
    }

    fn cannot_open(&mut self, path: &Path, error: &FileError, is_one_of_many: bool) {
        let message = format!("“{}” can't be opened: {error}", file_name(path));
        let before = self.passing_problem.take().filter(|_| is_one_of_many);
        self.passing_problem = Some(match before {
            Some(before) => format!("{before}. {message}").into(),
            None => message.into(),
        });
    }

    /// Shows the tab that showed when Pliny closed, or one beside it if that can't be opened. It
    /// does nothing once the writer has started something else.
    fn show_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.last_shown else {
            return;
        };
        if self.is_asking || !self.draft.read(cx).is_untouched(cx) {
            return;
        }
        let is_opening = self.openings.iter().any(|it| it.last.is_some());
        let mut last = self.tabs.iter().filter(|tab| tab.last.is_some());
        let tab = if is_opening {
            last.find(|tab| tab.last == Some(shown))
        } else {
            let after = last.clone().find(|tab| tab.last >= Some(shown));
            after.or_else(|| last.next_back())
        };
        if let Some(draft) = tab.map(|tab| tab.draft.clone()) {
            self.show_opened(&draft, false, window, cx);
        }
    }

    fn refused(
        &mut self,
        draft: &Entity<OpenDraft>,
        asked: Asked,
        problem: &Problem,
        pending: Option<&Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.name(draft, cx);
        let question = match (asked, problem) {
            (Asked::KeepMine | Asked::KeepTheirs, _) => return,
            // The writer went back to the draft before it answered.
            (Asked::Close | Asked::CloseWithoutSaving, _) if self.closing.is_none() => return,
            (Asked::SaveAs, problem) => {
                let Some(Pending::SaveAs(path)) = pending else {
                    return;
                };
                save_as_question(draft.clone(), path.clone(), problem)
            }
            (Asked::Recover, problem) => {
                let Some(Pending::Recover(recovered)) = pending else {
                    return;
                };
                Question {
                    draft: Some(draft.clone()),
                    message: format!("The text of “{name}” can't be recovered now"),
                    detail: format!("{problem}. It stays where it is until you decide."),
                    answers: vec![
                        (
                            PromptButton::ok("Try Again"),
                            Answer::Recover(recovered.clone()),
                        ),
                        decide_later(recovered),
                    ],
                }
            }
            (Asked::Close, Problem::NoFile) => Question {
                draft: Some(draft.clone()),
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
                draft: Some(draft.clone()),
                message: format!("Another app changed “{name}” too"),
                detail: "Cancel to choose which text to keep. If you close without saving, Pliny \
                         keeps a copy of yours in its own folder."
                    .into(),
                answers: vec![another_file(), close_without_saving(), cancel()],
            },
            (Asked::Close, problem) => Question {
                draft: Some(draft.clone()),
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
                draft: Some(draft.clone()),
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

    /// Asks now, or once nothing else is asked.
    fn ask(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        self.questions.push_back(question);
        self.ask_next(window, cx);
    }

    fn ask_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while !self.is_asking {
            let question = self.questions.pop_front().or_else(|| self.next_offer(cx));
            let Some(question) = question else {
                self.show_last(window, cx);
                return;
            };
            let draft = question.draft.clone();
            if draft
                .as_ref()
                .is_none_or(|draft| self.index_of(draft).is_some())
            {
                self.is_asking = true;
                match &draft {
                    // The empty draft is only there until one of the last tabs shows.
                    Some(draft) if self.last_shown.is_some() => {
                        self.show_opened(draft, false, window, cx);
                    }
                    Some(draft) => self.show(draft, window, cx),
                    None => {}
                }
                self.open_question(question, window, cx);
            }
        }
    }

    fn open_question(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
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
                let answer = answer.unwrap_or(Answer::Cancel);
                this.answer(answer, question.draft, window, cx);
                this.ask_next(window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn answer(
        &mut self,
        answer: Answer,
        draft: Option<Entity<OpenDraft>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = draft.unwrap_or_else(|| self.draft.clone());
        match answer {
            Answer::ChooseFile => self.choose_file(draft, window, cx),
            Answer::SaveAs { path, can_replace } => {
                self.save_as_answered(draft, path, can_replace, window, cx);
            }
            Answer::Close => draft.update(cx, OpenDraft::close),
            Answer::CloseWithoutSaving => draft.update(cx, OpenDraft::close_without_saving),
            Answer::Recover(recovered) => self.recover(*recovered, window, cx),
            Answer::Decline(recovered) => self.decline(recovered, window, cx),
            Answer::DecideLater(id) => {
                self.offered.remove(&id);
            }
            Answer::Cancel => self.cancel_closing(cx),
        }
    }

    /// Text from before a crash that was found with a draft. Some of it can be known already, and
    /// another open draft can have written some when it tried to save as this file.
    fn add_offers(&mut self, recovered: Vec<Recovered>, cx: &App) {
        for recovered in recovered {
            let id = recovered.id();
            let is_open = self.tabs.iter().any(|tab| tab.draft.read(cx).id() == id);
            if is_open || self.offered.contains(&id) {
                continue;
            }
            match self.offers.iter_mut().find(|offer| offer.id() == id) {
                Some(offer) => *offer = recovered,
                None => self.offers.push_back(recovered),
            }
        }
    }

    /// Asks about text from before a crash once the draft that it can go in is open, and all of the
    /// text before it is where it belongs.
    fn next_offer(&mut self, cx: &App) -> Option<Question> {
        let is_opening = |path: &Path| self.openings.iter().any(|it| it.path == path);
        let is_pending = |tab: &Tab| tab.draft.read(cx).has_pending();
        if self.closing.is_some()
            || self.tabs.iter().any(is_pending)
            || self.openings.iter().any(|it| it.recovered.is_some())
        {
            return None;
        }
        let is_ready = |offer: &Recovered| !offer.path.as_deref().is_some_and(is_opening);
        let index = self.offers.iter().position(is_ready)?;
        let recovered = self.offers.remove(index)?;
        self.offered.insert(recovered.id());
        let path = recovered.path.as_deref();
        let draft = path.and_then(|path| self.draft_at(path, cx));
        Some(recovery_question(recovered, draft, self.offers.len()))
    }

    fn recover(&mut self, recovered: Recovered, window: &mut Window, cx: &mut Context<Self>) {
        let path = recovered.path.clone();
        if let Some(path) = path {
            if let Some(draft) = self.draft_at(&path, cx) {
                self.show(&draft, window, cx);
                draft.update(cx, |draft, cx| draft.recover(recovered, cx));
            } else {
                self.start_opening(path, None, Some(recovered), window, cx);
            }
            return;
        }
        let now = cx.background_executor().now();
        let draft = Draft::from_recovered(self.next_id(), &recovered, now);
        let draft = self.add(draft, &recovered.text, None, window, cx);
        self.show_opened(&draft, true, window, cx);
    }

    fn decline(&mut self, recovered: Box<Recovered>, window: &mut Window, cx: &mut Context<Self>) {
        self.is_asking = true;
        let files = self.files.clone();
        let declining = cx.background_spawn(async move {
            let result = recovered.decline(&*files);
            (recovered, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (recovered, declined) = declining.await;
            this.update_in(cx, |this, window, cx| {
                this.is_asking = false;
                if let Err(error) = declined {
                    this.questions.push_front(Question {
                        draft: None,
                        message: "Pliny can't keep the text as a copy now".into(),
                        detail: format!("The problem: {error}. Nothing is lost."),
                        answers: vec![
                            (
                                PromptButton::ok("Try Again"),
                                Answer::Decline(recovered.clone()),
                            ),
                            decide_later(&recovered),
                        ],
                    });
                }
                this.ask_next(window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    /// The system quits Pliny without asking, and doesn't wait long. The recovery copies of all
    /// drafts are there before this returns, and the saves share the time that's left.
    pub fn save_what_it_can(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let mut drafts = self.drafts();
        drafts.sort_by_key(|draft| *draft != self.draft);
        for draft in &drafts {
            draft.update(cx, OpenDraft::record_now);
        }
        let remembering = self.remember(cx);
        let saving: Vec<Task<()>> = drafts
            .iter()
            .map(|draft| draft.update(cx, OpenDraft::save_and_go))
            .collect();
        cx.background_spawn(async move {
            join_all(saving).await;
            if let Some(remembering) = remembering {
                remembering.await;
            }
        })
    }
}

impl Answer {
    fn is_for_closing(&self) -> bool {
        matches!(self, Self::Close | Self::CloseWithoutSaving)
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

pub(crate) fn untitled(number: usize) -> String {
    match number {
        1 => UNTITLED.into(),
        number => format!("{UNTITLED} {number}"),
    }
}

/// How the window and the drafts in it look. `system` is the shade that the Mac has.
fn tokens(settings: &Settings, system: Shade) -> (WindowTokens, Tokens) {
    let (theme, reading) = (settings.theme, settings.reading);
    (
        WindowTokens::new(theme, system, reading),
        Tokens::new(theme.colors(system), reading),
    )
}

fn current_draft(draft: &Entity<OpenDraft>, number: usize, cx: &App) -> CurrentDraft {
    let id = draft.entity_id();
    let draft = draft.read(cx);
    let title = draft.path().map(draft_title);
    CurrentDraft {
        id,
        path: draft.path().map(Into::into),
        title: title.unwrap_or_else(|| untitled(number)).into(),
        words: draft.word_count().map(|count| count.all),
        outline: draft.outline().clone(),
        part: draft.part(),
    }
}

fn follow(
    draft: &Entity<OpenDraft>,
    window: &mut Window,
    cx: &mut Context<DraftWindow>,
) -> [Subscription; 3] {
    let editor = draft.read(cx).editor().clone();
    [
        cx.subscribe_in(draft, window, DraftWindow::on_draft_event),
        cx.observe_in(draft, window, |this, _, window, cx| {
            this.close_stale_menu(window, cx);
            this.show_state(window, cx);
            this.go_on_renaming(window, cx);
        }),
        // Scrolling and unfinished text from an input method only notify.
        cx.observe_in(&editor, window, |this, _, window, cx| {
            this.close_stale_menu(window, cx);
            this.remember_soon(cx);
        }),
    ]
}

pub(crate) fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// Adds `.md` to a name without the ending of a text file. Returns whether the name is the writer's
/// own, which the panel has asked about if there's such a file.
fn with_extension(path: PathBuf) -> (PathBuf, bool) {
    let is_known = path.extension().is_some_and(|extension| {
        let mut endings = MARKDOWN_ENDINGS.iter().chain(&PLAIN_ENDINGS);
        endings.any(|known| extension.eq_ignore_ascii_case(known))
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

fn decide_later(recovered: &Recovered) -> (PromptButton, Answer) {
    let answer = Answer::DecideLater(recovered.id());
    (PromptButton::cancel("Decide Later"), answer)
}

fn save_as_question(draft: Entity<OpenDraft>, path: PathBuf, problem: &Problem) -> Question {
    let name = file_name(&path);
    if *problem == Problem::File(FileError::AlreadyExists) {
        let replace = Answer::SaveAs {
            path,
            can_replace: true,
        };
        return Question {
            draft: Some(draft),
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
        draft: Some(draft),
        message: format!("The draft can't be saved as “{name}”"),
        detail: format!("{problem}."),
        answers: vec![
            (PromptButton::ok("Try Again"), again),
            another_file(),
            cancel(),
        ],
    }
}

fn recovery_question(
    recovered: Recovered,
    draft: Option<Entity<OpenDraft>>,
    more: usize,
) -> Question {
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
        1 => detail.push_str(" There's text of one more draft, which comes next."),
        more => detail.push_str(&format!(
            " There's text of {more} more drafts, which come next."
        )),
    }
    let later = decide_later(&recovered);
    let recovered = Box::new(recovered);
    Question {
        draft,
        message,
        detail,
        answers: vec![
            (
                PromptButton::ok("Recover"),
                Answer::Recover(recovered.clone()),
            ),
            (
                PromptButton::new("Don't Recover"),
                Answer::Decline(recovered),
            ),
            later,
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

impl DraftWindow {
    /// The sidebar draws again only for its own changes, so typing doesn't cost more with it. A view
    /// that GPUI doesn't draw again is missing for screen readers, so with one it always does.
    fn sidebar_column(&self, window: &Window) -> impl IntoElement + use<> {
        let sidebar = self.sidebar.clone();
        let sidebar = if window.is_a11y_active() {
            sidebar.into_any_element()
        } else {
            let style = StyleRefinement::default().size_full();
            sidebar.cached(style).into_any_element()
        };
        div()
            .debug_selector(|| "sidebar".into())
            .flex_none()
            .flex()
            .flex_col()
            .w(self.tokens.sidebar_width)
            .h_full()
            .child(div().flex_1().min_h_0().child(sidebar))
            .children(self.has_horizon(window).then(|| self.horizon.clone()))
    }

    /// Whether the window has space for a planet below the sidebar.
    fn has_horizon(&self, window: &Window) -> bool {
        window.viewport_size().height > self.tokens.horizon_least_window_height
    }

    /// The planet below the sidebar turns only while the writer can see it. The system doesn't ask
    /// for a frame when the window goes out of sight, so this has to follow that too.
    fn turn_or_rest(&self, window: &Window, cx: &mut Context<Self>) {
        let is_seen = self.has_horizon(window)
            && self.sidebar_place(window, cx) != SidebarPlace::Hidden
            && window.is_window_active()
            && window.is_visible();
        let is_turning = is_seen && !cx.reduce_motion();
        self.horizon.update(cx, |horizon, cx| {
            horizon.set_turning(is_turning, cx);
        });
    }

    /// It's in the same place whether the sidebar shows or not.
    pub fn sidebar_button(
        &self,
        place: SidebarPlace,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let is_hidden = place == SidebarPlace::Hidden;
        let button = IconButton {
            id: "sidebar button".into(),
            icon: Icon::Sidebar,
            name: if is_hidden {
                "Show sidebar"
            } else {
                "Hide sidebar"
            },
            shortcut: shortcut(&ShowOrHideSidebar, window, cx),
            is_on: None,
            is_dimmed: false,
        };
        button
            .draw(tokens)
            .debug_selector(|| "sidebar button".into())
            .aria_expanded(!is_hidden)
            .absolute()
            .top((tokens.top_row_height - tokens.tool_size) / 2.)
            .left(bars::sidebar_button_start(window.is_fullscreen(), tokens))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.show_or_hide_sidebar(window, cx);
            }))
    }
}

impl Render for DraftWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let draft = self.draft.clone();
        let conflict_bar = draft.read(cx).conflict().cloned().map(|theirs| {
            bars::conflict_bar(&theirs, &self.conflict_buttons, &self.tokens, cx).into_any_element()
        });
        let shows_selection_bar = self.shows_selection_bar(window, cx);
        let selection_bar = shows_selection_bar.then(|| self.selection_bar(window, cx));
        let sidebar_place = self.sidebar_place(window, cx);
        let opacity = self.tools_opacity(cx);
        self.make_room_for_text(opacity, window, cx);
        self.turn_or_rest(window, cx);
        let has_focus_mode = self.focus_mode.is_on();
        let problem = self.shown_problem(cx);
        let height = self.tokens.bottom_row_height;
        let bottom_row = if opacity > 0. || problem.is_some() {
            let opacity = if problem.is_some() { 1. } else { opacity };
            let row = bars::bottom_row(
                draft.read(cx).word_count(),
                problem,
                draft.read(cx).saved_state(),
                self.draft_width(window, cx),
                &self.tokens,
            );
            div().flex_none().occlude().opacity(opacity).child(row)
        } else {
            div().flex_none().h(height)
        };
        let content = div()
            .id("draft side")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(self.tokens.page)
            .map(|content| {
                if has_focus_mode {
                    content
                        .key_context(focus_mode::KEY_CONTEXT)
                        .child(div().flex_none().h(self.tokens.tools_height))
                } else {
                    content
                        .child(self.top_row(window, cx))
                        .child(self.toolbar(window, cx))
                }
            })
            .children(conflict_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.open_spelling_menu(event.position, window, cx);
                        }),
                    )
                    .child(self.editor(cx))
                    .children(self.find_bar(window, cx)),
            )
            .child(bottom_row)
            .when(has_focus_mode, |content| {
                content.children(self.tools_over_text(opacity, window, cx))
            });
        let content = div()
            .id("window")
            .relative()
            .size_full()
            .flex()
            .when(sidebar_place == SidebarPlace::Beside, |content| {
                content.child(self.sidebar_column(window))
            })
            .child(content)
            .when(
                sidebar_place != SidebarPlace::Over && !has_focus_mode,
                |content| content.child(self.sidebar_button(sidebar_place, window, cx)),
            )
            .children(self.mouse_listener(cx))
            .on_modifiers_changed(cx.listener(|this, event, window, cx| {
                this.modifiers_changed(event, window, cx);
            }))
            .on_action(cx.listener(Self::leave_from_text))
            .children(selection_bar)
            .children(self.link_field(cx).into_iter().flatten())
            .children(self.menu_backdrop(cx))
            .children(self.spelling_menu(cx))
            .children(self.options(window, cx))
            .when(sidebar_place == SidebarPlace::Over, |content| {
                let this = cx.weak_entity();
                let close = move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                    log(this.update(cx, |this, cx| this.focus_editor(window, cx)));
                };
                let sidebar = div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .occlude()
                    .shadow(self.tokens.shadows.clone())
                    .child(self.sidebar_column(window))
                    .child(self.sidebar_button(sidebar_place, window, cx));
                content
                    .child(backdrop(MENU_PRIORITY - 1, close))
                    .child(deferred(sidebar).with_priority(MENU_PRIORITY))
            });
        let content = self.with_tool_keys(content, shows_selection_bar, cx);
        let content = self.with_find_keys(content, cx);
        let content = self.with_link_keys(content, cx);
        self.with_option_keys(content, cx)
            .capture_action(cx.listener(Self::switch_symbols))
            .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                this.paste(true, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &PasteAndMatchStyle, window, cx| {
                this.paste(false, window, cx);
            }))
    }
}
