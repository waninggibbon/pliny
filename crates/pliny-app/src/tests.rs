#![cfg(target_os = "macos")]

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    env,
    fs::{self, TryLockError},
    io::{BufRead as _, BufReader},
    ops::Range,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{self, Stdio},
    rc::Rc,
    sync::{Arc, LazyLock, Mutex},
    thread,
    time::Duration,
};

use fastrand::Rng;
use futures_channel::oneshot;
use futures_util::future::LocalBoxFuture;
use gpui::{
    AppContext as _, Bounds, ClickEvent, ClipboardItem, Context, Entity, EntityInputHandler as _,
    Focusable as _, HeadlessAppContext, IntoElement, KeyUpEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseExitEvent, MouseUpEvent, OperatingSystem, OwnedMenuItem,
    ParentElement as _, Pixels, PlatformTextSystem, Point, Render, RenderImage, ScrollDelta,
    ScrollEvent, Styled as _, TestAppContext, TestDispatcher, TextRun, VisualTestContext, Window,
    WindowAppearance, WindowHandle, WindowTextSystem, WindowVisibility, div, font, point, px, size,
};
use image::RgbaImage;
use pliny_core::{
    FileAccess, FileError, FolderEntry, ProjectSettings, Settings, WindowPlace,
    find_project_settings,
};
use pliny_doc::{
    Command, Fallback, Position, Quotes, Selection, Substitutions, TextReplacement, ViewMode,
};
use pliny_editor::{PassageLook, PasteAndMatchStyle, Tokens, register_font};
use pliny_theme::{
    Appearance, Column, Face, FontFile, LineSpacing, Planet, Reading, Shade, Side, TextSize, Theme,
    planets::HORIZON_HEIGHT, tokens::fonts,
};
use tempfile::TempDir;

use crate::{
    Folders, MacFiles,
    bars::{WindowTokens, WordCount},
    clipboard::{Clipboard, Formatted},
    draft_window::{DraftWindow, System, file_name, untitled},
    find_bar::found_words,
    launch::{
        CloseTab, Lock, NewDraft, RenameDraft, ShowOrHideSidebar, fit, launch_with, load_fonts,
        lock_folder,
    },
    link_field::{RemoveLink, ShowLink},
    open_draft::{OpenDraft, fallback_message},
    planets::{self, Horizon, Pictures},
    settings::{
        LargerText, SetAppearance, SetColumn, SetLineSpacing, SetPlanet, SetReadingFont, SetSide,
        SmallerText, UsualTextSize,
    },
    sidebar::{NewFolder, RenameRequest, RowBelow, SidebarEvent},
    spelling::{Misspelling, Spelling},
    substitutions::SystemSubstitutions,
    tab_row::tab_names,
    toolbar::{MenuKind, SELECTION_PAUSE, place_beside},
    view_options::{Options, SetSymbols},
};

const POST: &str = "# Rye bread\n\nMix the flour and the water.\n";
const THEIRS: &str = "# Rye bread\n\nMix the flour, the water and the salt.\n";
const LONG_ENOUGH: Duration = Duration::from_secs(5);
const FONTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../pliny-theme/fonts");
const RANDOM_SESSIONS: u64 = 10;

/// The Mac's real fonts, and Pliny's own. All the tests share it, because CoreText can crash when
/// two threads look for a fallback font at once. Its lock lets one of them lay out text at a time.
#[expect(clippy::disallowed_types)]
fn text_system() -> Arc<dyn PlatformTextSystem> {
    static TEXT_SYSTEM: LazyLock<Arc<dyn PlatformTextSystem>> = LazyLock::new(|| {
        for file in &fonts::FILES {
            register_font(&Path::new(FONTS).join(file.path)).unwrap();
        }
        Arc::new(gpui_platform_apple::AppleTextSystem::new())
    });
    TEXT_SYSTEM.clone()
}

/// The real files in a temporary folder, with problems on request.
struct Files {
    files: MacFiles,
    problems: Mutex<Problems>,
    /// The names of the drafts that were read, in order.
    read: Mutex<Vec<String>>,
    /// The drafts and the app files that were written, in order.
    written: Mutex<Vec<String>>,
}

#[derive(Clone, Default)]
struct Problems {
    reading: Option<FileError>,
    writing: Option<FileError>,
    app_folder: Option<FileError>,
    fonts: Option<FileError>,
    /// The name of the only file that can't be written.
    unwritable: Option<&'static str>,
}

impl Files {
    fn problem(&self, which: impl Fn(&Problems) -> &Option<FileError>) -> Result<(), FileError> {
        match which(&self.problems.lock().unwrap()) {
            Some(problem) => Err(problem.clone()),
            None => Ok(()),
        }
    }

    fn writes(&self, draft: &Path) -> Result<(), FileError> {
        let name = draft.file_name().unwrap().to_str().unwrap();
        self.written.lock().unwrap().push(name.into());
        self.problem(|it| &it.writing)?;
        if self.problems.lock().unwrap().unwritable == Some(name) {
            return Err(FileError::ReadOnly);
        }
        Ok(())
    }
}

impl FileAccess for Files {
    fn read_draft(&self, draft: &Path) -> Result<Vec<u8>, FileError> {
        self.problem(|it| &it.reading)?;
        self.read.lock().unwrap().push(file_name(draft));
        self.files.read_draft(draft)
    }

    fn replace_draft(
        &self,
        draft: &Path,
        expected: &[u8],
        contents: &[u8],
    ) -> Result<(), FileError> {
        self.writes(draft)?;
        self.files.replace_draft(draft, expected, contents)
    }

    fn create_draft(&self, draft: &Path, contents: &[u8]) -> Result<(), FileError> {
        self.writes(draft)?;
        self.files.create_draft(draft, contents)
    }

    fn rename(&self, from: &Path, name: &str) -> Result<(), FileError> {
        self.problem(|it| &it.writing)?;
        self.files.rename(from, name)
    }

    fn create_folder(&self, parent: &Path, name: &str) -> Result<(), FileError> {
        self.problem(|it| &it.writing)?;
        self.files.create_folder(parent, name)
    }

    fn is_same_draft(&self, one: &Path, other: &Path) -> bool {
        self.files.is_same_draft(one, other)
    }

    fn list_folder(&self, folder: &Path, most: usize) -> Result<Vec<FolderEntry>, FileError> {
        self.files.list_folder(folder, most)
    }

    fn app_files(&self, folder: &str) -> Result<Vec<String>, FileError> {
        self.files.app_files(folder)
    }

    fn read_app_file(&self, path: &str) -> Result<Vec<u8>, FileError> {
        self.files.read_app_file(path)
    }

    fn create_app_file(&self, path: &str, contents: &[u8]) -> Result<(), FileError> {
        self.problem(|it| &it.app_folder)?;
        self.written.lock().unwrap().push(path.into());
        self.files.create_app_file(path, contents)
    }

    fn remove_app_file(&self, path: &str) -> Result<(), FileError> {
        self.problem(|it| &it.app_folder)?;
        self.files.remove_app_file(path)
    }

    fn is_in_git_repository(&self, folder: &Path) -> Result<bool, FileError> {
        self.files.is_in_git_repository(folder)
    }

    fn project_files(&self, project: &Path, folder: &str) -> Result<Vec<String>, FileError> {
        self.files.project_files(project, folder)
    }

    fn read_project_file(&self, project: &Path, path: &str) -> Result<Vec<u8>, FileError> {
        self.files.read_project_file(project, path)
    }

    fn create_project_file(
        &self,
        project: &Path,
        path: &str,
        contents: &[u8],
    ) -> Result<(), FileError> {
        self.written.lock().unwrap().push(path.into());
        self.files.create_project_file(project, path, contents)
    }

    fn remove_project_file(&self, project: &Path, path: &str) -> Result<(), FileError> {
        self.files.remove_project_file(project, path)
    }
}

/// A spelling checker that finds the words it's told are misspelled. It can hold its answers until
/// the test lets them go.
#[derive(Default)]
struct FakeSpelling {
    /// Each misspelled word, with its guesses.
    misspelled: RefCell<HashMap<String, Vec<String>>>,
    learned: RefCell<HashSet<String>>,
    ignored: RefCell<HashMap<isize, HashSet<String>>>,
    last_draft: Cell<isize>,
    closed: RefCell<Vec<isize>>,
    holds: Cell<bool>,
    held: RefCell<Vec<oneshot::Sender<()>>>,
    /// Every text it was asked to check, in order.
    checked: RefCell<Vec<String>>,
    /// Whether it gives no answer, as when the system drops a request.
    drops: Cell<bool>,
}

impl FakeSpelling {
    fn misspell(&self, word: &str, guesses: &[&str]) {
        let guesses = guesses.iter().map(|guess| guess.to_string()).collect();
        self.misspelled.borrow_mut().insert(word.into(), guesses);
    }

    fn find(&self, draft: isize, text: &str) -> Vec<Range<usize>> {
        let ignored = self.ignored.borrow();
        let ignored = ignored.get(&draft);
        let is_misspelled = |word: &str| {
            self.misspelled.borrow().contains_key(word)
                && !self.learned.borrow().contains(word)
                && !ignored.is_some_and(|ignored| ignored.contains(word))
        };
        let mut found = Vec::new();
        let mut start = None;
        let ends = text.char_indices().map(Some).chain([None]);
        for end in ends {
            let is_letter = end.is_some_and(|(_, letter)| letter.is_alphanumeric());
            let offset = end.map_or(text.len(), |(offset, _)| offset);
            match (start, is_letter) {
                (None, true) => start = Some(offset),
                (Some(first), false) => {
                    if is_misspelled(&text[first..offset]) {
                        found.push(first..offset);
                    }
                    start = None;
                }
                _ => {}
            }
        }
        found
    }

    /// Lets the oldest held answer go.
    fn answer(&self) {
        let sender = self.held.borrow_mut().remove(0);
        // The draft can have stopped waiting.
        sender.send(()).ok();
    }
}

impl Spelling for FakeSpelling {
    fn open_draft(&self) -> isize {
        self.last_draft.set(self.last_draft.get() + 1);
        self.last_draft.get()
    }

    fn close_draft(&self, draft: isize) {
        self.closed.borrow_mut().push(draft);
    }

    fn check(
        &self,
        draft: isize,
        texts: Vec<String>,
    ) -> LocalBoxFuture<'static, Vec<Option<Vec<Range<usize>>>>> {
        let drops = self.drops.get();
        let find = |text: &String| (!drops).then(|| self.find(draft, text));
        let found: Vec<_> = texts.iter().map(find).collect();
        self.checked.borrow_mut().extend(texts);
        if !self.holds.get() {
            return Box::pin(async move { found });
        }
        let (sender, receiver) = oneshot::channel();
        self.held.borrow_mut().push(sender);
        Box::pin(async move {
            receiver.await.unwrap();
            found
        })
    }

    fn guesses(&self, _: isize, word: &str) -> Vec<String> {
        let misspelled = self.misspelled.borrow();
        misspelled.get(word).cloned().unwrap_or_default()
    }

    fn learn(&self, word: &str) {
        self.learned.borrow_mut().insert(word.into());
    }

    fn ignore(&self, draft: isize, word: &str) {
        let mut ignored = self.ignored.borrow_mut();
        ignored.entry(draft).or_default().insert(word.into());
    }
}

/// The system's settings for smart quotes and text replacement, as a test sets them.
#[derive(Default)]
struct FakeSubstitutions {
    settings: RefCell<Substitutions>,
    reads: Cell<usize>,
}

impl SystemSubstitutions for FakeSubstitutions {
    fn read(&self) -> Substitutions {
        self.reads.set(self.reads.get() + 1);
        self.settings.borrow().clone()
    }
}

/// The formatted copy that another app left beside the plain text on the clipboard.
#[derive(Default)]
struct FakeClipboard {
    formatted: RefCell<Option<(String, Formatted)>>,
}

impl Clipboard for FakeClipboard {
    fn formatted(&self, plain_text: &str) -> Option<Formatted> {
        let formatted = self.formatted.borrow();
        let (plain, formatted) = formatted.as_ref()?;
        (plain == plain_text).then(|| formatted.clone())
    }
}

/// Does what waits for the next frame of each window, which tests don't draw by themselves.
fn next_frame(app: &TestAppContext) {
    app.update(|cx| {
        for window in cx.windows() {
            window
                .update(cx, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
        }
    });
    app.run_until_parked();
}

/// A Mac with a temporary disk, where Pliny can be open.
struct Mac {
    folder: TempDir,
    files: Arc<Files>,
    clipboard: Rc<FakeClipboard>,
    spelling: Rc<FakeSpelling>,
    substitutions: Rc<FakeSubstitutions>,
    app: Option<TestAppContext>,
}

impl Mac {
    /// Pliny isn't open yet.
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("blog")).unwrap();
        let files = Arc::new(Files {
            files: MacFiles::new(folder.path().join("app")),
            problems: Mutex::default(),
            read: Mutex::default(),
            written: Mutex::default(),
        });
        Self {
            folder,
            files,
            clipboard: Rc::default(),
            spelling: Rc::default(),
            substitutions: Rc::default(),
            app: None,
        }
    }

    fn system(&self) -> System {
        System {
            clipboard: self.clipboard.clone(),
            spelling: self.spelling.clone(),
            substitutions: self.substitutions.clone(),
        }
    }

    /// Pliny is open with an empty new draft.
    fn with_new_draft() -> Self {
        let mut mac = Self::new();
        mac.launch();
        mac
    }

    /// Pliny is open with the post.
    fn with_post() -> Self {
        let mac = Self::with_new_draft();
        mac.write("post.md", POST);
        mac.open("post.md");
        assert_eq!(mac.text(), POST);
        mac
    }

    fn launch(&mut self) {
        assert!(self.app.is_none(), "Pliny is open");
        let app = self.start();
        assert_eq!(app.windows().len(), 1);
        self.app = Some(app);
    }

    fn start(&self) -> TestAppContext {
        let app = self.start_seeded(0);
        app.run_until_parked();
        next_frame(&app);
        app
    }

    /// Nothing that takes time has started yet. The seed decides the order of what does.
    fn start_seeded(&self, seed: u64) -> TestAppContext {
        let text_system = text_system();
        let dispatcher = TestDispatcher::new(seed);
        let app = TestAppContext::build_with_text_system(dispatcher, None, text_system);
        let folders = Folders {
            app: self.folder.path().join("app"),
            documents: self.folder.path().join("blog"),
        };
        let problem = self.files.problems.lock().unwrap().fonts.clone();
        let load_fonts = || problem.map_or(Ok(()), |error| Err(error.into()));
        let system = self.system();
        app.update(|cx| launch_with(self.files.clone(), system, load_fonts, folders, cx));
        app
    }

    /// Stops as soon as the window is there, while the last tabs are still opening.
    fn launch_seeded(&mut self, seed: u64) {
        assert!(self.app.is_none(), "Pliny is open");
        let app = self.start_seeded(seed);
        while app.windows().is_empty() {
            assert!(app.executor().tick(), "the window doesn't open");
        }
        self.app = Some(app);
    }

    /// Does this many of the things that wait to be done.
    fn go_on(&self, steps: usize) {
        for _ in 0..steps {
            self.app().executor().tick();
        }
    }

    /// Does something in the window, and leaves what follows from it for later.
    fn act(&self, act: impl FnOnce(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>)) {
        let window = self.window();
        self.app().update(|cx| window.update(cx, act)).unwrap();
    }

    fn app(&self) -> &TestAppContext {
        self.app.as_ref().unwrap()
    }

    fn window(&self) -> WindowHandle<DraftWindow> {
        self.app().windows()[0].downcast().unwrap()
    }

    fn window_context(&self) -> VisualTestContext {
        VisualTestContext::from_window(self.window().into(), self.app())
    }

    fn read<R>(&self, read: impl FnOnce(&DraftWindow, &gpui::App) -> R) -> R {
        let window = self.window();
        self.app().update(|cx| read(window.read(cx).unwrap(), cx))
    }

    fn text(&self) -> String {
        self.read(|window, cx| window.editor(cx).read(cx).document().file_text(0).unwrap())
    }

    fn state(&self) -> &'static str {
        self.read(|window, cx| window.draft.read(cx).saved_state())
    }

    fn problem(&self) -> String {
        self.read(|window, cx| window.problem(cx).unwrap_or_default().to_string())
    }

    /// The window's title, with a dot if the close button shows one.
    fn title(&self) -> String {
        let (title, has_dot) = self.read(|window, _| window.shown_title.clone().unwrap());
        assert_eq!(self.window_context().window_title().unwrap(), title);
        let dot = if has_dot { "• " } else { "" };
        format!("{dot}{title}")
    }

    fn word_count(&self) -> String {
        self.app().run_until_parked();
        self.read(|window, cx| window.draft.read(cx).word_count().unwrap().to_string())
    }

    fn window_bounds(&self) -> Bounds<Pixels> {
        self.window_context().update(|window, _| window.bounds())
    }

    fn has_conflict(&self) -> bool {
        self.read(|window, cx| window.draft.read(cx).conflict().is_some())
    }

    fn press(&self, keys: &'static str) {
        for key in keys.split(' ') {
            let mut window = self.window_context();
            window.simulate_keystrokes(key);
            // The key can have closed the window.
            if !self.is_closed() {
                let keystroke = Keystroke::parse(key).unwrap();
                window.simulate_event(KeyUpEvent { keystroke });
            }
        }
        self.app().run_until_parked();
    }

    fn type_text(&self, text: &str) {
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                self.press("enter");
            }
            self.window_context().simulate_input(line);
        }
    }

    /// Sets the unfinished text, as an input method does.
    fn compose(&self, text: &str) {
        let editor = self.read(|window, cx| window.editor(cx));
        self.window_context().update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.replace_and_mark_text_in_range(None, text, None, window, cx);
            });
        });
        self.app().run_until_parked();
    }

    /// Does something in the window, and types before Pliny can finish it.
    fn type_during(
        &self,
        text: &str,
        act: impl FnOnce(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>),
    ) {
        let window = self.window();
        self.app().update(|cx| {
            window.update(cx, act).unwrap();
            let editor = window.read(cx).unwrap().editor(cx);
            editor.update(cx, |editor, cx| editor.run(&Command::Type(text.into()), cx));
        });
    }

    fn select(&self, start: usize, end: usize) {
        let editor = self.read(|window, cx| window.editor(cx));
        let position = |offset| Position { section: 0, offset };
        let selection = Selection {
            anchor: position(start),
            head: position(end),
        };
        self.app()
            .update(|cx| editor.update(cx, |editor, cx| editor.select(selection, cx)));
        self.app().run_until_parked();
    }

    fn wait(&self, time: Duration) {
        let mut left = time;
        while !left.is_zero() {
            let step = left.min(Duration::from_millis(50));
            self.app().executor().advance_clock(step);
            self.app().run_until_parked();
            left -= step;
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        let folder = self.folder.path().join("blog");
        fs::canonicalize(folder).unwrap().join(name)
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.path(name), text).unwrap();
    }

    fn file(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path(name)).ok()
    }

    /// Opens a file with the shortcut and the panel.
    fn open(&self, name: &str) {
        self.press("cmd-o");
        self.choose_to_open(name);
    }

    fn choose_to_open(&self, name: &str) {
        let path = self.path(name);
        self.app()
            .simulate_path_prompt_response(|_| Some(vec![path]));
        self.app().run_until_parked();
    }

    /// Chooses a name in the save panel.
    fn choose(&self, name: &str) {
        let path = self.path(name);
        self.app().simulate_new_path_selection(|_| Some(path));
        self.app().run_until_parked();
    }

    /// Runs a command as its menu item does.
    fn run(&self, action: impl gpui::Action) {
        self.app().update(|cx| cx.dispatch_action(&action));
        self.app().run_until_parked();
    }

    /// The names of the menu items under View with a check mark.
    fn checked(&self) -> Vec<String> {
        fn collect(menu: gpui::OwnedMenu, names: &mut Vec<String>) {
            for item in menu.items {
                match item {
                    OwnedMenuItem::Submenu(menu) => collect(menu, names),
                    OwnedMenuItem::Action {
                        name,
                        checked: true,
                        ..
                    } => names.push(name),
                    _ => {}
                }
            }
        }
        let menus = self.app().update(|cx| cx.get_menus().unwrap());
        let mut names = Vec::new();
        menus.into_iter().for_each(|it| collect(it, &mut names));
        names
    }

    /// Checks the colors around the draft, and those painted in it.
    fn check_theme(&self, theme: Theme, system: Shade) {
        let tokens = self.read(|window, _| window.tokens.clone());
        assert_eq!(tokens, WindowTokens::new(theme, system, Reading::default()));
        let tokens = Tokens::new(theme.colors(system), Reading::default());
        let is_painted = self.window_context().update(|window, _| {
            let quads = window.painted_quads();
            let is_page = quads.iter().any(|it| it.background == tokens.page.into());
            is_page && quads.iter().any(|it| it.background == tokens.cursor.into())
        });
        assert!(is_painted, "the draft has other colors");
    }

    fn question(&self) -> Option<String> {
        let (message, detail) = self.app().pending_prompt()?;
        Some(format!("{message}\n{detail}"))
    }

    /// Checks that a question has some words, and answers it.
    fn answer(&self, words: &str, answer: &str) {
        let question = self.question().unwrap_or_default();
        assert!(question.contains(words), "{question:?} has no {words:?}");
        self.app().simulate_prompt_answer(answer);
        self.app().run_until_parked();
    }

    fn set_problems(&self, set: impl FnOnce(&mut Problems)) {
        let mut problems = self.files.problems.lock().unwrap();
        *problems = Problems::default();
        set(&mut problems);
    }

    fn become_active(&self) {
        self.window_context().deactivate_window();
        self.window_context()
            .update(|window, _| window.activate_window());
        self.app().run_until_parked();
        next_frame(self.app());
    }

    /// Whether Pliny closed its window, which quits it.
    fn is_closed(&self) -> bool {
        self.app().windows().is_empty()
    }

    fn check_is_closed(&mut self) {
        assert!(self.is_closed(), "{:?}", self.question());
        self.quit();
    }

    /// The system quits Pliny, as at a logout.
    fn quit(&mut self) {
        self.app().quit();
        self.crash();
    }

    /// Nothing that was going to happen in Pliny happens any more.
    fn crash(&mut self) {
        let app = self.app.take().unwrap();
        // A process that another test is starting has all open files for a moment, and so the lock.
        if let Some(unlocked) = app.try_read_global(|lock: &Lock, _| lock._file.unlock()) {
            unlocked.unwrap();
        }
    }

    fn app_files(&self, folder: &str) -> Vec<String> {
        fn collect(folder: &Path, contents: &mut Vec<String>) {
            let Ok(entries) = fs::read_dir(folder) else {
                return;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, contents);
                } else {
                    contents.push(fs::read_to_string(path).unwrap());
                }
            }
        }
        let mut contents = Vec::new();
        collect(&self.folder.path().join("app").join(folder), &mut contents);
        contents
    }

    /// The full names of the drafts in the tabs, with the one that shows in brackets.
    fn tabs(&self) -> String {
        self.read(|window, cx| {
            let names = window.tabs.iter().map(|tab| {
                let path = tab.draft.read(cx).path();
                let name = path.map_or(untitled(tab.number), file_name);
                if tab.draft == window.draft {
                    format!("[{name}]")
                } else {
                    name
                }
            });
            names.collect::<Vec<_>>().join(" ")
        })
    }

    fn has_copy(&self, text: &str) -> bool {
        self.app_files("copies").iter().any(|copy| copy == text)
    }

    fn has_recovery_copy(&self, text: &str) -> bool {
        let copies = self.app_files("recovery");
        copies.iter().any(|copy| copy.ends_with(text))
    }

    /// The source of each word with a spelling mark, in order.
    fn marks(&self) -> Vec<(Range<usize>, String)> {
        self.app().run_until_parked();
        self.read(|window, cx| {
            let editor = window.editor(cx).read(cx);
            let text = editor.document().section_text(0).unwrap();
            let passages = editor.passages().iter();
            let marks = passages.filter(|passage| passage.look == PassageLook::Wavy);
            let marks = marks.map(|mark| (mark.range.clone(), text[mark.range.clone()].into()));
            marks.collect()
        })
    }

    fn misspelled(&self) -> Vec<String> {
        self.marks().into_iter().map(|(_, word)| word).collect()
    }

    /// The wavy lines on the page.
    fn wavy_lines(&self) -> usize {
        let mut window = self.window_context();
        window.update(|window, cx| window.draw(cx).clear(cx));
        window.update(|window, _| {
            let lines = window.painted_underlines().into_iter();
            lines.filter(|line| line.wavy.as_bool()).count()
        })
    }

    /// Where some text is on the page. The cursor goes back where it was.
    fn place_of_text(&self, range: Range<usize>) -> Point<Pixels> {
        let editor = self.read(|window, cx| window.editor(cx));
        let before = self.read(|_, cx| editor.read(cx).viewpoint().selection());
        self.select(range.start, range.end);
        let mut window = self.window_context();
        window.update(|window, cx| window.draw(cx).clear(cx));
        let boxes = window.update(|_, cx| editor.update(cx, |editor, _| editor.selection_boxes()));
        let mut window = self.window_context();
        window.update(|_, cx| editor.update(cx, |editor, cx| editor.select(before, cx)));
        window.update(|window, cx| window.draw(cx).clear(cx));
        self.app().run_until_parked();
        boxes[0].center()
    }

    fn right_click(&self, range: Range<usize>) {
        let position = self.place_of_text(range);
        let mut window = self.window_context();
        window.simulate_event(MouseDownEvent {
            button: MouseButton::Right,
            position,
            click_count: 1,
            ..MouseDownEvent::default()
        });
        window.simulate_event(MouseUpEvent {
            button: MouseButton::Right,
            position,
            click_count: 1,
            ..MouseUpEvent::default()
        });
        self.app().run_until_parked();
    }

    fn has_spelling_menu(&self) -> bool {
        self.read(|window, _| window.tools.highlighted(MenuKind::Spelling).is_some())
    }
}

/// Pliny with a draft open that has `teh` in it, which the checker finds misspelled.
fn with_misspelled(text: &str) -> Mac {
    let mac = Mac::with_new_draft();
    mac.spelling.misspell("teh", &["the", "ten"]);
    mac.write("post.md", text);
    mac.open("post.md");
    mac
}

#[test]
fn only_misspelled_prose_is_marked_in_both_modes() {
    let text = "---\ntitle: teh\n---\n\nI saw teh cat, `teh`, [teh](teh.md) and \
        <b title=\"teh\">x</b> at https://teh.com\n\n```\nteh\n```\n\n    teh\n\n\
        | teh |\n|---|\n| x |\n\n<div>\nteh\n</div>\n";
    let mac = with_misspelled(text);
    let words = ["teh"; 3];
    assert_eq!(mac.misspelled(), words);
    let starts: Vec<usize> = mac.marks().iter().map(|(range, _)| range.start).collect();
    let expected = ["I saw teh", "[teh]", "| teh |"].map(|it| text.find(it).unwrap());
    assert_eq!(starts, [expected[0] + 6, expected[1] + 1, expected[2] + 2]);
    assert_eq!(mac.wavy_lines(), 3);
    mac.press("cmd-/");
    assert_eq!(
        mac.read(|window, cx| window.draft.read(cx).mode(cx)),
        ViewMode::Faded
    );
    assert_eq!(mac.misspelled(), words);
    assert_eq!(mac.wavy_lines(), 3);
}

#[test]
fn japanese_accents_and_emoji_do_not_move_the_marks() {
    let text = "最初は teh 👍🏽 naïve **tehh** été\n\n## 日本 teh\n";
    let mac = Mac::with_new_draft();
    mac.spelling.misspell("teh", &["the"]);
    mac.spelling.misspell("tehh", &["teeth"]);
    mac.write("post.md", text);
    mac.open("post.md");
    assert_eq!(mac.misspelled(), ["teh", "tehh", "teh"]);
}

#[test]
fn the_word_being_typed_is_marked_once_the_writer_leaves_it() {
    let mac = Mac::with_new_draft();
    mac.spelling.misspell("teh", &["the"]);
    mac.type_text("I saw teh");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    mac.type_text(" cat");
    assert_eq!(mac.misspelled(), ["teh"]);
    mac.type_text(" and teh");
    assert_eq!(mac.misspelled(), ["teh"]);
    mac.press("left");
    assert_eq!(mac.misspelled(), ["teh", "teh"]);
}

#[test]
fn only_prose_that_changed_is_checked_again() {
    let mac = with_misspelled("# One teh\n\nTwo **teh** here.\n\n- three\n");
    let checked = mac.spelling.checked.take();
    assert_eq!(checked, ["One teh", "Two teh here.", "three"]);
    mac.select(19, 19);
    mac.type_text("x");
    assert_eq!(mac.text(), "# One teh\n\nTwo **texh** here.\n\n- three\n");
    assert_eq!(mac.spelling.checked.take(), ["Two texh here."]);
    mac.press("cmd-z");
    assert_eq!(mac.spelling.checked.take(), ["Two teh here."]);
    assert_eq!(mac.misspelled(), ["teh", "teh"]);
}

#[test]
fn what_the_checker_found_in_older_text_is_dropped() {
    let mac = with_misspelled("teh cat\n");
    assert_eq!(mac.marks(), [(0..3, "teh".into())]);
    mac.spelling.holds.set(true);
    mac.select(0, 0);
    mac.type_text("a ");
    mac.type_text("b ");
    assert_eq!(mac.spelling.held.borrow().len(), 2);
    mac.spelling.answer();
    assert_eq!(
        mac.marks(),
        [(4..7, "teh".into())],
        "the mark follows the text"
    );
    mac.spelling.answer();
    assert_eq!(mac.marks(), [(4..7, "teh".into())]);
    assert_eq!(mac.text(), "a b teh cat\n");
}

#[test]
fn a_guess_takes_the_place_of_only_its_word_in_one_undo_step() {
    for (before, after) in [
        ("I saw teh cat.\n", "I saw the cat.\n"),
        ("I saw **teh** cat.\n", "I saw **the** cat.\n"),
        ("See [teh starter](a.md).\n", "See [the starter](a.md).\n"),
        ("最初は teh 👍🏽 naïve.\n", "最初は the 👍🏽 naïve.\n"),
        ("> - [ ] teh\n", "> - [ ] the\n"),
    ] {
        for mode in ["hidden", "faded"] {
            let mac = with_misspelled(before);
            if mode == "faded" {
                mac.press("cmd-/");
            }
            let (range, _) = mac.marks()[0].clone();
            mac.right_click(range);
            assert!(mac.has_spelling_menu(), "{before:?} in {mode}");
            mac.press("enter");
            assert!(!mac.has_spelling_menu());
            assert_eq!(mac.text(), after, "{mode}");
            assert_eq!(mac.misspelled(), Vec::<String>::new());
            mac.press("cmd-z");
            assert_eq!(mac.text(), before, "{mode}");
            assert_eq!(mac.misspelled(), ["teh"]);
            mac.press("cmd-shift-z");
            assert_eq!(mac.text(), after, "{mode}");
        }
    }
}

#[test]
fn a_guess_can_be_chosen_with_the_mouse() {
    let mac = with_misspelled("I saw teh cat.\n");
    mac.right_click(6..9);
    mac.click("spelling ten");
    assert_eq!(mac.text(), "I saw ten cat.\n");
    mac.type_text("x");
    mac.press("cmd-z");
    assert_eq!(
        mac.text(),
        "I saw ten cat.\n",
        "typing after it is another step"
    );
}

#[test]
fn a_right_click_anywhere_else_opens_nothing() {
    let mac = with_misspelled("I saw teh cat.\n");
    mac.right_click(10..13);
    assert!(!mac.has_spelling_menu());
    assert_eq!(mac.text(), "I saw teh cat.\n");
}

#[test]
fn the_menu_on_a_word_without_guesses_only_learns_and_ignores() {
    let mac = Mac::with_new_draft();
    mac.spelling.misspell("zqx", &[]);
    mac.write("post.md", "A zqx.\n");
    mac.open("post.md");
    mac.right_click(2..5);
    let rows = mac.read(|window, _| window.spelling_rows());
    assert_eq!(rows, ["Learn Spelling", "Ignore Spelling"]);
    mac.press("escape");
    assert!(!mac.has_spelling_menu());
    assert_eq!(mac.text(), "A zqx.\n");
}

#[test]
fn a_learned_word_is_never_marked_again() {
    let mac = with_misspelled("teh and teh\n\nmore teh\n");
    assert_eq!(mac.misspelled().len(), 3);
    mac.right_click(0..3);
    mac.click("spelling Learn Spelling");
    assert!(mac.spelling.learned.borrow().contains("teh"));
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    mac.select(21, 21);
    mac.type_text(" teh");
    mac.press("left");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    assert_eq!(mac.text(), "teh and teh\n\nmore teh teh\n");
}

#[test]
fn a_mark_that_moved_opens_its_menu_only_once_it_is_checked_again() {
    for row in ["abd", "Learn Spelling", "Ignore Spelling"] {
        let mac = Mac::with_new_draft();
        mac.spelling.misspell("teh", &["the"]);
        mac.spelling.misspell("abc", &["abd"]);
        mac.write("post.md", "teh abc\n");
        mac.open("post.md");
        assert_eq!(mac.misspelled(), ["teh", "abc"]);
        mac.spelling.holds.set(true);
        mac.select(0, 4);
        mac.press("backspace");
        assert_eq!(mac.text(), "abc\n");
        mac.right_click(0..3);
        assert!(
            !mac.has_spelling_menu(),
            "{row}: the marks are from older text"
        );
        assert_eq!(mac.text(), "abc\n");
        mac.spelling.answer();
        mac.right_click(0..3);
        let rows = mac.read(|window, _| window.spelling_rows());
        assert_eq!(rows, ["abd", "Learn Spelling", "Ignore Spelling"], "{row}");
        let index = rows.iter().position(|it| it == row).unwrap();
        mac.act(|window, view, cx| window.choose_row(index, view, cx));
        mac.spelling.holds.set(false);
        while !mac.spelling.held.borrow().is_empty() {
            mac.spelling.answer();
        }
        mac.app().run_until_parked();
        if row == "abd" {
            assert_eq!(mac.text(), "abd\n");
        } else {
            assert_eq!(mac.text(), "abc\n");
            let learned = mac.spelling.learned.borrow().clone();
            let ignored: Vec<_> = mac.spelling.ignored.borrow().values().cloned().collect();
            let word = HashSet::from(["abc".to_string()]);
            if row == "Learn Spelling" {
                assert_eq!(learned, word);
            } else {
                assert_eq!(ignored, [word]);
            }
        }
    }
}

#[test]
fn a_guess_changes_only_the_letters_that_differ() {
    for (before, word, guess, after) in [
        (
            "[un](x)belevable here\n",
            "unbelevable",
            "unbelievable",
            "[un](x)believable here\n",
        ),
        (
            "*un*belevable\n",
            "unbelevable",
            "unbelievable",
            "*un*believable\n",
        ),
        (
            "un**believ**abel\n",
            "unbelievabel",
            "unbelievable",
            "un**believ**able\n",
        ),
        ("最初は tehh 👍🏽\n", "tehh", "teh", "最初は teh 👍🏽\n"),
        ("naïvee été\n", "naïvee", "naïve", "naïve été\n"),
        ("日本ごは x\n", "日本ごは", "日本語は", "日本語は x\n"),
        ("a **teh** b\n", "teh", "the", "a **the** b\n"),
    ] {
        for mode in ["hidden", "faded"] {
            let mac = Mac::with_new_draft();
            mac.spelling.misspell(word, &[guess]);
            mac.write("post.md", before);
            mac.open("post.md");
            if mode == "faded" {
                mac.press("cmd-/");
            }
            let (range, _) = mac.marks()[0].clone();
            mac.right_click(range);
            mac.press("enter");
            assert_eq!(mac.text(), after, "{before:?} in {mode}");
            mac.press("cmd-z");
            assert_eq!(mac.text(), before, "{before:?} in {mode}");
        }
    }
}

#[test]
fn a_guess_leaves_the_symbols_inside_its_word_where_they_are() {
    for (before, word, guess, after) in [
        ("[te](x)h\n", "teh", "the", "[th](x)e\n"),
        ("**a**bc\n", "abc", "xbz", "**x**bz\n"),
        ("a**b**c\n", "abc", "xbz", "x**b**z\n"),
        ("[te](x)hh\n", "tehh", "the", "[th](x)e\n"),
        ("[te](x)h\n", "teh", "them", "[th](x)em\n"),
        ("*naï*f 👍🏽\n", "naïf", "noïr", "*noï*r 👍🏽\n"),
    ] {
        for mode in ["hidden", "faded"] {
            let mac = Mac::with_new_draft();
            mac.spelling.misspell(word, &[guess]);
            mac.write("post.md", before);
            mac.open("post.md");
            if mode == "faded" {
                mac.press("cmd-/");
            }
            let (range, _) = mac.marks()[0].clone();
            mac.right_click(range);
            mac.press("enter");
            assert_eq!(mac.text(), after, "{before:?} in {mode}");
            mac.press("cmd-z");
            assert_eq!(mac.text(), before, "{before:?} in {mode}");
            mac.press("cmd-shift-z");
            assert_eq!(mac.text(), after, "{before:?} in {mode}");
        }
    }
}

#[test]
fn the_menu_leaves_out_a_guess_that_would_empty_one_side_of_symbols() {
    let mac = Mac::with_new_draft();
    mac.spelling.misspell("abcd", &["x", "abed"]);
    mac.write("post.md", "[ab](x)cd\n");
    mac.open("post.md");
    let (range, _) = mac.marks()[0].clone();
    mac.right_click(range);
    let rows = mac.read(|window, _| window.spelling_rows());
    assert_eq!(rows, ["abed", "Learn Spelling", "Ignore Spelling"]);
    mac.press("enter");
    assert_eq!(mac.text(), "[ab](x)ed\n");
}

#[test]
fn a_learned_word_loses_its_marks_in_every_tab() {
    let mac = with_misspelled("teh\n");
    mac.write("other.md", "more teh\n");
    mac.open("other.md");
    assert_eq!(mac.misspelled(), ["teh"]);
    mac.right_click(5..8);
    mac.click("spelling Learn Spelling");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    mac.press("cmd-1");
    assert_eq!(mac.tabs(), "[post.md] other.md");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
}

#[test]
fn undo_and_paste_mark_a_word_at_the_cursor_at_once() {
    let mac = with_misspelled("teh\n");
    mac.select(3, 3);
    mac.type_text("s");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    mac.press("cmd-z");
    assert_eq!(mac.text(), "teh\n");
    assert_eq!(mac.misspelled(), ["teh"]);

    let mac = Mac::with_new_draft();
    mac.spelling.misspell("teh", &["the"]);
    mac.app()
        .write_to_clipboard(ClipboardItem::new_string("I saw teh".into()));
    mac.press("cmd-v");
    assert_eq!(mac.text(), "I saw teh");
    assert_eq!(mac.misspelled(), ["teh"]);
}

#[test]
fn a_paragraph_without_an_answer_is_checked_again() {
    let mac = Mac::with_new_draft();
    mac.spelling.misspell("teh", &["the"]);
    mac.spelling.drops.set(true);
    mac.write("post.md", "teh\n\nok\n");
    mac.open("post.md");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    mac.spelling.drops.set(false);
    mac.select(7, 7);
    mac.type_text("x");
    assert_eq!(mac.misspelled(), ["teh"]);
}

#[test]
fn the_menu_closes_when_the_text_changes_under_it() {
    let mac = with_misspelled("I saw teh cat.\n");
    mac.right_click(6..9);
    assert!(mac.has_spelling_menu());
    mac.write("post.md", "teh\n");
    mac.act(|window, _, cx| window.draft.update(cx, OpenDraft::check_file));
    mac.app().run_until_parked();
    assert_eq!(mac.text(), "teh\n");
    assert!(!mac.has_spelling_menu());
}

fn first_misspelling(mac: &Mac) -> Misspelling {
    mac.read(|window, cx| {
        let passage = window.editor(cx).read(cx).passages()[0].clone();
        window.draft.read(cx).misspelling(&passage, cx).unwrap()
    })
}

fn correct(mac: &Mac, misspelling: &Misspelling, guess: &str) {
    mac.act(|window, _, cx| {
        let draft = window.draft.clone();
        draft.update(cx, |draft, cx| {
            draft.correct_spelling(misspelling, guess, cx)
        });
    });
    mac.app().run_until_parked();
}

#[test]
fn a_guess_chosen_after_unfinished_text_replaced_its_word_changes_nothing() {
    for unfinished in ["に", "abc"] {
        let mac = with_misspelled("I saw teh cat.\n");
        mac.right_click(6..9);
        let misspelling = first_misspelling(&mac);
        mac.compose(unfinished);
        correct(&mac, &misspelling, "the");
        assert_eq!(mac.text(), format!("I saw {unfinished} cat.\n"));
        assert_eq!(mac.problem(), "");
    }
}

#[test]
fn a_guess_for_a_word_that_is_no_longer_there_changes_nothing() {
    for (before, range, typed, after) in [
        ("I saw teh cat.\n", 7..7, "x", "I saw txeh cat.\n"),
        ("I saw teh cat.\n", 0..1, "We", "We saw teh cat.\n"),
    ] {
        let mac = with_misspelled(before);
        mac.spelling.holds.set(true);
        let mut misspelling = first_misspelling(&mac);
        mac.select(range.start, range.end);
        mac.type_text(typed);
        assert_eq!(mac.text(), after);
        misspelling.version = mac.read(|window, cx| window.draft.read(cx).spelling_version());
        correct(&mac, &misspelling, "the");
        assert_eq!(mac.text(), after);
        assert_eq!(mac.problem(), "");
    }
}

#[test]
fn unfinished_text_over_a_misspelled_word_closes_its_menu() {
    let mac = with_misspelled("I saw teh cat.\n");
    mac.right_click(6..9);
    assert!(mac.has_spelling_menu());
    mac.compose("に");
    assert!(!mac.has_spelling_menu());
    mac.compose("");
    assert_eq!(mac.text(), "I saw teh cat.\n");
}

#[test]
fn the_menu_has_at_most_eight_guesses() {
    let mac = Mac::with_new_draft();
    let guesses = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    mac.spelling.misspell("zqx", &guesses);
    mac.write("post.md", "A zqx.\n");
    mac.open("post.md");
    mac.right_click(2..5);
    let rows = mac.read(|window, _| window.spelling_rows());
    assert_eq!(rows.len(), 10);
    assert_eq!(rows[7], "h");
    assert_eq!(rows[8], "Learn Spelling");
}

#[test]
fn a_right_click_on_a_misspelled_word_selects_it() {
    let mac = with_misspelled("I saw teh cat.\n");
    mac.right_click(6..9);
    assert!(mac.has_spelling_menu());
    let selection = mac.read(|window, cx| window.editor(cx).read(cx).viewpoint().selection());
    let position = |offset| Position { section: 0, offset };
    let expected = Selection {
        anchor: position(6),
        head: position(9),
    };
    assert_eq!(selection, expected);
}

#[test]
fn an_ignored_word_is_marked_only_in_other_drafts() {
    let mac = with_misspelled("teh and teh\n");
    mac.right_click(8..11);
    mac.click("spelling Ignore Spelling");
    assert_eq!(mac.misspelled(), Vec::<String>::new());
    let ignored = mac.spelling.ignored.borrow().clone();
    assert_eq!(ignored.len(), 1);
    let (draft, words) = ignored.into_iter().next().unwrap();
    assert_eq!(words, HashSet::from(["teh".to_string()]));

    mac.write("other.md", "teh\n");
    mac.open("other.md");
    assert_eq!(mac.misspelled(), ["teh"]);
    let closed = mac.spelling.closed.borrow().len();
    assert!(!mac.spelling.closed.borrow().contains(&draft));
    mac.press("cmd-1");
    mac.press("cmd-w");
    let closed = mac.spelling.closed.borrow()[closed..].to_vec();
    assert_eq!(closed, [draft], "its list goes with its tab");
}

#[test]
fn pliny_starts_with_an_empty_draft_ready_to_type() {
    let mut mac = Mac::with_new_draft();
    assert_eq!(
        (mac.text().as_str(), mac.title().as_str()),
        ("", "Untitled")
    );
    assert_eq!((mac.state(), mac.problem().as_str()), ("New draft", ""));
    mac.type_text("Hello");
    assert_eq!(
        (mac.text().as_str(), mac.title().as_str()),
        ("Hello", "• Untitled")
    );
    assert_eq!(mac.state(), "Not in a file yet");
    mac.press("cmd-a backspace");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.title(), "Untitled");

    mac.press("cmd-q");
    assert_eq!(mac.question(), None);
    mac.check_is_closed();
    assert_eq!(mac.app_files(""), [""], "there's only the lock");
}

#[test]
fn an_open_draft_is_saved_after_a_pause() {
    let mut mac = Mac::with_post();
    assert_eq!((mac.title().as_str(), mac.state()), ("post.md", "Saved"));
    assert!(mac.has_copy(POST), "there's a copy of what was opened");
    mac.press("cmd-down");
    mac.type_text("Wait.");
    assert_eq!(
        (mac.title().as_str(), mac.state()),
        ("• post.md", "Not saved yet")
    );
    mac.wait(Duration::from_millis(900));
    assert_eq!(mac.file("post.md").unwrap(), POST);
    mac.wait(Duration::from_millis(200));
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
    assert!(mac.text().ends_with("Wait."));
    assert_eq!((mac.title().as_str(), mac.state()), ("post.md", "Saved"));
    assert_eq!(mac.app_files("recovery"), [""; 0]);

    mac.type_text(" Longer");
    mac.press("cmd-s");
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
    mac.type_text(".");
    mac.press("cmd-q");
    assert!(mac.file("post.md").unwrap().ends_with("Wait. Longer."));
    mac.check_is_closed();
}

#[test]
fn a_new_draft_gets_a_file_from_the_save_panel() {
    let mac = Mac::with_new_draft();
    let folder = |mac: &Mac| {
        let mut folder = None;
        mac.app().simulate_new_path_selection(|it| {
            folder = Some(it.to_path_buf());
            None
        });
        mac.app().run_until_parked();
        folder.unwrap()
    };
    mac.type_text("Bread");
    mac.press("cmd-s");
    assert_eq!(folder(&mac), mac.folder.path().join("blog"));
    assert_eq!(mac.title(), "• Untitled");

    fs::create_dir(mac.path("drafts")).unwrap();
    mac.press("cmd-s");
    mac.choose("drafts/bread");
    assert_eq!(mac.title(), "bread.md");
    assert_eq!(mac.file("drafts/bread.md").unwrap(), "Bread");
    assert_eq!(mac.question(), None);

    mac.press("cmd-n");
    assert_eq!(
        (mac.title().as_str(), mac.text().as_str()),
        ("Untitled", "")
    );
    mac.type_text("Salt");
    mac.press("cmd-s");
    assert_eq!(folder(&mac), mac.path("drafts"));
    mac.press("cmd-shift-s");
    mac.choose("Salt 2.0");
    assert_eq!(mac.title(), "Salt 2.0.md");
    mac.type_text("!");
    mac.press("cmd-shift-s");
    mac.choose("salt.txt");
    assert_eq!(mac.title(), "salt.txt");
    assert_eq!(mac.file("salt.txt").unwrap(), "Salt!");
}

#[test]
fn only_the_ending_of_a_text_file_counts_as_one() {
    let mac = Mac::with_new_draft();
    mac.type_text("Bread");
    for (name, expected) in [
        ("Why I left Next.js", "Why I left Next.js.md"),
        ("Rust 1.x", "Rust 1.x.md"),
        ("Hello.world", "Hello.world.md"),
        ("one.md", "one.md"),
        ("two.MARKDOWN", "two.MARKDOWN"),
        ("three.mdown", "three.mdown"),
        ("four.mkd", "four.mkd"),
        ("five.mdx", "five.mdx"),
        ("six.Txt", "six.Txt"),
        ("seven.text", "seven.text"),
    ] {
        mac.press("cmd-shift-s");
        mac.choose(name);
        assert_eq!(mac.title(), expected);
        assert_eq!(mac.file(expected).unwrap(), "Bread");
    }

    mac.write("Vue.js.md", POST);
    mac.press("cmd-shift-s");
    mac.choose("Vue.js");
    mac.answer("already a file named “Vue.js.md”", "Cancel");
    assert_eq!(mac.file("Vue.js.md").unwrap(), POST);
}

#[test]
fn a_name_that_pliny_completed_can_be_taken() {
    let mac = Mac::with_new_draft();
    mac.write("post.md", POST);
    mac.type_text("Bread");
    mac.press("cmd-s");
    mac.choose("post");
    mac.answer("already a file named “post.md”", "Cancel");
    assert_eq!(
        (mac.file("post.md").unwrap().as_str(), mac.title().as_str()),
        (POST, "• Untitled")
    );

    mac.press("cmd-s");
    mac.choose("post");
    mac.answer("already a file", "Save as Another File…");
    mac.choose("other");
    assert_eq!(mac.title(), "other.md");
    mac.press("cmd-shift-s");
    mac.choose("post");
    mac.answer("already a file", "Replace");
    assert_eq!(
        (mac.file("post.md").unwrap().as_str(), mac.title().as_str()),
        ("Bread", "post.md")
    );
    assert!(mac.has_copy(POST));

    mac.write("notes.md", THEIRS);
    mac.press("cmd-shift-s");
    mac.choose("notes.md");
    assert_eq!(mac.question(), None, "the panel has asked");
    assert_eq!(mac.file("notes.md").unwrap(), "Bread");
    assert!(mac.has_copy(THEIRS));
}

/// Every way to close the only draft, and what's left after it. The menu runs the same actions as
/// the keys.
const WAYS_OUT: [(Close, Left); 4] = [
    (|mac| mac.press("cmd-w"), Left::EmptyDraft),
    (|mac| mac.press("cmd-shift-w"), Left::Nothing),
    (|mac| mac.press("cmd-q"), Left::Nothing),
    (
        |mac| {
            assert!(
                !mac.window_context().simulate_close(),
                "Pliny closes it itself"
            );
            mac.app().run_until_parked();
        },
        Left::Nothing,
    ),
];

type Close = fn(&Mac);

#[derive(Clone, Copy)]
enum Left {
    EmptyDraft,
    Nothing,
}

impl Mac {
    /// Checks that the only draft is closed, and quits.
    fn check_left(&mut self, left: Left) {
        if let Left::EmptyDraft = left {
            assert_eq!(
                (self.tabs().as_str(), self.question()),
                ("[Untitled]", None)
            );
            assert_eq!((self.text().as_str(), self.state()), ("", "New draft"));
            self.press("cmd-q");
        }
        self.check_is_closed();
    }
}

#[test]
fn every_way_out_saves_first() {
    for (close, left) in WAYS_OUT {
        let mut mac = Mac::with_post();
        mac.type_text("New: ");
        close(&mac);
        assert_eq!(mac.question(), None);
        assert_eq!(
            mac.file("post.md").unwrap(),
            format!("# New: {}", &POST[2..])
        );
        mac.check_left(left);

        let mut mac = Mac::with_new_draft();
        mac.type_text("Bread");
        close(&mac);
        close(&mac);
        mac.answer("save this draft?", "Cancel");
        assert_eq!(mac.question(), None, "it asks only once");
        mac.type_text("!");
        close(&mac);
        mac.answer("save this draft?", "Save…");
        mac.app().simulate_new_path_selection(|_| None);
        mac.app().run_until_parked();
        assert_eq!((mac.text().as_str(), mac.is_closed()), ("Bread!", false));
        close(&mac);
        mac.answer("save this draft?", "Save…");
        mac.choose("bread.md");
        assert_eq!(mac.file("bread.md").unwrap(), "Bread!");
        mac.check_left(left);

        let mut mac = Mac::with_new_draft();
        mac.type_text("Bread");
        close(&mac);
        mac.answer("save this draft?", "Don't Save");
        assert!(mac.has_copy("Bread"));
        mac.check_left(left);
        mac.launch();
        assert_eq!(mac.question(), None);
    }
}

#[test]
fn a_command_behind_an_open_panel_says_what_comes_first() {
    let keys: [fn(&Mac); 4] = [
        |mac| mac.press("cmd-s"),
        |mac| mac.press("cmd-shift-s"),
        |mac| mac.press("cmd-n"),
        |mac| mac.press("cmd-o"),
    ];

    let ways_out = WAYS_OUT.map(|(close, _)| close);
    for command in ways_out.into_iter().chain(keys) {
        let mac = Mac::with_new_draft();
        mac.type_text("Bread");
        mac.press("cmd-s");
        assert_eq!(mac.problem(), "");
        command(&mac);
        let problem = mac.problem();
        assert!(problem.contains("save panel is still open"), "{problem:?}");
        mac.type_text(" and salt");
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.problem(), problem, "typing doesn't answer the panel");
        assert!(mac.has_recovery_copy("Bread and salt"));
        assert_eq!((mac.question(), mac.is_closed()), (None, false));
        mac.choose("bread.md");
        assert_eq!(
            (mac.problem().as_str(), mac.title().as_str()),
            ("", "bread.md")
        );
        assert_eq!(mac.file("bread.md").unwrap(), "Bread and salt");
    }

    // Only the first of the keys works behind the open panel.
    for command in ways_out.into_iter().chain(keys.into_iter().skip(1)) {
        let mac = Mac::with_post();
        mac.press("cmd-o");
        command(&mac);
        let problem = mac.problem();
        assert!(problem.contains("open panel is still open"), "{problem:?}");
        mac.type_text("Good ");
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("post.md").unwrap(), mac.text());
        mac.app().simulate_path_prompt_response(|_| None);
        mac.app().run_until_parked();
        assert_eq!((mac.problem().as_str(), mac.is_closed()), ("", false));
    }

    let mac = Mac::with_post();
    mac.press("cmd-o");
    mac.press("cmd-w");
    mac.set_problems(|it| it.writing = Some(FileError::DiskFull));
    mac.type_text("Good ");
    mac.wait(LONG_ENOUGH);
    let problem = mac.problem();
    for words in ["open panel is still open", "Not saved: the disk is full"] {
        assert!(problem.contains(words), "{problem:?}");
    }

    let (mac, _) = conflicted();
    mac.press("cmd-o f6 enter");
    assert!(mac.has_conflict());
    let problem = mac.problem();
    assert!(problem.contains("open panel is still open"), "{problem:?}");
}

#[test]
fn closing_without_a_place_for_the_text_asks() {
    type Set = fn(&mut Problems);
    let problems: [(&str, Set); 3] = [
        ("disk is full", |it| it.writing = Some(FileError::DiskFull)),
        ("read-only", |it| it.writing = Some(FileError::ReadOnly)),
        ("gone", |it| {
            it.reading = Some(FileError::Gone);
            it.writing = Some(FileError::Gone);
        }),
    ];
    for (words, problem) in problems {
        for (close, left) in WAYS_OUT {
            let refused = || {
                let mac = Mac::with_post();
                mac.type_text("New: ");
                mac.set_problems(problem);
                close(&mac);
                mac
            };
            let typed = format!("# New: {}", &POST[2..]);

            let mut mac = refused();
            mac.answer(words, "Cancel");
            assert_eq!((mac.text(), mac.is_closed()), (typed.clone(), false));
            assert_ne!(mac.problem(), "");
            close(&mac);
            mac.answer(words, "Try Again");
            mac.set_problems(|_| {});
            mac.answer(words, "Try Again");
            assert_eq!(mac.file("post.md").unwrap(), typed);
            mac.check_left(left);

            let mut mac = refused();
            mac.answer(words, "Close Without Saving");
            assert!(mac.has_copy(&typed));
            assert_eq!(mac.file("post.md").unwrap(), POST);
            mac.check_left(left);

            let mut mac = refused();
            mac.answer(words, "Save as Another File…");
            mac.choose("other.md");
            mac.answer("can't be saved as “other.md”", "Try Again");
            mac.set_problems(|_| {});
            mac.answer("can't be saved as “other.md”", "Try Again");
            assert_eq!(mac.file("other.md").unwrap(), typed);
            mac.check_left(left);
        }
    }
}

#[test]
fn a_draft_closes_without_saving_only_with_a_copy() {
    let mut mac = Mac::with_new_draft();
    mac.type_text("Bread");
    mac.set_problems(|it| it.app_folder = Some(FileError::DiskFull));
    mac.wait(LONG_ENOUGH);
    assert_eq!(
        mac.problem(),
        "A crash could lose text now: the disk is full"
    );
    mac.press("cmd-q");
    mac.answer("save this draft?", "Don't Save");
    mac.answer("the disk is full", "Try Again");
    mac.answer("the disk is full", "Cancel");
    assert_eq!(mac.text(), "Bread");
    mac.press("cmd-q");
    mac.answer("save this draft?", "Don't Save");
    mac.set_problems(|_| {});
    mac.answer("the disk is full", "Try Again");
    assert!(mac.has_copy("Bread"));
    mac.check_is_closed();
}

#[test]
fn a_failed_save_stays_on_screen_until_it_works() {
    let mac = Mac::with_post();
    mac.set_problems(|it| it.writing = Some(FileError::DiskFull));
    mac.type_text("a");
    mac.wait(LONG_ENOUGH);
    assert_eq!(
        (mac.state(), mac.problem().as_str()),
        ("Not saved", "Not saved: the disk is full")
    );
    mac.type_text("b");
    mac.press("right");
    assert_eq!(mac.problem(), "Not saved: the disk is full");
    mac.set_problems(|_| {});
    mac.press("cmd-s");
    assert_eq!((mac.state(), mac.problem().as_str()), ("Saved", ""));
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
}

#[test]
fn a_file_that_is_gone_comes_back_only_if_the_writer_says_so() {
    let mac = Mac::with_post();
    fs::remove_file(mac.path("post.md")).unwrap();
    mac.become_active();
    assert_eq!(mac.title(), "• post.md");
    assert!(mac.problem().contains("gone"));
    mac.type_text("a");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md"), None);
    mac.press("cmd-s");
    mac.answer("“post.md” is gone", "Cancel");
    assert_eq!(mac.file("post.md"), None);
    mac.press("cmd-s");
    mac.answer("“post.md” is gone", "Create It Again");
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
    assert_eq!(
        (mac.title().as_str(), mac.problem().as_str()),
        ("post.md", "")
    );

    fs::remove_file(mac.path("post.md")).unwrap();
    mac.become_active();
    mac.press("cmd-s");
    mac.answer("“post.md” is gone", "Save as Another File…");
    mac.choose("other.md");
    assert_eq!(mac.file("other.md").unwrap(), mac.text());
    assert_eq!(mac.file("post.md"), None);
}

#[test]
fn another_apps_change_is_taken_in_when_the_window_becomes_active() {
    let mac = Mac::with_post();
    let end = POST.find(" and the water").unwrap();
    mac.select(end, end);
    mac.write("post.md", THEIRS);
    mac.become_active();
    assert_eq!((mac.text().as_str(), mac.state()), (THEIRS, "Saved"));
    mac.type_text(" slowly");
    assert!(
        mac.text().contains("the flour slowly, the water"),
        "{}",
        mac.text()
    );
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
    assert!(mac.has_copy(THEIRS));
    mac.press("cmd-z cmd-z");
    assert_eq!(mac.text(), POST);
}

/// The post with something typed in it, while another app wrote to the file too.
fn conflicted() -> (Mac, String) {
    let mac = Mac::with_post();
    mac.type_text("Good ");
    mac.write("post.md", THEIRS);
    mac.wait(LONG_ENOUGH);
    assert!(mac.has_conflict());
    assert_eq!(mac.state(), "Not saved");
    mac.type_text("old ");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), THEIRS);
    let text = format!("# Good old {}", &POST[2..]);
    assert_eq!(mac.text(), text);
    (mac, text)
}

#[test]
fn a_conflict_ends_with_the_text_the_writer_picks() {
    let (mac, mine) = conflicted();
    mac.press("f6 enter");
    assert!(!mac.has_conflict());
    assert_eq!(mac.file("post.md").unwrap(), mine);
    assert!(mac.has_copy(THEIRS));
    mac.type_text("x");
    assert_ne!(mac.text(), mine, "the text has the focus again");

    let (mac, mine) = conflicted();
    mac.press("f6 tab space");
    assert!(!mac.has_conflict());
    assert_eq!((mac.text().as_str(), mac.state()), (THEIRS, "Saved"));
    assert!(mac.has_copy(&mine));
    mac.press("cmd-z");
    assert_eq!(mac.text(), mine);

    let (mac, mine) = conflicted();
    mac.press("f6 right right enter");
    mac.choose("mine.md");
    assert!(!mac.has_conflict());
    assert_eq!(mac.file("mine.md").unwrap(), mine);
    assert_eq!(mac.file("post.md").unwrap(), THEIRS);
    assert_eq!(mac.title(), "mine.md");

    let (mac, mine) = conflicted();
    mac.press("f6 tab escape");
    mac.press("cmd-a backspace cmd-z");
    assert!(mac.has_conflict());
    assert_eq!(mac.text(), mine);
}

#[test]
fn the_text_has_the_focus_when_a_button_goes_away() {
    let check_typing = |mac: &Mac| {
        mac.window_context()
            .update(|window, cx| window.draw(cx).clear(cx));
        let text = mac.text();
        mac.press("x");
        assert_ne!(mac.text(), text, "typing goes nowhere");
    };
    for keys in ["f6", "f6 tab", "f6 tab tab"] {
        let (mac, mine) = conflicted();
        mac.press(keys);
        mac.write("post.md", mine);
        mac.become_active();
        assert!(!mac.has_conflict());
        check_typing(&mac);
    }

    let (mac, _) = conflicted();
    mac.press("f6 tab");
    mac.write("post.md", b"caf\xe9\n");
    mac.become_active();
    assert!(mac.has_conflict());
    check_typing(&mac);
}

#[test]
fn an_answer_to_a_conflict_that_fails_says_why() {
    for (keys, words) in [("f6 enter", "keep a copy"), ("f6 tab enter", "keep a copy")] {
        let (mac, mine) = conflicted();
        mac.set_problems(|it| it.app_folder = Some(FileError::DiskFull));
        mac.press(keys);
        assert!(mac.has_conflict());
        assert!(mac.problem().contains(words), "{}", mac.problem());
        mac.type_text("x");
        mac.press("backspace");
        assert!(mac.problem().contains(words), "{}", mac.problem());
        assert_eq!(
            (mac.text(), mac.file("post.md").unwrap()),
            (mine, THEIRS.into())
        );
        mac.set_problems(|_| {});
        mac.press(keys);
        assert!(!mac.has_conflict());
        assert_eq!(mac.problem(), "");
    }

    let mac = Mac::with_post();
    mac.type_text("Good ");
    mac.write("post.md", b"caf\xe9\n");
    mac.wait(LONG_ENOUGH);
    assert!(mac.has_conflict());
    mac.press("f6 tab enter");
    assert!(
        mac.app().did_prompt_for_new_path(),
        "only two answers are left"
    );
}

#[test]
fn closing_in_a_conflict_asks() {
    for (close, left) in WAYS_OUT {
        let (mac, mine) = conflicted();
        close(&mac);
        mac.answer("Another app changed “post.md” too", "Cancel");
        assert_eq!((mac.text(), mac.has_conflict()), (mine.clone(), true));

        let (mut mac, mine) = conflicted();
        close(&mac);
        mac.answer("Another app changed", "Close Without Saving");
        assert!(mac.has_copy(&mine));
        assert_eq!(mac.file("post.md").unwrap(), THEIRS);
        mac.check_left(left);

        let (mut mac, mine) = conflicted();
        close(&mac);
        mac.answer("Another app changed", "Save as Another File…");
        mac.choose("mine.md");
        assert_eq!(mac.file("mine.md").unwrap(), mine);
        assert_eq!(mac.file("post.md").unwrap(), THEIRS);
        mac.check_left(left);
    }
}

#[test]
fn new_and_open_leave_the_last_draft_as_it_is() {
    type Leave = fn(&Mac);
    let leave: [(&str, &str, Leave); 2] = [
        ("", "[Untitled]", |mac| mac.press("cmd-n")),
        (THEIRS, "[other.md]", |mac| mac.open("other.md")),
    ];
    for (text, name, leave) in leave {
        let mac = Mac::with_post();
        mac.write("other.md", THEIRS);
        mac.type_text("Good ");
        let typed = mac.text();
        leave(&mac);
        assert_eq!((mac.text().as_str(), mac.question()), (text, None));
        assert_eq!(mac.tabs(), format!("post.md {name}"));
        mac.press("cmd-z");
        assert_eq!(mac.text(), text, "undo stays in this draft");
        assert_eq!(mac.file("post.md").unwrap(), POST);
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("post.md").unwrap(), typed);
        mac.press("cmd-1 cmd-z");
        assert_eq!(mac.text(), POST);
    }

    let mac = Mac::with_new_draft();
    mac.write("other.md", THEIRS);
    mac.open("other.md");
    assert_eq!(mac.tabs(), "[other.md]", "a draft with nothing in it goes");
}

#[test]
fn new_always_opens_another_tab() {
    type Prepare = fn(&Mac);
    let ways: [fn(&Mac); 3] = [
        |mac| mac.press("cmd-n"),
        |mac| mac.run(NewDraft),
        |mac| mac.click("new draft"),
    ];
    let before: [(&str, &str, Prepare); 4] = [
        ("", "Untitled", |_| {}),
        ("Bread", "Untitled", |mac| mac.type_text("Bread")),
        ("", "Untitled", |mac| {
            mac.type_text("Bread");
            mac.press("cmd-a backspace");
        }),
        (POST, "post.md", |mac| mac.open("post.md")),
    ];
    for has_folder in [false, true] {
        for (text, name, prepare) in before {
            for start_new in ways {
                let mac = if has_folder {
                    with_folder(&[("post.md", POST)])
                } else {
                    let mac = Mac::with_new_draft();
                    mac.write("post.md", POST);
                    mac
                };
                prepare(&mac);
                mac.app().run_until_parked();
                start_new(&mac);
                let new = if name == "Untitled" {
                    "Untitled 2"
                } else {
                    "Untitled"
                };
                assert_eq!(mac.tabs(), format!("{name} [{new}]"), "{text:?}");
                assert!(mac.is_in_text());
                mac.type_text("Salt");
                assert_eq!(mac.text(), "Salt");
                mac.press("cmd-1");
                assert_eq!(mac.text(), text, "the first draft stays as it is");
            }
        }
    }
}

#[test]
fn blank_tabs_have_their_own_numbers_and_leave_nothing_behind() {
    let mut mac = with_drafts(&THREE[..1]);
    mac.press("cmd-n cmd-n cmd-n");
    assert_eq!(mac.tabs(), "a.md Untitled Untitled 2 [Untitled 3]");
    mac.press("cmd-3 cmd-w");
    assert_eq!(mac.tabs(), "a.md Untitled [Untitled 3]");
    mac.press("cmd-n");
    assert_eq!(mac.tabs(), "a.md Untitled Untitled 3 [Untitled 2]");
    mac.write("b.md", "two");
    mac.open("b.md");
    assert_eq!(mac.tabs(), "a.md Untitled Untitled 3 [b.md]");
    mac.press("cmd-2");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.app_files("recovery"), [""; 0]);
    mac.press("cmd-q");
    assert_eq!(mac.question(), None);
    mac.check_is_closed();
    mac.launch();
    assert_eq!((mac.tabs().as_str(), mac.question()), ("[a.md] b.md", None));

    mac.press("cmd-n cmd-n");
    mac.type_text("Bread");
    mac.press("cmd-n");
    mac.wait(LONG_ENOUGH);
    mac.crash();
    mac.launch();
    mac.answer("starts with “Bread”", "Recover");
    assert_eq!(
        (mac.tabs().as_str(), mac.question()),
        ("a.md b.md [Untitled]", None)
    );
}

#[test]
fn closing_the_only_tab_leaves_an_empty_draft() {
    let ways: [fn(&Mac); 3] = [
        |mac| mac.press("cmd-w"),
        |mac| mac.run(CloseTab),
        |mac| mac.click("close tab 0"),
    ];
    for close in ways {
        let is_empty = |mac: &Mac| {
            assert_eq!((mac.tabs().as_str(), mac.question()), ("[Untitled]", None));
            assert_eq!((mac.text().as_str(), mac.state()), ("", "New draft"));
            assert!(mac.is_in_text());
            mac.press("cmd-z");
            assert_eq!(mac.text(), "", "nothing is left to undo");
        };

        let mut mac = Mac::with_post();
        mac.type_text("New: ");
        close(&mac);
        let typed = format!("# New: {}", &POST[2..]);
        assert_eq!(mac.file("post.md").unwrap(), typed);
        is_empty(&mac);
        mac.type_text("Salt");
        assert_eq!(mac.text(), "Salt");
        mac.press("cmd-a backspace cmd-q");
        mac.check_is_closed();
        mac.launch();
        is_empty(&mac);

        let mut mac = Mac::with_new_draft();
        mac.type_text("Bread");
        close(&mac);
        mac.answer("save this draft?", "Cancel");
        assert_eq!(
            (mac.text().as_str(), mac.tabs().as_str()),
            ("Bread", "[Untitled]")
        );
        close(&mac);
        mac.answer("save this draft?", "Don't Save");
        assert!(mac.has_copy("Bread"));
        is_empty(&mac);
        mac.wait(LONG_ENOUGH);
        mac.crash();
        mac.launch();
        is_empty(&mac);
        mac.type_text("Bread");
        mac.press("cmd-a backspace");
        close(&mac);
        is_empty(&mac);

        let draft = mac.read(|window, _| window.draft.entity_id());
        close(&mac);
        is_empty(&mac);
        let same = mac.read(|window, _| window.draft.entity_id());
        assert_eq!(same, draft, "an empty draft isn't replaced");
    }
}

#[test]
fn a_tab_closes_only_once_its_text_is_somewhere() {
    let closing = |text: &str| {
        let mac = Mac::with_new_draft();
        mac.write("other.md", THEIRS);
        mac.type_text(text);
        mac.open("other.md");
        mac.press("cmd-1 cmd-w");
        mac
    };
    let mac = closing("Bread");
    mac.answer("save this draft?", "Cancel");
    assert_eq!(
        (mac.text().as_str(), mac.tabs().as_str()),
        ("Bread", "[Untitled] other.md")
    );
    mac.press("cmd-w");
    mac.answer("save this draft?", "Save…");
    mac.choose("bread");
    assert_eq!(
        (mac.file("bread.md").unwrap().as_str(), mac.tabs().as_str()),
        ("Bread", "[other.md]")
    );
    let mac = closing("Bread");
    mac.answer("save this draft?", "Don't Save");
    assert!(mac.has_copy("Bread"));
    assert_eq!(mac.tabs(), "[other.md]");

    let mac = Mac::with_post();
    mac.write("other.md", THEIRS);
    mac.type_text("Good ");
    let typed = mac.text();
    mac.open("other.md");
    mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
    mac.press("cmd-1 cmd-w");
    mac.answer("“post.md” can't be saved", "Cancel");
    assert_eq!((mac.text(), mac.title().as_str()), (typed, "• post.md"));
    mac.type_text("old ");
    mac.set_problems(|_| {});
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
    mac.type_text("x");
    let typed = mac.text();
    mac.press("cmd-w");
    assert_eq!(mac.question(), None);
    assert_eq!(
        (mac.file("post.md").unwrap(), mac.tabs().as_str()),
        (typed, "[other.md]")
    );
}

#[test]
fn a_draft_that_cannot_be_opened_leaves_the_last_one() {
    let mac = Mac::with_new_draft();
    mac.type_text("Bread");
    mac.write("picture.md", b"\x89PNG\xff");
    mac.open("picture.md");
    assert_eq!(
        mac.problem(),
        "“picture.md” can't be opened: the file isn't UTF-8 text"
    );
    mac.open("missing.md");
    assert!(mac.problem().contains("“missing.md” can't be opened"));
    mac.press("cmd-o");
    mac.app().simulate_path_prompt_response(|_| None);
    mac.app().run_until_parked();
    assert_eq!((mac.text().as_str(), mac.question()), ("Bread", None));
    mac.type_text("!");
    assert_eq!(
        (mac.text().as_str(), mac.problem().as_str()),
        ("Bread!", "")
    );
}

#[test]
fn a_link_opens_the_file_it_leads_to() {
    let mac = Mac::with_post();
    std::os::unix::fs::symlink(mac.path("post.md"), mac.path("link.md")).unwrap();
    mac.type_text("Good ");
    let text = mac.text();
    for name in ["link.md", "post.md", "../blog/post.md", "POST.md"] {
        mac.open(name);
        mac.press("cmd-z");
        assert_eq!(mac.text(), POST, "{name}: it's still the same draft");
        mac.press("cmd-shift-z");
        assert_eq!(mac.text(), text);
    }
    mac.press("cmd-n");
    mac.open("link.md");
    assert_eq!(mac.tabs(), "[post.md]");
    mac.type_text("Very ");
    mac.press("cmd-s");
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
    assert!(mac.path("link.md").is_symlink());
}

/// Pliny crashed with this text in the post, or in a new draft, and in no file.
fn crashed(is_new: bool) -> (Mac, String) {
    let mut mac = if is_new {
        Mac::with_new_draft()
    } else {
        Mac::with_post()
    };
    mac.type_text("Good ");
    mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
    mac.wait(Duration::from_secs(2));
    let text = mac.text();
    mac.set_problems(|_| {});
    mac.crash();
    (mac, text)
}

#[test]
fn text_from_before_a_crash_is_recovered() {
    let (mut mac, text) = crashed(false);
    mac.launch();
    mac.answer("could save “post.md”\nThe file hasn't changed", "Recover");
    assert_eq!(
        (mac.text().as_str(), mac.title().as_str()),
        (text.as_str(), "• post.md")
    );
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), text);
    mac.type_text("x");
    mac.press("cmd-z cmd-z");
    assert_eq!(mac.text(), POST);

    let (mut mac, text) = crashed(false);
    mac.write("post.md", THEIRS);
    mac.launch();
    mac.answer("The file has changed since then", "Recover");
    assert_eq!(mac.text(), text);
    assert!(mac.has_copy(THEIRS));

    let (mut mac, text) = crashed(false);
    fs::remove_file(mac.path("post.md")).unwrap();
    mac.launch();
    mac.answer("The file is gone", "Recover");
    assert_eq!(
        (mac.text().as_str(), mac.title().as_str()),
        (text.as_str(), "• post.md")
    );
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md"), None);
    mac.press("cmd-s");
    mac.answer("is gone", "Create It Again");
    assert_eq!(mac.file("post.md").unwrap(), text);

    let (mut mac, text) = crashed(false);
    mac.set_problems(|it| it.reading = Some(FileError::NoPermission));
    mac.launch();
    mac.answer("can't be read now", "Recover");
    assert_eq!(mac.text(), text);

    let (mut mac, text) = crashed(true);
    mac.launch();
    mac.answer("It starts with “Good”", "Recover");
    assert_eq!(
        (mac.text().as_str(), mac.title().as_str()),
        (text.as_str(), "• Untitled")
    );
    mac.press("cmd-s");
    mac.choose("good");
    assert_eq!(mac.file("good.md").unwrap(), text);
    assert_eq!(mac.app_files("recovery"), [""; 0]);
}

#[test]
fn recovered_text_is_offered_once_after_quitting_again() {
    for is_new in [true, false] {
        let (mut mac, text) = crashed(is_new);
        mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
        mac.launch();
        mac.answer("Pliny closed before", "Recover");
        assert_eq!(mac.text(), text);
        mac.quit();
        assert!(mac.has_recovery_copy(&text));
        assert_eq!(mac.app_files("recovery").len(), 1);

        mac.set_problems(|_| {});
        mac.launch();
        mac.answer("Pliny closed before", "Recover");
        assert_eq!((mac.question(), mac.text()), (None, text));
    }
}

#[test]
fn text_from_before_a_crash_waits_for_an_answer() {
    for is_new in [false, true] {
        let (mut mac, text) = crashed(is_new);
        let unrecovered = if is_new {
            ("", "Untitled")
        } else {
            (POST, "post.md")
        };
        for _ in 0..2 {
            mac.launch();
            mac.answer("Pliny closed before", "Decide Later");
            assert_eq!((mac.text().as_str(), mac.title().as_str()), unrecovered);
            mac.press("cmd-q");
            mac.check_is_closed();
            assert!(mac.has_recovery_copy(&text));
        }
        mac.launch();
        mac.set_problems(|it| it.app_folder = Some(FileError::DiskFull));
        mac.answer("Pliny closed before", "Don't Recover");
        mac.answer("the disk is full", "Decide Later");
        mac.crash();
        assert!(mac.has_recovery_copy(&text));
        mac.set_problems(|_| {});
        mac.launch();
        mac.answer("Pliny closed before", "Don't Recover");
        assert!(mac.has_copy(&text));
        assert_eq!((mac.text().as_str(), mac.question()), (unrecovered.0, None));
        mac.press("cmd-q");
        mac.check_is_closed();
        mac.launch();
        assert_eq!(mac.question(), None);
    }
}

#[test]
fn a_recovery_that_fails_can_be_tried_again() {
    let (mut mac, text) = crashed(false);
    mac.launch();
    mac.set_problems(|it| it.app_folder = Some(FileError::DiskFull));
    mac.answer("post.md", "Recover");
    mac.answer("can't be recovered now", "Try Again");
    mac.set_problems(|_| {});
    mac.answer("can't be recovered now", "Try Again");
    assert_eq!(mac.text(), text);
}

#[test]
fn every_draft_from_before_a_crash_gets_its_question() {
    let (mut mac, first) = crashed(true);
    mac.launch();
    mac.answer("It starts with", "Decide Later");
    mac.type_text("Second");
    mac.wait(LONG_ENOUGH);
    mac.crash();
    mac.launch();
    mac.answer("“Second”. If you don't recover it, Pliny keeps it as a copy in its own folder. There's text of one more draft", "Don't Recover");
    mac.answer("“Good”", "Recover");
    assert_eq!(mac.text(), first);

    let (mut mac, text) = crashed(false);
    mac.launch();
    mac.answer("post.md", "Decide Later");
    mac.press("cmd-w cmd-q");
    mac.check_is_closed();
    mac.launch();
    mac.answer("post.md", "Decide Later");
    assert_eq!(mac.tabs(), "[Untitled]", "it isn't one of the last tabs");
    mac.type_text("Third");
    mac.open("post.md");
    mac.answer("could save “post.md”", "Recover");
    assert_eq!(
        (mac.text(), mac.tabs().as_str()),
        (text, "Untitled [post.md]")
    );
}

#[test]
fn a_crash_loses_at_most_two_seconds() {
    let mut mac = Mac::with_new_draft();
    let mut typed = Vec::new();
    for index in 0..100 {
        mac.type_text("a");
        typed.push(mac.text());
        mac.wait(Duration::from_millis(100));
        if index > 20 {
            assert!(
                typed
                    .iter()
                    .rev()
                    .take(20)
                    .any(|text| mac.has_recovery_copy(text))
            );
        }
    }
    mac.crash();
}

#[test]
fn a_quit_that_pliny_cannot_refuse_keeps_the_text() {
    let mut mac = Mac::with_post();
    mac.type_text("Good ");
    let text = mac.text();
    mac.quit();
    assert_eq!(mac.file("post.md").unwrap(), text);
    assert_eq!(mac.app_files("recovery"), [""; 0]);
    mac.write("post.md", THEIRS);
    mac.launch();
    assert_eq!(mac.question(), None);

    mac.press("cmd-n");
    mac.type_text("Good ");
    mac.compose("にほ");
    mac.quit();
    mac.launch();
    mac.answer("It starts with “Good にほ”", "Recover");
    assert_eq!(mac.text(), "Good にほ");

    let mut mac = Mac::with_post();
    mac.type_text("Good ");
    mac.set_problems(|it| it.writing = Some(FileError::DiskFull));
    mac.quit();
    assert!(mac.has_recovery_copy(&text));

    let (mut mac, mine) = conflicted();
    mac.type_text("x");
    let mine = mine.replace("old ", "old x");
    mac.quit();
    assert!(mac.has_recovery_copy(&mine));
    assert_eq!(mac.file("post.md").unwrap(), THEIRS);

    let mut mac = Mac::with_new_draft();
    mac.quit();
    assert_eq!(mac.app_files("recovery"), [""; 0]);
}

#[test]
fn a_quit_while_a_save_is_running_keeps_the_newest_text() {
    let mut mac = Mac::with_post();
    mac.type_text("Good ");
    mac.type_during("old ", DraftWindow::save);
    mac.quit();
    let text = format!("# Good old {}", &POST[2..]);
    assert_eq!(mac.file("post.md").unwrap(), text);
    assert_eq!(mac.app_files("recovery"), [""; 0]);
    mac.launch();
    assert_eq!(mac.question(), None);
}

#[test]
fn a_recovery_copy_is_there_before_the_time_to_quit_starts() {
    let mut mac = Mac::with_post();
    mac.type_text("Good ");
    let text = mac.text();
    let window = mac.window();
    mac.app().update(|cx| {
        let saving = window.update(cx, |window, _, cx| window.save_what_it_can(cx));
        drop(saving);
    });
    mac.crash();
    assert!(mac.has_recovery_copy(&text));
}

#[test]
fn text_typed_while_the_draft_closes_is_kept() {
    let text = format!("# Good {}", &POST[2..]);
    for act in [DraftWindow::close_tab, DraftWindow::close] {
        let mac = Mac::with_post();
        mac.type_during("Good ", act);
        mac.app().run_until_parked();
        assert_eq!(mac.file("post.md").unwrap(), text);

        let mac = Mac::with_post();
        let window = mac.window();
        mac.app().update(|cx| window.update(cx, act)).unwrap();
        mac.compose("Good ");
        assert_eq!(mac.file("post.md").unwrap(), text);
    }

    let mac = Mac::with_post();
    mac.write("other.md", THEIRS);
    let other = mac.path("other.md");
    mac.type_during("Good ", |window, view, cx| window.open(other, view, cx));
    mac.app().run_until_parked();
    assert_eq!(
        (mac.text().as_str(), mac.tabs().as_str()),
        (THEIRS, "post.md [other.md]")
    );
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), text);

    let (mut mac, recovered) = crashed(false);
    mac.launch();
    mac.app().simulate_prompt_answer("Recover");
    mac.type_during("Salt", |_, _, _| {});
    mac.app().run_until_parked();
    let copies = mac.app_files("copies");
    assert!(
        copies.iter().any(|copy| copy.contains("Salt")),
        "{copies:?}"
    );
    assert_eq!(mac.text(), recovered);
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), recovered);
    assert_eq!(mac.app_files("recovery"), [""; 0]);
}

#[test]
fn opening_an_open_draft_reads_it_again() {
    let mac = Mac::with_post();
    mac.press("cmd-n");
    mac.type_text("Bread");
    mac.write("post.md", THEIRS);
    mac.open("post.md");
    assert_eq!((mac.text().as_str(), mac.state()), (THEIRS, "Saved"));
    assert_eq!(mac.tabs(), "[post.md] Untitled");
}

#[test]
fn a_second_pliny_says_that_one_is_open() {
    let mut mac = Mac::with_new_draft();
    mac.type_text("Bread");
    mac.wait(LONG_ENOUGH);
    let try_for_a_while = |app: &TestAppContext| {
        assert_eq!(app.windows().len(), 0);
        for _ in 0..10 {
            app.executor().advance_clock(Duration::from_millis(100));
            app.run_until_parked();
        }
    };
    let second = mac.start();
    try_for_a_while(&second);
    let (message, _) = second.pending_prompt().unwrap();
    assert_eq!(message, "Pliny is already open");
    second.simulate_prompt_answer("Quit");
    second.run_until_parked();
    second.quit();
    drop(second);
    assert!(mac.has_recovery_copy("Bread"));
    let third = mac.start();
    try_for_a_while(&third);
    assert!(
        third.has_pending_prompt(),
        "the second one didn't end the lock"
    );
    drop(third);
    mac.crash();
    let next = mac.start();
    assert!(next.windows()[0].downcast::<DraftWindow>().is_some());
    mac.app = Some(next);
    mac.answer("“Bread”", "Recover");

    let next = mac.start();
    mac.crash();
    try_for_a_while(&next);
    assert!(
        next.windows()[0].downcast::<DraftWindow>().is_some(),
        "it waits for the last one"
    );
}

#[test]
fn pliny_opens_without_its_fonts_and_says_so() {
    let mut mac = Mac::new();
    mac.set_problems(|it| it.fonts = Some(FileError::DiskFull));
    mac.launch();
    assert!(
        mac.problem().contains("fonts can't be used"),
        "{}",
        mac.problem()
    );
    mac.type_text("Bread");
    assert_eq!(mac.text(), "Bread");
}

#[test]
fn the_fonts_are_in_the_app_folder() {
    // macOS uses the first file that has a font, and the ones in this test go away.
    text_system();
    let mac = Mac::new();
    let app_folder = mac.folder.path().join("app");
    let load = || load_fonts(&*mac.files, &app_folder);
    let is_there = |file: &FontFile| {
        let contents = fs::read(app_folder.join("fonts").join(file.path));
        contents.is_ok_and(|contents| contents == file.contents)
    };
    load().unwrap();
    assert!(fonts::FILES.iter().all(is_there));

    let written = || mac.files.written.lock().unwrap().len();
    let before = written();
    load().unwrap();
    assert_eq!(written(), before, "they're only written once");

    let place_of = |file: &FontFile| app_folder.join("fonts").join(file.path);
    let [first, .., last] = &fonts::FILES;
    fs::write(place_of(first), "not a font").unwrap();
    load().unwrap();
    assert!(fonts::FILES.iter().all(is_there));

    let folder = place_of(first).parent().unwrap().to_path_buf();
    fs::remove_dir_all(&folder).unwrap();
    fs::write(folder, "not a folder").unwrap();
    fs::remove_file(place_of(last)).unwrap();
    load().unwrap_err();
    assert!(is_there(last), "one problem doesn't stop the others");
}

#[test]
fn pliny_opens_without_its_folder_and_says_so() {
    let mut mac = Mac::new();
    fs::write(mac.folder.path().join("app"), "not a folder").unwrap();
    mac.launch();
    assert!(
        mac.problem().contains("a crash could lose text"),
        "{}",
        mac.problem()
    );
    mac.type_text("Bread");
    mac.press("cmd-s");
    mac.choose("bread");
    assert_eq!(mac.file("bread.md").unwrap(), "Bread");
}

#[test]
fn unfinished_text_is_never_lost() {
    for (close, left) in WAYS_OUT {
        let mut mac = Mac::with_post();
        mac.compose("にほ");
        assert_eq!(mac.title(), "post.md", "it isn't in the draft yet");
        close(&mac);
        assert_eq!(
            mac.file("post.md").unwrap(),
            format!("# にほ{}", &POST[2..])
        );
        mac.check_left(left);
    }
    let mut mac = Mac::with_new_draft();
    mac.type_text("Good ");
    mac.compose("にほ");
    mac.press("cmd-q");
    mac.answer("save this draft?", "Don't Save");
    assert!(mac.has_copy("Good にほ"));
    mac.check_is_closed();

    let mac = Mac::with_post();
    mac.compose("にほ");
    mac.write("post.md", THEIRS);
    mac.become_active();
    assert_eq!(mac.text(), THEIRS);
    mac.press("right");
    assert_eq!(mac.text(), format!("# にほ{}", &THEIRS[2..]));
}

#[test]
fn typing_after_a_pause_is_its_own_undo_step() {
    let mac = Mac::with_new_draft();
    mac.type_text("one");
    mac.wait(Duration::from_millis(500));
    mac.type_text(" two");
    mac.wait(Duration::from_millis(1100));
    mac.type_text(" three");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "one two");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "");
}

#[test]
fn a_command_that_cannot_run_says_so_until_the_next_move() {
    let mac = Mac::with_new_draft();
    mac.type_text("a");
    mac.press("cmd-alt-1 cmd-shift-8 enter");
    let table = "| a |\n| --- |\n| b |\n";
    mac.write("table.md", table);
    mac.open("table.md");
    mac.press("cmd-alt-1");
    assert_ne!(mac.problem(), "");
    assert_eq!(mac.text(), table);
    mac.press("right");
    assert_eq!(mac.problem(), "");
}

#[test]
fn every_shortcut_works_in_the_window() {
    let cases = [
        ("cmd-b", "⟦one⟧ two", "**one** two"),
        ("cmd-i", "⟦one⟧ two", "*one* two"),
        ("cmd-shift-x", "⟦one⟧ two", "~~one~~ two"),
        ("cmd-e", "⟦one⟧ two", "`one` two"),
        ("cmd-alt-1", "on⟦⟧e", "# one"),
        ("cmd-alt-2", "on⟦⟧e", "## one"),
        ("cmd-alt-3", "on⟦⟧e", "### one"),
        ("cmd-alt-4", "on⟦⟧e", "#### one"),
        ("cmd-alt-5", "on⟦⟧e", "##### one"),
        ("cmd-alt-6", "on⟦⟧e", "###### one"),
        ("cmd-alt-0", "# on⟦⟧e", "one"),
        ("cmd-shift-7", "on⟦⟧e", "1. one"),
        ("cmd-&", "on⟦⟧e", "1. one"),
        ("cmd-shift-8", "on⟦⟧e", "- one"),
        ("cmd-*", "on⟦⟧e", "- one"),
        ("cmd-shift-9", "on⟦⟧e", "> one"),
        ("cmd-(", "on⟦⟧e", "> one"),
        ("cmd-shift-l", "on⟦⟧e", "- [ ] one"),
        ("cmd-shift-u", "- [ ] on⟦⟧e", "- [x] one"),
        ("cmd-alt-c", "⟦one⟧", "```\none\n```"),
        ("cmd-k a enter", "⟦one⟧", "[one](a)"),
        ("tab", "- one\n- tw⟦⟧o", "- one\n  - two"),
        ("shift-tab", "- one\n  - tw⟦⟧o", "- one\n- two"),
        ("enter", "one⟦⟧two", "one\n\ntwo"),
        ("backspace", "one⟦⟧", "on"),
        ("shift-backspace", "one⟦⟧", "on"),
        ("ctrl-h", "one⟦⟧", "on"),
        ("delete", "⟦⟧one", "ne"),
        ("shift-delete", "⟦⟧one", "ne"),
        ("ctrl-d", "⟦⟧one", "ne"),
        ("alt-backspace", "one two⟦⟧", "one "),
        ("alt-shift-backspace", "one two⟦⟧", "one "),
        ("alt-delete", "⟦⟧one two", " two"),
        ("alt-shift-delete", "⟦⟧one two", " two"),
        ("cmd-backspace", "one two⟦⟧", ""),
        ("ctrl-k", "one⟦⟧ two", "one"),
        ("cmd-x", "⟦one⟧ two", " two"),
        ("cmd-a backspace", "one\n\ntw⟦⟧o", ""),
        ("cmd-a cmd-c right cmd-v", "one⟦⟧", "oneone"),
        ("x cmd-z", "one⟦⟧", "one"),
        ("x cmd-z cmd-shift-z", "one⟦⟧", "onex"),
        ("left x", "one⟦⟧", "onxe"),
        ("ctrl-b x", "one⟦⟧", "onxe"),
        ("right x", "⟦⟧one", "oxne"),
        ("ctrl-f x", "⟦⟧one", "oxne"),
        ("up x", "- one\n- two⟦⟧", "- onex\n- two"),
        ("ctrl-p x", "- one\n- two⟦⟧", "- onex\n- two"),
        ("down x", "- ⟦⟧one\n- two", "- one\n- xtwo"),
        ("ctrl-n x", "- ⟦⟧one\n- two", "- one\n- xtwo"),
        ("alt-left x", "one two⟦⟧", "one xtwo"),
        ("alt-right x", "⟦⟧one two", "onex two"),
        ("cmd-left x", "one two⟦⟧", "xone two"),
        ("cmd-right x", "⟦⟧one two", "one twox"),
        ("ctrl-a x", "one two⟦⟧", "xone two"),
        ("ctrl-e x", "⟦⟧one two", "one twox"),
        ("alt-up x", "one two⟦⟧", "xone two"),
        ("alt-down x", "⟦⟧one two", "one twox"),
        ("cmd-up x", "one\n\ntwo⟦⟧", "xone\n\ntwo"),
        ("cmd-down x", "⟦⟧one\n\ntwo", "one\n\ntwox"),
        ("pageup x", "one\n\ntwo⟦⟧", "xone\n\ntwo"),
        ("pagedown x", "⟦⟧one\n\ntwo", "one\n\ntwox"),
        ("home x", "one two⟦⟧", "one twox"),
        ("end x", "⟦⟧one two", "xone two"),
        ("shift-left x", "one⟦⟧", "onx"),
        ("shift-right x", "⟦⟧one", "xne"),
        ("shift-up x", "- one\n- two⟦⟧", "- onex"),
        ("shift-down x", "- ⟦⟧one\n- two", "- xtwo"),
        ("alt-shift-left x", "one two⟦⟧", "one x"),
        ("alt-shift-right x", "⟦⟧one two", "x two"),
        ("cmd-shift-left x", "one two⟦⟧", "x"),
        ("cmd-shift-right x", "⟦⟧one two", "x"),
        ("alt-shift-up x", "one two⟦⟧", "x"),
        ("alt-shift-down x", "⟦⟧one two", "x"),
        ("cmd-shift-up x", "one\n\ntwo⟦⟧", "x"),
        ("cmd-shift-down x", "⟦⟧one\n\ntwo", "x"),
        ("shift-pageup x", "one\n\ntwo⟦⟧", "x"),
        ("shift-pagedown x", "⟦⟧one\n\ntwo", "x"),
        ("shift-home x", "one\n\ntwo⟦⟧", "x"),
        ("shift-end x", "⟦⟧one\n\ntwo", "x"),
    ];
    let mac = Mac::with_new_draft();
    for (index, (keys, before, after)) in cases.into_iter().enumerate() {
        let start = before.find('⟦').unwrap();
        let end = before.find('⟧').unwrap() - '⟦'.len_utf8();
        let name = format!("{index}.md");
        mac.write(&name, before.replace(['⟦', '⟧'], ""));
        mac.open(&name);
        mac.select(start, end);
        mac.press(keys);
        assert_eq!(mac.text(), after, "{keys} in {before:?}");
    }
    mac.press("cmd-n");
    let mode = || {
        let mode =
            |window: &DraftWindow, cx: &gpui::App| window.editor(cx).read(cx).viewpoint().mode();
        mac.read(mode)
    };
    assert_eq!(mode(), ViewMode::Hidden);
    mac.press("cmd-/");
    assert_eq!(mode(), ViewMode::Faded);
    mac.press("cmd-n");
    assert_eq!(mode(), ViewMode::Faded, "the next draft looks the same");
    mac.press("cmd-/");
    assert_eq!(mode(), ViewMode::Hidden);
}

#[test]
fn the_clipboard_has_markdown_that_others_can_read() {
    let mac = Mac::with_new_draft();
    let clipboard = || mac.app().read_from_clipboard().unwrap().text().unwrap();
    mac.write("post.md", "a **bold phrase** here\n");
    mac.open("post.md");
    mac.select(4, 8);
    mac.press("cmd-c");
    assert_eq!(clipboard(), "**bold**");
    mac.press("right cmd-c cmd-x");
    assert_eq!(clipboard(), "**bold**");
    mac.press("cmd-right cmd-v");
    assert_eq!(mac.text(), "a **bold phrase** here**bold**\n");
    mac.press("cmd-a cmd-x");
    assert_eq!(
        (mac.text().trim(), clipboard().trim()),
        ("", "a **bold phrase** here**bold**")
    );
    mac.press("cmd-v");
    assert!(mac.text().starts_with("a **bold phrase** here**bold**"));

    let text = mac.text();
    let picture = ClipboardItem {
        entries: Vec::new(),
    };
    mac.app().write_to_clipboard(picture);
    mac.press("cmd-v");
    assert_eq!(mac.text(), text);
}

#[test]
fn the_menus_have_every_command_and_its_shortcut() {
    let mac = Mac::with_new_draft();
    let menus = mac.app().update(|cx| cx.get_menus().unwrap());
    let mut items = Vec::new();
    for menu in menus {
        let mut inside: Vec<_> = menu.items.into_iter().map(|item| ("", item)).collect();
        while !inside.is_empty() {
            let (submenu, item) = inside.remove(0);
            if let OwnedMenuItem::Submenu(menu) = item {
                let name = match menu.name.as_ref() {
                    "Appearance" => "Appearance, ",
                    "Planet" => "Planet, ",
                    "Find" => "Find, ",
                    name => panic!("{name}"),
                };
                let items = menu.items.into_iter().map(|item| (name, item));
                inside.splice(0..0, items);
            } else if let OwnedMenuItem::Action { name, action, .. } = item {
                let keys = mac.window_context().update(|window, cx| {
                    assert!(window.is_action_available(&*action, cx), "{name}");
                    let focused = window.focused(cx).unwrap();
                    let bindings = window.bindings_for_action_in(&*action, &focused);
                    let first = bindings.into_iter().next();
                    first.map(|it| it.keystrokes()[0].unparse(OperatingSystem::Mac))
                });
                items.push(format!(
                    "{}: {submenu}{name} {}",
                    menu.name,
                    keys.unwrap_or_default()
                ));
            }
        }
    }
    let expected = [
        "Pliny: Hide Pliny cmd-h",
        "Pliny: Hide Others alt-cmd-h",
        "Pliny: Show All ",
        "Pliny: Quit Pliny cmd-q",
        "File: New cmd-n",
        "File: Open… cmd-o",
        "File: Add Folder… cmd-shift-o",
        "File: Close Tab cmd-w",
        "File: Close Window cmd-shift-w",
        "File: Save cmd-s",
        "File: Save As… cmd-shift-s",
        "File: Rename… ",
        "Edit: Undo cmd-z",
        "Edit: Redo cmd-shift-z",
        "Edit: Cut cmd-x",
        "Edit: Copy cmd-c",
        "Edit: Paste cmd-v",
        "Edit: Paste and Match Style alt-cmd-shift-v",
        "Edit: Select All cmd-a",
        "Edit: Find, Find… cmd-f",
        "Edit: Find, Find and Replace… alt-cmd-f",
        "Edit: Find, Find Next cmd-g",
        "Edit: Find, Find Previous cmd-shift-g",
        "Insert: Footnote ",
        "Insert: Scene Break ",
        "Insert: Code Block alt-cmd-c",
        "Format: Bold cmd-b",
        "Format: Italic cmd-i",
        "Format: Strikethrough cmd-shift-x",
        "Format: Code cmd-e",
        "Format: Link… cmd-k",
        "Format: Remove Link ",
        "Format: Paragraph alt-cmd-0",
        "Format: Heading 1 alt-cmd-1",
        "Format: Heading 2 alt-cmd-2",
        "Format: Heading 3 alt-cmd-3",
        "Format: Heading 4 alt-cmd-4",
        "Format: Heading 5 alt-cmd-5",
        "Format: Heading 6 alt-cmd-6",
        "Format: Numbered List cmd-shift-7",
        "Format: Bulleted List cmd-shift-8",
        "Format: Task List cmd-shift-l",
        "Format: Check or Uncheck Task cmd-shift-u",
        "Format: Quote cmd-shift-9",
        "View: Show or Hide Markdown Symbols cmd-/",
        "View: Show or Hide Sidebar cmd-\\",
        "View: Enter or Leave Focus Mode cmd-shift-f",
        "View: Larger Text cmd-+",
        "View: Smaller Text cmd--",
        "View: Usual Text Size cmd-0",
        "View: Show View Options ",
        "View: Appearance, Light ",
        "View: Appearance, Dark ",
        "View: Appearance, Match System ",
        "View: Planet, Terra ",
        "View: Planet, Mars ",
        "View: Planet, Jupiter ",
        "View: Planet, Saturn ",
        "View: Planet, Uranus ",
        "View: Planet, Neptune ",
        "View: Planet, Pluto ",
        "View: Planet, Luna ",
        "View: Planet, Sea ",
        "View: Planet, Land ",
        "Window: Minimize cmd-m",
        "Window: Show Next Tab ctrl-tab",
        "Window: Show Previous Tab ctrl-shift-tab",
    ];
    assert_eq!(items, expected);
}

const DARK_LAND: Theme = Theme {
    appearance: Appearance::Dark,
    planet: Planet::Terra,
    side: Side::Land,
};

fn choose_dark_land(mac: &Mac) {
    mac.run(SetAppearance(Appearance::Dark));
    mac.run(SetPlanet(Planet::Mars));
    mac.run(SetSide(Side::Land));
}

#[test]
fn the_theme_is_chosen_in_the_menus_and_comes_back() {
    let mut mac = Mac::with_new_draft();
    assert_eq!(mac.checked(), ["Match System", "Terra", "Sea"]);
    mac.check_theme(Theme::default(), Shade::Light);

    mac.run(SetAppearance(Appearance::Dark));
    mac.run(SetPlanet(Planet::Mars));
    assert_eq!(mac.checked(), ["Dark", "Mars"]);
    let mars = Theme {
        planet: Planet::Mars,
        ..DARK_LAND
    };
    mac.check_theme(mars, Shade::Light);
    mac.run(SetSide(Side::Land));
    assert_eq!(mac.checked(), ["Dark", "Terra", "Land"]);
    mac.check_theme(DARK_LAND, Shade::Light);
    assert_eq!(mac.problem(), "");

    mac.press("cmd-q");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.checked(), ["Dark", "Terra", "Land"]);
    mac.check_theme(DARK_LAND, Shade::Light);
    mac.write("post.md", POST);
    mac.open("post.md");
    mac.check_theme(DARK_LAND, Shade::Light);
}

#[test]
fn a_theme_chosen_right_before_quitting_is_saved() {
    let mut mac = Mac::with_new_draft();
    mac.app().update(|cx| {
        cx.dispatch_action(&SetPlanet(Planet::Luna));
        cx.dispatch_action(&SetAppearance(Appearance::Dark));
    });
    mac.quit();
    mac.launch();
    assert_eq!(mac.checked(), ["Dark", "Luna"]);
}

#[test]
fn only_match_system_follows_the_system() {
    let mac = Mac::with_new_draft();
    let system_changes = |appearance| {
        let window = mac.window();
        mac.app()
            .update(|cx| {
                window.update(cx, |window, _, cx| {
                    window.appearance_changed(appearance, cx);
                })
            })
            .unwrap();
        mac.app().run_until_parked();
    };
    system_changes(WindowAppearance::Dark);
    mac.check_theme(Theme::default(), Shade::Dark);
    system_changes(WindowAppearance::Light);
    mac.check_theme(Theme::default(), Shade::Light);

    mac.run(SetAppearance(Appearance::Light));
    system_changes(WindowAppearance::Dark);
    mac.check_theme(Theme::default(), Shade::Light);
    mac.run(SetAppearance(Appearance::MatchSystem));
    mac.check_theme(Theme::default(), Shade::Dark);
}

#[test]
fn damaged_settings_give_defaults_and_are_kept() {
    let mut mac = Mac::new();
    let folder = mac.folder.path().join("app/settings");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("4.settings"), "pliny sett").unwrap();
    mac.write("post.md", POST);
    mac.launch();
    assert_eq!(mac.checked(), ["Match System", "Terra", "Sea"]);
    let problem = mac.problem();
    assert!(problem.contains("settings can't be used"), "{problem}");
    mac.open("post.md");
    mac.press("cmd-down");
    mac.type_text("Wait.");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("post.md").unwrap(), mac.text());

    choose_dark_land(&mac);
    assert_eq!(mac.problem(), "");
    let kept = fs::read_to_string(folder.join("4.settings"));
    assert_eq!(kept.unwrap(), "pliny sett");
    mac.press("cmd-q");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.checked(), ["Dark", "Terra", "Land"]);
    assert_eq!(mac.problem(), "");
}

#[test]
fn settings_that_cannot_be_saved_say_so_until_they_are() {
    let mut mac = Mac::with_new_draft();
    mac.set_problems(|it| it.app_folder = Some(FileError::DiskFull));
    choose_dark_land(&mac);
    let problem = "Your settings can't be saved: the disk is full";
    assert_eq!(mac.problem(), problem);
    mac.check_theme(DARK_LAND, Shade::Light);
    mac.press("right");
    assert_eq!(mac.problem(), problem);

    mac.set_problems(|_| {});
    mac.run(SetSide(Side::Land));
    assert_eq!(mac.problem(), "");
    mac.press("cmd-q");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.checked(), ["Dark", "Terra", "Land"]);
}

#[test]
fn the_draft_stays_as_it_is_when_the_theme_changes() {
    let mac = Mac::with_post();
    mac.select(2, 5);
    choose_dark_land(&mac);
    mac.press("cmd-b");
    assert_eq!(mac.text(), POST.replace("Rye", "**Rye**"));
    mac.press("cmd-z right");

    mac.compose("にほ");
    mac.run(SetPlanet(Planet::Pluto));
    assert_eq!(mac.text(), POST, "the text is still unfinished");
    mac.compose("にほん");
    mac.press("right");
    assert_eq!(mac.text(), POST.replace("Rye", "Ryeにほん"));
    mac.press("cmd-z");
    assert_eq!(mac.text(), POST);
}

#[test]
fn screen_readers_find_the_question_and_the_state() {
    let (mac, _) = conflicted();
    let tree = mac.accessibility_tree();
    for label in [
        "Another app changed this file too",
        "Keep mine",
        "Use theirs",
        "Save mine as another file",
        "Not saved",
        "Draft",
        "post.md",
        "10 words",
    ] {
        assert!(
            tree.contains(&format!("{label:?}")),
            "{label} isn't in {tree}"
        );
    }
}

#[test]
fn the_word_count_follows_the_text_and_the_selection() {
    let mac = Mac::with_new_draft();
    assert_eq!(mac.word_count(), "0 words");
    mac.type_text("Rye");
    assert_eq!(mac.word_count(), "1 word");
    mac.type_text(" bread");
    assert_eq!(mac.word_count(), "2 words");

    mac.write("post.md", POST);
    mac.press("cmd-s");
    mac.choose("mine.md");
    mac.open("post.md");
    assert_eq!(mac.word_count(), "8 words");
    mac.press("shift-alt-right shift-alt-right");
    assert_eq!(mac.word_count(), "2 of 8 words");
    mac.press("cmd-b");
    assert_eq!(mac.word_count(), "2 of 8 words");
    mac.press("cmd-/");
    assert_eq!(mac.word_count(), "2 of 8 words");
    mac.press("backspace");
    assert_eq!(mac.word_count(), "6 words");
    mac.press("cmd-z");
    assert_eq!(mac.word_count(), "2 of 8 words");
    mac.press("right");
    assert_eq!(mac.word_count(), "8 words");
    mac.press("cmd-z");
    assert_eq!(mac.text(), POST);

    mac.press("right");
    mac.write("post.md", THEIRS);
    mac.become_active();
    assert_eq!(mac.text(), THEIRS);
    assert_eq!(mac.word_count(), "10 words");
}

#[test]
fn typing_does_not_wait_for_the_word_count() {
    let mac = Mac::with_post();
    let window = mac.window();
    let count = || mac.read(|window, cx| window.draft.read(cx).word_count());
    mac.type_during("One two ", |_, _, _| {});
    assert_eq!(count(), Some(all(8)), "the last count stays until then");
    mac.app().update(|cx| {
        let editor = window.read(cx).unwrap().editor(cx);
        editor.update(cx, |editor, cx| {
            editor.run(&Command::Type("three ".into()), cx);
        });
    });
    mac.app().run_until_parked();
    assert_eq!(count(), Some(all(11)));
}

fn all(all: usize) -> WordCount {
    WordCount {
        all,
        selected: None,
    }
}

#[test]
fn long_word_counts_have_separators() {
    for (count, expected) in [
        (0, "0 words"),
        (1, "1 word"),
        (999, "999 words"),
        (1000, "1,000 words"),
        (12_345, "12,345 words"),
        (1_234_567, "1,234,567 words"),
    ] {
        assert_eq!(all(count).to_string(), expected);
    }
    let count = WordCount {
        all: 12_000,
        selected: Some(1200),
    };
    assert_eq!(count.to_string(), "1,200 of 12,000 words");
}

#[test]
fn a_long_problem_leaves_room_for_the_rest_of_the_row() {
    let mac = Mac::with_new_draft();
    let words = ClipboardItem::new_string("word ".repeat(1200));
    mac.app().write_to_clipboard(words);
    mac.press("cmd-v cmd-a");
    assert_eq!(mac.word_count(), "1,200 of 1,200 words");
    let tokens = mac.read(|window, _| window.tokens.clone());
    let beside = size(tokens.problem_beside_width, tokens.smallest_window.height);
    let names = [
        "a.md".to_owned(),
        "notes on rye bread and salt ".repeat(8),
        "b".repeat(230),
    ];
    for window_size in [tokens.smallest_window, beside, tokens.window_size] {
        let mut window = mac.window_context();
        window.simulate_resize(window_size);
        for name in &names {
            mac.open(name);
            let expected = format!("“{name}” can't be opened: the file or its folder is gone");
            assert_eq!(mac.problem(), expected);
            let mut bounds = |name| window.debug_bounds(name).unwrap();
            let (count, state) = (bounds("word count"), bounds("saved state"));
            let problem = bounds("problem");

            let inside = Bounds::new(Point::default(), window_size);
            for part in [count, state, problem] {
                assert_eq!(part.intersect(&inside), part, "{window_size:?}");
            }
            for (part, other) in [(count, state), (count, problem), (state, problem)] {
                assert!(!part.intersects(&other), "{part:?} {other:?}");
            }
            let row = tokens.small_text_size * 2.;
            assert!(count.size.height < row && state.size.height < row);
            let letters = expected.chars().count() as f32;
            let room = problem.size.width * (problem.size.height / row * 2.);
            assert!(room > tokens.small_text_size * 0.4 * letters, "{problem:?}");
        }
    }
}

const OTHER_DISPLAY: &str = "37D8832A-2D66-02CA-B9F7-8F30A301B230";

fn place(left: i32, top: i32, width: u32, height: u32) -> WindowPlace {
    WindowPlace {
        left,
        top,
        width,
        height,
        display: OTHER_DISPLAY.into(),
    }
}

#[test]
fn a_place_is_moved_only_as_far_as_the_screen_needs() {
    let area = |left, top, width, height| {
        Bounds::new(point(px(left), px(top)), size(px(width), px(height)))
    };
    let smallest = size(px(480.), px(360.));
    let screen = area(0., 25., 1440., 800.);
    for (place, expected) in [
        (place(100, 40, 900, 700), area(100., 40., 900., 700.)),
        (place(540, 125, 900, 700), area(540., 125., 900., 700.)),
        (place(2000, 1500, 900, 700), area(540., 125., 900., 700.)),
        (place(-300, -20, 900, 700), area(0., 25., 900., 700.)),
        (place(100, 40, 3000, 2000), screen),
        (place(100, 40, 0, 0), area(100., 40., 480., 360.)),
        (
            place(i32::MIN, i32::MAX, u32::MAX, u32::MAX),
            area(0., 25., 1440., 800.),
        ),
    ] {
        assert_eq!(fit(&place, smallest, screen), expected, "{place:?}");
    }
    let tiny = area(0., 0., 300., 200.);
    assert_eq!(fit(&place(5, 5, 900, 700), smallest, tiny), tiny);
}

#[test]
fn the_window_comes_back_where_it_was() {
    let mut mac = Mac::with_new_draft();
    let size_of = |mac: &Mac| mac.window_bounds().size;
    let tokens = mac.read(|window, _| window.tokens.clone());
    assert_eq!(size_of(&mac), tokens.window_size);
    mac.run(SetPlanet(Planet::Mars));

    let last = size(px(900.), px(700.));
    for width in [1000., 950., 900.] {
        mac.window_context()
            .simulate_resize(size(px(width), px(700.)));
        mac.wait(Duration::from_millis(300));
        assert!(!mac.app_files("settings")[0].contains("window: "));
    }
    mac.wait(Duration::from_millis(300));
    assert!(mac.app_files("settings")[0].contains(" 900 700 "));
    mac.crash();
    mac.launch();
    assert_eq!(size_of(&mac), last);
    assert_eq!(mac.checked(), ["Match System", "Mars"]);

    let last = size(px(800.), px(600.));
    mac.window_context().simulate_resize(last);
    mac.press("cmd-q");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(size_of(&mac), last, "it was closed right after a change");
}

#[test]
fn a_window_from_a_display_that_is_gone_opens_on_this_one() {
    let mut mac = Mac::new();
    let settings = Settings {
        window: Some(place(2500, 900, 1000, 700)),
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    mac.launch();
    let expected = Bounds::new(point(px(920.), px(380.)), size(px(1000.), px(700.)));
    assert_eq!(mac.window_bounds(), expected);
}

#[test]
fn moving_the_window_does_not_hide_settings_that_cannot_be_read() {
    let mut mac = Mac::new();
    let folder = mac.folder.path().join("app/settings");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("4.settings"), "pliny settings 2\n").unwrap();
    mac.launch();
    mac.window_context()
        .simulate_resize(size(px(900.), px(700.)));
    mac.wait(LONG_ENOUGH);
    assert!(mac.problem().contains("newer Pliny"), "{}", mac.problem());
    mac.press("cmd-q");
    mac.check_is_closed();
    assert_eq!(mac.app_files("settings"), ["pliny settings 2\n"]);

    mac.launch();
    mac.window_context()
        .simulate_resize(size(px(800.), px(600.)));
    mac.run(SetPlanet(Planet::Mars));
    mac.press("cmd-q");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.window_bounds().size, size(px(800.), px(600.)));
}

#[test]
fn the_tabs_move_over_in_full_screen() {
    let mac = Mac::with_post();
    let tokens = mac.read(|window, _| window.tokens.clone());
    let button = || mac.place_of("sidebar button").unwrap();
    let tabs = || mac.place_of("tabs").unwrap();
    let toggle = || {
        mac.window_context()
            .update(|window, _| window.toggle_fullscreen());
        mac.app().run_until_parked();
    };
    let beside_sidebar = tokens.sidebar_width + tokens.side_padding;
    assert_eq!(button().left(), tokens.system_buttons_width);
    assert_eq!(tabs().left(), beside_sidebar);
    toggle();
    assert_eq!(button().left(), tokens.side_padding);
    assert_eq!(tabs().left(), beside_sidebar);
    mac.press("cmd-\\");
    assert_eq!(button().left(), tokens.side_padding);
    assert_eq!(tabs().left(), button().right() + tokens.sidebar_button_gap);
    toggle();
    assert_eq!(button().left(), tokens.system_buttons_width);
    assert_eq!(tabs().left(), button().right() + tokens.sidebar_button_gap);
}

#[test]
fn a_post_is_written_from_an_empty_draft_to_the_end() {
    let mut mac = Mac::with_new_draft();
    mac.press("cmd-alt-1");
    mac.type_text("Rye bread for beginners\nMy first loaf was a ");
    mac.press("cmd-b");
    mac.type_text("brick");
    mac.press("cmd-b");
    mac.type_text(". 最初は失敗した。 This is what I do now 👍🏽");
    mac.press("enter cmd-alt-2");
    mac.type_text("What you need\n");
    mac.press("cmd-shift-8");
    mac.type_text("rye flour\nsalt\na jar");
    mac.wait(Duration::from_millis(1700));
    mac.type_text("\n\n");
    let link = "The [starter](https://example.com/starter) takes a week.";
    let copied = ClipboardItem::new_string(link.into());
    mac.app().write_to_clipboard(copied);
    mac.press("cmd-v");
    assert_eq!(mac.state(), "Not in a file yet");

    mac.press("cmd-s");
    mac.choose("rye");
    assert_eq!((mac.title().as_str(), mac.state()), ("rye.md", "Saved"));
    mac.type_text("\n");
    mac.press("cmd-shift-9");
    mac.type_text("Wet hands don't stick.");
    mac.wait(LONG_ENOUGH);
    mac.type_text(" Wrong words");
    mac.press("cmd-z");
    mac.press("cmd-/");
    mac.type_text("\n\nBake it for *an hour");
    mac.type_text("*.");
    mac.press("cmd-/");
    mac.wait(LONG_ENOUGH);
    let saved = mac.text();
    assert_eq!(mac.file("rye.md").unwrap(), saved);

    mac.type_text(" Let it cool");
    mac.wait(Duration::from_millis(950));
    mac.type_text(" first.");
    mac.wait(Duration::from_millis(600));
    let text = mac.text();
    assert_eq!(mac.file("rye.md").unwrap(), saved);
    mac.crash();

    mac.launch();
    mac.answer("could save “rye.md”", "Recover");
    assert_eq!(mac.text(), text);
    mac.press("cmd-down");
    mac.type_text(" Then eat.");
    mac.press("cmd-q");
    mac.check_is_closed();
    let expected = "# Rye bread for beginners\n\n\
        My first loaf was a **brick**. 最初は失敗した。 This is what I do now 👍🏽\n\n\
        ## What you need\n\n\
        - rye flour\n- salt\n- a jar\n\n\
        The [starter](https://example.com/starter) takes a week.\n\n\
        > Wet hands don't stick.\n\n\
        Bake it for *an hour*. Let it cool first. Then eat.";
    assert_eq!(mac.file("rye.md").unwrap(), expected);
    assert_eq!(mac.app_files("recovery"), [""; 0]);
}

impl Mac {
    /// Opens a draft that has the selection in `⟦⟧`.
    fn with_draft(draft: &str) -> Self {
        let mac = Self::with_new_draft();
        let start = draft.find('⟦').unwrap();
        let end = draft.find('⟧').unwrap() - '⟦'.len_utf8();
        mac.write("post.md", draft.replace(['⟦', '⟧'], ""));
        mac.open("post.md");
        mac.select(start, end);
        mac
    }

    /// The draft with its selection in `⟦⟧`.
    fn marked(&self) -> String {
        let selection = self.read(|window, cx| window.editor(cx).read(cx).viewpoint().selection());
        let mut text = self.text();
        text.insert(selection.end().offset, '⟧');
        text.insert(selection.start().offset, '⟦');
        text
    }

    /// Where something is in the window, if it shows.
    fn place_of(&self, name: &'static str) -> Option<Bounds<Pixels>> {
        let mut window = self.window_context();
        window.update(|window, cx| window.draw(cx).clear(cx));
        window.debug_bounds(name)
    }

    fn click(&self, name: &'static str) {
        let place = self.place_of(name).unwrap_or_else(|| panic!("no {name}"));
        self.click_at(place.center(), 1);
    }

    fn click_at(&self, position: Point<Pixels>, click_count: usize) {
        let mut window = self.window_context();
        window.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position,
            click_count,
            ..MouseDownEvent::default()
        });
        window.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position,
            click_count,
            ..MouseUpEvent::default()
        });
        self.app().run_until_parked();
    }

    fn is_in_text(&self) -> bool {
        let window = self.window();
        self.app().update(|cx| {
            let view = window.update(cx, |view, window, cx| view.is_in_editor(window, cx));
            view.unwrap()
        })
    }

    fn accessibility_tree(&self) -> String {
        let mut window = self.window_context();
        window.simulate_accessibility_activation();
        window.update(|window, cx| window.draw(cx).clear(cx));
        window.update(|window, _| window.debug_a11y_tree_json().unwrap())
    }

    /// The style that the toolbar names, and which of its buttons are on, as a screen reader gets
    /// them.
    fn tools(&self) -> String {
        let tree = self.accessibility_tree();
        let style = described(&tree, "Paragraph style");
        let style = style.split("\"value\": \"").nth(1).unwrap();
        let mut tools = vec![style.split('"').next().unwrap()];
        for (name, _) in TOGGLES {
            if described(&tree, name).contains("\"toggled\": \"True\"") {
                tools.push(name);
            }
        }
        tools.join(", ")
    }

    fn is_dimmed(&self, name: &str) -> bool {
        described(&self.accessibility_tree(), name).contains("Unavailable")
    }
}

/// What a screen reader gets about the first element with a label.
fn described<'a>(tree: &'a str, label: &str) -> &'a str {
    let label = format!("\"label\": {label:?}");
    let parts = tree.split("\"aria\": ").skip(1);
    let mut parts = parts.map(|part| part.split("\n    }").next().unwrap());
    let part = parts.find(|part| part.contains(&label));
    part.unwrap_or_else(|| panic!("{label} isn't in {tree}"))
}

const TOGGLES: [(&str, &str); 6] = [
    ("Bold", "toolbar Bold"),
    ("Italic", "toolbar Italic"),
    ("Strikethrough", "toolbar Strikethrough"),
    ("Bulleted list", "toolbar Bulleted list"),
    ("Numbered list", "toolbar Numbered list"),
    ("Task list", "toolbar Task list"),
];

#[test]
fn the_toolbar_shows_what_the_text_has() {
    for (draft, tools) in [
        ("one ⟦⟧two", "Text"),
        ("one **tw⟦⟧o**", "Text, Bold"),
        ("***⟦one⟧***", "Text, Bold, Italic"),
        ("**⟦one** two⟧", "Text"),
        ("~~on⟦⟧e~~", "Text, Strikethrough"),
        ("- on⟦⟧e", "Text, Bulleted list"),
        ("1. on⟦⟧e", "Text, Numbered list"),
        ("- [ ] on⟦⟧e", "Text, Task list"),
        ("1. [x] on⟦⟧e", "Text, Numbered list, Task list"),
        ("- ⟦one\n\ntwo⟧", "Text"),
        ("## on⟦⟧e", "Heading 2"),
        ("##### on⟦⟧e", "Heading 5"),
        ("> on⟦⟧e", "Quote"),
        ("> # on⟦⟧e", "Heading 1"),
        ("> - on⟦⟧e", "Quote, Bulleted list"),
        ("# ⟦one\n\ntwo⟧", "Mixed"),
        ("```\non⟦⟧e\n```", "No style"),
    ] {
        assert_eq!(Mac::with_draft(draft).tools(), tools, "{draft}");
    }

    let mac = Mac::with_draft("one ⟦⟧two");
    mac.press("cmd-b");
    assert_eq!(mac.tools(), "Text, Bold");
    mac.press("cmd-i cmd-b");
    assert_eq!(mac.tools(), "Text, Italic");
    mac.press("left");
    assert_eq!(mac.tools(), "Text");
    mac.open("post.md");
    mac.write("post.md", "# one two");
    mac.become_active();
    assert_eq!(mac.tools(), "Heading 1", "another app changed the text");
}

#[test]
fn a_click_on_a_tool_leaves_the_text_as_a_shortcut_does() {
    let expected = [
        ("**⟦one⟧** two", "Text, Bold"),
        ("*⟦one⟧* two", "Text, Italic"),
        ("~~⟦one⟧~~ two", "Text, Strikethrough"),
        ("- ⟦one⟧ two", "Text, Bulleted list"),
        ("1. ⟦one⟧ two", "Text, Numbered list"),
        ("- [ ] ⟦one⟧ two", "Text, Task list"),
    ];
    for ((_, button), (draft, tools)) in TOGGLES.into_iter().zip(expected) {
        let mac = Mac::with_draft("⟦one⟧ two");
        mac.click(button);
        assert_eq!(
            (mac.marked().as_str(), mac.tools().as_str()),
            (draft, tools)
        );
        assert!(mac.is_in_text());
        mac.click(button);
        assert_eq!(mac.marked(), "⟦one⟧ two");
        assert_eq!(mac.tools(), "Text");
    }

    let mac = Mac::with_draft("- [x] on⟦⟧e");
    mac.click("toolbar Bulleted list");
    assert_eq!(mac.marked(), "- on⟦⟧e");
    assert_eq!(mac.tools(), "Text, Bulleted list");

    let mac = Mac::with_draft("one⟦⟧");
    mac.click("toolbar Bold");
    mac.type_text(" two");
    assert_eq!(mac.marked(), "one **two⟦⟧**");

    let mac = Mac::with_draft("```\non⟦⟧e\n```");
    mac.click("toolbar Bold");
    assert_eq!(mac.problem(), "Markdown can't format this selection");
}

#[test]
fn undo_and_redo_are_dimmed_when_there_is_nothing_for_them() {
    let mac = Mac::with_draft("one⟦⟧");
    let dimmed = || (mac.is_dimmed("Undo"), mac.is_dimmed("Redo"));
    assert_eq!(dimmed(), (true, true));
    mac.click("toolbar Undo");
    assert!(mac.is_in_text());
    mac.type_text("x");
    assert_eq!(dimmed(), (false, true));
    mac.click("toolbar Undo");
    assert_eq!((mac.text().as_str(), dimmed()), ("one", (true, false)));
    mac.click("toolbar Redo");
    assert_eq!((mac.text().as_str(), dimmed()), ("onex", (false, true)));
}

#[test]
fn the_toolbar_leaves_unfinished_text_alone_until_a_command_runs() {
    let mac = Mac::with_draft("one ⟦⟧");
    let is_composing = || mac.read(|window, cx| window.editor(cx).read(cx).is_composing());
    mac.compose("にほ");
    mac.click("style");
    mac.press("escape");
    assert!(is_composing() && mac.is_in_text());
    assert_eq!(mac.text(), "one ");
    mac.click("toolbar Bulleted list");
    assert!(!is_composing());
    assert_eq!(mac.marked(), "- one にほ⟦⟧");
}

#[test]
fn the_style_menu_works_with_the_mouse_and_the_keys() {
    let mac = Mac::with_draft("on⟦⟧e\n\ntwo");
    mac.click("style");
    assert!(mac.is_in_text());
    assert!(mac.place_of("menu Heading 4").is_none());
    mac.click("menu Heading 2");
    assert_eq!(mac.marked(), "## on⟦⟧e\n\ntwo");
    assert!(mac.place_of("style menu").is_none() && mac.is_in_text());

    mac.click("style");
    mac.press("up up up enter");
    assert_eq!(mac.marked(), "> on⟦⟧e\n\ntwo");
    mac.press("cmd-z");
    assert_eq!(mac.marked(), "## on⟦⟧e\n\ntwo", "it takes one undo");

    mac.press("f6 enter");
    assert!(!mac.is_in_text());
    let focused = "\"active_descendant_focus\": null";
    assert!(!mac.accessibility_tree().contains(focused));
    mac.press("escape");
    assert!(mac.place_of("style menu").is_none() && !mac.is_in_text());
    mac.press("enter down enter");
    assert_eq!(mac.marked(), "### on⟦⟧e\n\ntwo");
    assert!(mac.is_in_text());

    mac.click("style");
    mac.click("menu Heading 3");
    assert_eq!(mac.marked(), "### on⟦⟧e\n\ntwo", "it's this one already");

    mac.click("style");
    let far = mac.place_of("word count").unwrap().center();
    mac.click_at(far, 1);
    assert!(mac.place_of("style menu").is_none() && mac.is_in_text());
    mac.click("style");
    mac.type_text("x");
    assert!(mac.place_of("style menu").is_none());
    assert_eq!(mac.marked(), "### onx⟦⟧e\n\ntwo");
}

#[test]
fn a_small_heading_is_in_the_style_menu_only_while_the_cursor_is_in_it() {
    let mac = Mac::with_draft("##### on⟦⟧e");
    mac.click("style");
    assert!(mac.place_of("menu Heading 5").is_some());
    assert!(mac.place_of("menu Heading 4").is_none());
    mac.click("menu Text");
    assert_eq!(mac.marked(), "on⟦⟧e");
}

#[test]
fn f6_goes_around_the_bars_and_back_to_the_text() {
    let mac = Mac::with_draft("⟦one⟧ two");
    mac.press("f6 right right enter");
    assert_eq!(mac.marked(), "*⟦one⟧* two");
    assert!(mac.is_in_text());
    mac.press("f6 left space");
    assert_eq!(
        mac.marked(),
        "⟦one⟧ two",
        "redo is dimmed, so undo is the last"
    );
    mac.press("f6 tab shift-tab shift-tab enter");
    assert_eq!(mac.marked(), "*⟦one⟧* two");
    mac.press("f6 f6");
    assert!(!mac.is_in_text());
    mac.press("f6");
    assert!(!mac.is_in_text());
    mac.press("escape");
    assert!(mac.is_in_text());
    mac.press("f6 f6 f6 f6");
    assert!(mac.is_in_text());
    mac.press("cmd-\\ f6 f6");
    assert!(!mac.is_in_text(), "it's on the View button");
    mac.press("f6");
    assert!(mac.is_in_text(), "the sidebar is hidden");
    mac.press("cmd-\\ f6 tab escape");
    assert!(mac.is_in_text());

    let (mac, mine) = conflicted();
    mac.press("f6 f6 tab enter x");
    let bold = format!("{}**x**{}", &mine[..11], &mine[11..]);
    assert_eq!(mac.text(), bold);
    assert!(mac.has_conflict());
    mac.press("f6 f6 f6 f6");
    assert!(!mac.is_in_text());
    mac.press("f6");
    assert!(mac.is_in_text());
}

#[test]
fn the_toolbar_fits_the_smallest_window() {
    let mac = Mac::with_draft("one⟦⟧");
    let tokens = mac.read(|window, _| window.tokens.clone());
    mac.type_text("x");
    for window_size in [tokens.smallest_window, tokens.window_size] {
        mac.window_context().simulate_resize(window_size);
        let mut end = px(0.);
        let buttons = TOGGLES.map(|(_, button)| button);
        let ends = ["insert", "toolbar Undo", "toolbar Redo"];
        let buttons = buttons
            .into_iter()
            .take(3)
            .chain(["toolbar Link"])
            .chain(buttons.into_iter().skip(3));
        for name in ["style"].into_iter().chain(buttons).chain(ends) {
            let place = mac.place_of(name).unwrap();
            assert!(place.left() >= end, "{name} is over the one before it");
            assert!(place.size.width >= tokens.tool_size);
            end = place.right();
        }
        assert!(end <= window_size.width - tokens.side_padding);

        mac.click("style");
        let menu = mac.place_of("style menu").unwrap();
        let window = Bounds::new(Point::default(), window_size);
        assert_eq!(menu.intersect(&window), menu);
        mac.press("escape");
    }
}

#[test]
fn the_link_field_makes_edits_and_removes_links() {
    let mac = Mac::with_draft("The ⟦starter⟧ takes a week");
    mac.press("cmd-k");
    assert!(mac.place_of("link field").is_some() && !mac.is_in_text());
    assert!(mac.place_of("remove link").is_none());
    mac.type_text("https://example.com");
    mac.press("enter");
    assert_eq!(
        mac.marked(),
        "The [⟦starter⟧](https://example.com) takes a week"
    );
    assert!(mac.place_of("link field").is_none() && mac.is_in_text());

    mac.press("left cmd-k");
    mac.type_text("a.md");
    mac.press("enter");
    assert_eq!(
        mac.text(),
        "The [starter](a.md) takes a week",
        "the address was selected"
    );
    mac.press("cmd-z");
    assert_eq!(
        mac.text(),
        "The [starter](https://example.com) takes a week"
    );

    mac.press("cmd-k");
    mac.type_text("b.md");
    mac.press("escape");
    assert_eq!(
        mac.text(),
        "The [starter](https://example.com) takes a week"
    );
    assert!(mac.place_of("link field").is_none() && mac.is_in_text());

    mac.click("toolbar Link");
    mac.click("remove link");
    assert_eq!(mac.text(), "The starter takes a week");
    assert!(mac.is_in_text());

    let mac = Mac::with_draft("See ⟦⟧");
    mac.press("cmd-k");
    mac.type_text("https://example.com");
    mac.press("enter");
    assert_eq!(
        mac.marked(),
        "See [https://example.com⟦⟧](https://example.com)"
    );
    mac.type_text(" now");
    assert_eq!(
        mac.text(),
        "See [https://example.com](https://example.com) now"
    );

    let mac = Mac::with_draft("```\non⟦e⟧\n```");
    mac.press("cmd-k");
    mac.type_text("a.md");
    mac.press("enter");
    assert_eq!(mac.problem(), "Markdown can't format this selection");
}

#[test]
fn the_link_field_shows_when_the_selection_fills_the_page_or_is_out_of_sight() {
    let long = "One paragraph that goes on for a while. ".repeat(20) + "\n\n";
    let draft = format!("⟦⟧{}", long.repeat(30));
    let inside = |mac: &Mac| {
        let field = mac.place_of("link field").unwrap();
        let window = Bounds::new(Point::default(), mac.window_bounds().size);
        assert_eq!(field.intersect(&window), field);
    };

    let mac = Mac::with_draft(&draft);
    mac.press("cmd-a cmd-k");
    inside(&mac);
    mac.type_text("a.md");
    mac.press("enter");
    assert!(mac.text().starts_with("[One paragraph"));

    let mac = Mac::with_draft(&draft);
    mac.scroll(-4000.);
    mac.press("cmd-k");
    inside(&mac);
    let editor = mac.read(|window, cx| window.editor(cx));
    let cursor = mac
        .app()
        .update(|cx| editor.update(cx, |editor, _| editor.cursor_box()));
    assert!(cursor.is_some(), "the cursor is in sight");
}

#[test]
fn link_and_task_commands_say_what_is_missing() {
    let mac = Mac::with_draft("One [tw⟦⟧o](a.md)");
    mac.press("cmd-k enter");
    assert_eq!(mac.text(), "One [two](a.md)");
    assert_eq!(mac.problem(), "", "the address didn't change");

    let mac = Mac::with_draft("On⟦⟧e");
    mac.press("cmd-shift-u");
    assert_eq!(mac.problem(), "There's no task here");
    let window = mac.window();
    mac.app()
        .update(|cx| {
            window.update(cx, |view, window, cx| {
                view.remove_link(&RemoveLink, window, cx)
            })
        })
        .unwrap();
    assert_eq!(mac.problem(), "There's no link here");
}

#[test]
fn the_selection_bar_has_a_link_button() {
    let mac = Mac::with_draft("⟦one⟧ two");
    mac.wait(SELECTION_PAUSE);
    mac.click("selection Link");
    mac.type_text("a.md");
    mac.press("enter");
    assert_eq!(mac.marked(), "[⟦one⟧](a.md) two");
}

#[test]
fn the_insert_menu_puts_in_footnotes_scene_breaks_and_code() {
    for (row, after) in [
        ("insert Footnote", "One[^1] two\n\n[^1]: ⟦⟧"),
        ("insert Scene Break", "One\n\n***\n\n⟦⟧ two"),
        ("insert Code Block", "One\n\n```\n⟦⟧```\n\ntwo"),
    ] {
        let mac = Mac::with_draft("One⟦⟧ two");
        mac.click("insert");
        mac.click(row);
        assert_eq!(mac.marked(), after, "{row}");
        assert!(mac.is_in_text());
    }
    let mac = Mac::with_draft("One⟦⟧");
    mac.click("insert");
    mac.press("down down enter");
    assert_eq!(mac.marked(), "One\n\n```\n⟦⟧```");
}

#[test]
fn a_tooltip_names_the_tool_and_its_shortcut() {
    let mac = Mac::with_draft("one⟦⟧");
    let place = mac.place_of("toolbar Bulleted list").unwrap();
    let none = Modifiers::default();
    mac.window_context()
        .simulate_mouse_move(place.center(), None, none);
    mac.wait(Duration::from_secs(1));
    assert!(mac.place_of("tooltip").is_some());
}

/// Presses the mouse, moves it and lets go, all within a moment.
fn drag(mac: &Mac, from: Point<Pixels>, to: Point<Pixels>, check: impl FnOnce()) {
    let none = Modifiers::default();
    let mut window = mac.window_context();
    window.simulate_mouse_down(from, MouseButton::Left, none);
    window.simulate_mouse_move(to, MouseButton::Left, none);
    check();
    window.simulate_mouse_up(to, MouseButton::Left, none);
}

#[test]
fn selected_text_gets_a_bar_once_the_writer_is_done_selecting() {
    let mac = Mac::with_draft(&format!("⟦⟧{}", "one two three\n\n".repeat(4)));
    let bar = || mac.place_of("selection bar");
    let boxes = || {
        let editor = mac.read(|window, cx| window.editor(cx));
        let mut window = mac.window_context();
        window.update(|_, cx| editor.update(cx, |editor, _| editor.selection_boxes()))
    };
    mac.press("shift-right");
    assert!(bar().is_none(), "the writer can still be selecting");
    mac.wait(SELECTION_PAUSE);
    assert!(bar().is_some());
    mac.press("shift-right");
    assert!(bar().is_none());
    mac.wait(SELECTION_PAUSE);
    assert!(bar().is_some());
    mac.press("escape");
    assert!(bar().is_none());
    mac.wait(LONG_ENOUGH);
    assert!(bar().is_none());
    assert!(mac.marked().starts_with("⟦on⟧e"));

    mac.press("alt-shift-down alt-shift-down");
    mac.wait(SELECTION_PAUSE);
    let last = *boxes().last().unwrap();
    let from = point(last.left() + px(2.), last.center().y);
    let to = from + point(px(60.), px(0.));
    drag(&mac, from, to, || {
        mac.wait(LONG_ENOUGH);
        assert!(bar().is_none(), "the button is still down");
    });
    let shown = bar().unwrap();
    assert!(boxes().iter().all(|part| !part.intersects(&shown)));

    mac.click("selection Bold");
    assert!(mac.text().contains("**"));
    assert!(bar().is_some() && mac.is_in_text());
    mac.click("selection Bold");
    assert!(!mac.text().contains("**"));

    for clicks in 1..=3 {
        mac.click_at(from, clicks);
    }
    let paragraph = mac.marked();
    assert!(paragraph.contains("⟦one two three⟧"), "{paragraph}");
    mac.wait(SELECTION_PAUSE);
    assert!(bar().is_some());
    mac.type_text("x");
    assert!(bar().is_none());
    mac.press("cmd-z");
    mac.wait(SELECTION_PAUSE);
    assert!(bar().is_none(), "undo isn't selecting");

    mac.press("cmd-a");
    mac.wait(SELECTION_PAUSE);
    assert!(bar().is_some());
    mac.compose("に");
    assert!(bar().is_none());
    mac.compose("");
    mac.press("f6");
    assert!(bar().is_none());
}

#[test]
fn the_selection_bar_follows_the_page() {
    let mac = Mac::with_draft(&format!("one\n\n⟦two⟧{}", "\n\nthree".repeat(60)));
    mac.wait(SELECTION_PAUSE);
    let before = mac.place_of("selection bar").unwrap();
    let page = mac.place_of("word count").unwrap();
    let scroll = |distance: f32| {
        mac.window_context().simulate_event(ScrollEvent {
            position: point(page.right(), before.bottom() + px(200.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(distance))),
            ..ScrollEvent::default()
        });
    };
    scroll(-20.);
    let after = mac.place_of("selection bar").unwrap();
    assert_eq!(after.top(), before.top() - px(20.));
    scroll(-2000.);
    assert!(mac.place_of("selection bar").is_none());
    scroll(2020.);
    assert_eq!(mac.place_of("selection bar"), Some(before));
}

#[test]
fn a_selection_bar_is_beside_the_text_and_inside_the_page() {
    let area = |left, top, width, height| {
        Bounds::new(point(px(left), px(top)), size(px(width), px(height)))
    };
    let page = area(0., 100., 500., 300.);
    let place = |rows: &[Bounds<Pixels>]| {
        let bar = size(px(80.), px(40.));
        place_beside(rows, bar, page, px(8.), px(10.))
    };
    let at = |left, top| Some(point(px(left), px(top)));
    for (rows, expected) in [
        (vec![area(200., 200., 40., 30.)], at(180., 152.)),
        (vec![area(200., 148., 40., 30.)], at(180., 100.)),
        (vec![area(200., 147., 40., 30.)], at(180., 185.)),
        (vec![area(0., 200., 10., 30.)], at(10., 152.)),
        (vec![area(490., 200., 10., 30.)], at(410., 152.)),
        (
            vec![area(300., 110., 200., 30.), area(0., 140., 100., 30.)],
            at(10., 178.),
        ),
        (vec![area(0., 90., 500., 263.)], None),
        (vec![], None),
    ] {
        assert_eq!(place(&rows), expected, "{rows:?}");
    }
}

const DRAFT: &str = "# Rye bread for beginners\n\nMy first loaf was a **brick**. The \
    [starter](https://example.com/starter) takes a week, and nothing about it is *hard*.\n\n\
    ## What you need\n\n- rye flour\n- salt\n- a jar\n\n> Wet hands don't stick.\n\n\
    Bake it for an hour and let it cool.\n";

/// Tasks, nested in one another, a scene break, an address shown as a link, code and a footnote.
const BLOCKS: &str = "# Rye bread for beginners\n\n- [x] Feed the starter\n- [ ] Mix the \
    dough[^1]\n  - [ ] Let it rest\n\n***\n\nThere's more at <https://example.com/rye>.\n\n\
    ```\nflour = 500 g\nwater = 400 g\n```\n\n[^1]: The night before.\n";

/// How much a pixel's color can differ before it counts as another color.
const COLOR_TOLERANCE: u8 = 24;

/// How many pixels in a square of 32 by 32 can be another color, because versions of macOS smooth
/// letters differently.
const PIXEL_TOLERANCE: usize = 100;

/// The page in hidden mode, in faded mode with a conflict and a problem, the same in dark, and the
/// smallest window with all of that. Then the style menu, the bar on selected text, tabs, with a
/// problem in one that doesn't show, the sidebar with a folder, a window that's too low for the
/// planet below it, a draft's name as a field, and what the View button and the planet open. Then
/// focus mode while the writer types, with the tools back, and with a draft that can't be saved.
/// Then misspelled words with the menu on one of them. Then the bar that finds and replaces, also
/// in focus mode. Last, tasks and the other blocks, the field for a link's address and the Insert
/// menu.
#[test]
fn looks_the_same_as_its_screenshots() {
    let tokens = WindowTokens::new(Theme::default(), Shade::Light, Reading::default());
    let (usual, smallest) = (tokens.window_size, tokens.smallest_window);
    let (hidden, faded) = (ViewMode::Hidden, ViewMode::Faded);
    let (light, dark) = (Appearance::Light, Appearance::Dark);
    for (name, mode, appearance, window_size, selected) in [
        ("Hidden", hidden, light, usual, None),
        ("Faded", faded, light, usual, None),
        ("Dark", hidden, dark, usual, Some("takes a week")),
        ("DarkFaded", faded, dark, usual, None),
        ("Small", faded, light, smallest, None),
        ("StyleMenu", hidden, light, usual, Some("What you need")),
        ("DarkStyleMenu", hidden, dark, usual, Some("What you need")),
        ("SelectionBar", hidden, light, usual, Some("brick")),
        ("DarkSelectionBar", hidden, dark, usual, Some("brick")),
        ("Tabs", hidden, light, usual, None),
        ("DarkTabs", hidden, dark, usual, None),
        ("ManyTabs", hidden, light, usual, None),
        ("DarkManyTabs", hidden, dark, usual, None),
        ("SmallManyTabs", hidden, light, smallest, None),
        ("Sidebar", hidden, light, usual, Some("starter")),
        ("DarkSidebar", hidden, dark, usual, Some("rye flour")),
        ("SmallSidebar", hidden, light, smallest, Some("starter")),
        ("LowSidebar", hidden, light, size(px(1100.), px(700.)), None),
        ("SidebarRename", hidden, light, usual, None),
        ("DarkSidebarRename", hidden, dark, usual, None),
        ("SidebarNewFolder", hidden, light, usual, None),
        ("ViewOptions", hidden, light, usual, None),
        ("DarkViewOptions", hidden, dark, usual, None),
        ("SmallViewOptions", hidden, light, smallest, None),
        ("SidebarPlanets", hidden, light, usual, None),
        ("DarkSidebarPlanets", hidden, dark, usual, None),
        ("Focus", hidden, light, usual, None),
        ("DarkFocus", hidden, dark, usual, None),
        ("FocusTools", hidden, light, usual, None),
        ("DarkFocusTools", hidden, dark, usual, None),
        ("FocusProblem", hidden, light, usual, None),
        ("SmallFocusTools", hidden, light, smallest, None),
        ("Spelling", hidden, light, usual, None),
        ("DarkSpelling", hidden, dark, usual, None),
        ("Find", hidden, light, usual, None),
        ("DarkFind", hidden, dark, usual, None),
        ("FocusFind", hidden, light, usual, None),
        ("Blocks", hidden, light, usual, None),
        ("DarkBlocks", hidden, dark, usual, None),
        ("Link", hidden, light, usual, Some("starter")),
        ("DarkLink", hidden, dark, usual, Some("starter")),
        ("InsertMenu", hidden, light, usual, None),
        ("DarkInsertMenu", hidden, dark, usual, None),
    ] {
        let mac = Mac::new();
        let has_folder = name.contains("Sidebar");
        if has_folder {
            write_folder(&mac);
        }
        let (width, height) = (window_size.width.as_f32(), window_size.height.as_f32());
        let settings = Settings {
            window: Some(place(0, 0, width as u32, height as u32)),
            folders: has_folder.then(|| mac.path("")).into_iter().collect(),
            ..Settings::default()
        };
        settings.save(&*mac.files).unwrap();
        let has_focus_mode = name.contains("Focus") && !name.ends_with("Find");
        let has_spelling = name.ends_with("Spelling");
        if has_focus_mode {
            let draft = format!("{DRAFT}\n{PROSE}\n\n## The second loaf\n\n{PROSE}");
            mac.write("rye.md", draft);
        } else if has_spelling {
            mac.spelling.misspell("frist", &["first", "fist", "frost"]);
            mac.spelling.misspell("lte", &["let", "lie"]);
            let draft = DRAFT.replace("first loaf", "frist loaf");
            mac.write("rye.md", draft.replace("let it", "lte it"));
        } else if name.ends_with("Blocks") {
            mac.write("rye.md", BLOCKS);
        } else {
            mac.write("rye.md", DRAFT);
        }
        let text_system = text_system();
        let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
            gpui_platform::current_headless_renderer()
        });
        let folders = Folders {
            app: mac.folder.path().join("app"),
            documents: mac.path(""),
        };
        let system = mac.system();
        cx.update(|cx| launch_with(mac.files.clone(), system, || Ok(()), folders, cx));
        cx.run_until_parked();
        let window = cx.update(|cx| cx.windows()[0].downcast::<DraftWindow>().unwrap());
        let path = mac.path("rye.md");
        cx.update(|cx| window.update(cx, |window, view, cx| window.open(path, view, cx)))
            .unwrap();
        cx.update(|cx| cx.dispatch_action(&SetAppearance(appearance)));
        cx.run_until_parked();
        if let Some(selected) = selected {
            let start = DRAFT.find(selected).unwrap();
            let position = |offset| Position { section: 0, offset };
            let end = if name == "Dark" {
                DRAFT.find("rye flour").unwrap()
            } else {
                start + selected.len()
            };
            let selection = Selection {
                anchor: position(start),
                head: position(end),
            };
            cx.update(|cx| {
                let editor = window.read(cx).unwrap().editor(cx);
                editor.update(cx, |editor, cx| editor.select(selection, cx));
            });
            cx.run_until_parked();
        }
        if name.ends_with("Tabs") {
            let others = if name.ends_with("ManyTabs") { 14 } else { 2 };
            let titles = [
                "Why my starter died",
                "notes",
                "Ten loaves in ten days, and what each of them taught me",
            ];
            for index in 0..others {
                let title = titles[index % titles.len()];
                let folder = mac.path(&format!("{index}"));
                fs::create_dir(&folder).unwrap();
                let path = folder.join(format!("{title}.md"));
                fs::write(&path, DRAFT).unwrap();
                cx.update(|cx| window.update(cx, |window, view, cx| window.open(path, view, cx)))
                    .unwrap();
                cx.run_until_parked();
            }
            mac.set_problems(|it| it.unwritable = Some("notes.md"));
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    let notes = view.drafts()[2].read(cx).editor().clone();
                    notes.update(cx, |editor, cx| editor.run(&Command::Type("x".into()), cx));
                    view.show_tab(others - 1, window, cx);
                    if name.ends_with("ManyTabs") {
                        view.open_menu(MenuKind::Tabs, &ClickEvent::default(), window, cx);
                    }
                })
            })
            .unwrap();
            for _ in 0..3 {
                cx.advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
            }
        }
        if name == "SmallSidebar" {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| view.show_or_hide_sidebar(window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        }
        if name.ends_with("SidebarRename") {
            cx.update(|cx| window.update(cx, |view, window, cx| view.rename_draft(window, cx)))
                .unwrap();
            cx.run_until_parked();
        }
        if name == "SidebarNewFolder" {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.sidebar
                        .update(cx, |sidebar, cx| sidebar.focus(window, cx));
                })
            })
            .unwrap();
            cx.update(|cx| {
                cx.update_window(window.into(), |_, window, cx| {
                    // Actions go to what has the focus in the frame that was drawn last.
                    window.draw(cx).clear(cx);
                    for _ in 0..4 {
                        window.dispatch_action(Box::new(RowBelow), cx);
                    }
                    window.dispatch_action(Box::new(NewFolder), cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
        }
        if name.ends_with("StyleMenu") {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.open_menu(MenuKind::Style, &ClickEvent::default(), window, cx);
                })
            })
            .unwrap();
        }
        if name.ends_with("InsertMenu") {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.open_menu(MenuKind::Insert, &ClickEvent::default(), window, cx);
                })
            })
            .unwrap();
        }
        if name.ends_with("Link") {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| view.show_link(&ShowLink, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
        }
        if name.ends_with("Options") || name.ends_with("Planets") {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    if name.ends_with("Options") {
                        view.show_view_options(window, cx);
                    } else {
                        view.open_options(Options::Planet, &ClickEvent::default(), window, cx);
                    }
                })
            })
            .unwrap();
        }
        if name.ends_with("SelectionBar") {
            cx.advance_clock(SELECTION_PAUSE);
            cx.run_until_parked();
        }
        if has_focus_mode {
            if name.ends_with("Problem") {
                mac.set_problems(|it| it.writing = Some(FileError::DiskFull));
            }
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.enter_or_leave_focus_mode(window, cx);
                    let editor = view.editor(cx);
                    editor.update(cx, |editor, cx| {
                        let text = editor.document().file_text(0).unwrap();
                        let end = Position {
                            section: 0,
                            offset: text.len(),
                        };
                        let selection = Selection {
                            anchor: end,
                            head: end,
                        };
                        editor.select(selection, cx);
                        editor.run(&Command::Type(" We ate it warm".into()), cx);
                    });
                })
            })
            .unwrap();
            for _ in 0..3 {
                cx.run_until_parked();
                cx.advance_clock(Duration::from_secs(1));
            }
            if name.ends_with("Tools") {
                cx.update(|cx| window.update(cx, |view, window, cx| view.show_tools(window, cx)))
                    .unwrap();
                cx.advance_clock(tokens.fade);
                cx.update(|cx| window.update(cx, |_, _, cx| cx.notify()))
                    .unwrap();
            }
            cx.run_until_parked();
        }
        if has_spelling {
            let editor = cx.update(|cx| window.read(cx).unwrap().editor(cx));
            let word = DRAFT.find("first").unwrap()..DRAFT.find(" loaf").unwrap();
            let position = |offset| Position { section: 0, offset };
            let selection = Selection {
                anchor: position(word.start),
                head: position(word.end),
            };
            cx.update(|cx| editor.update(cx, |editor, cx| editor.select(selection, cx)));
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            let boxes = cx.update(|cx| editor.update(cx, |editor, _| editor.selection_boxes()));
            let start = Selection::cursor(position(0));
            cx.update(|cx| editor.update(cx, |editor, cx| editor.select(start, cx)));
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.open_spelling_menu(boxes[0].center(), window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
        }
        if name.ends_with("Find") {
            if name.starts_with("Focus") {
                cx.update(|cx| {
                    window.update(cx, |view, window, cx| {
                        view.enter_or_leave_focus_mode(window, cx);
                    })
                })
                .unwrap();
            }
            let fields = cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.open_find(true, window, cx);
                    (
                        view.find.find_field.clone(),
                        view.find.replace_field.clone(),
                    )
                })
            });
            let (find, replace) = fields.unwrap();
            cx.update_window(window.into(), |_, window, cx| {
                find.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "it", window, cx)
                });
                replace.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "this", window, cx)
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                window.focus(&find.focus_handle(cx), cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
        if mode == ViewMode::Faded && !has_spelling {
            mac.write("rye.md", THEIRS);
            mac.set_problems(|it| it.app_folder = Some(FileError::DiskFull));
            cx.update(|cx| {
                let editor = window.read(cx).unwrap().editor(cx);
                editor.update(cx, |editor, cx| {
                    editor.run(&Command::View(ViewMode::Faded), cx);
                    editor.run(&Command::Type("Good ".into()), cx);
                });
            });
            for _ in 0..3 {
                cx.advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
            }
        }
        let screenshot = cx.capture_screenshot(window.into()).unwrap();

        check_screenshot(name, &screenshot);
    }
}

/// Compares a picture with the one in the repo, or saves it there when `UPDATE_SCREENSHOTS` is set.
fn check_screenshot(name: &str, screenshot: &RgbaImage) {
    let name = format!("{name}.png");
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("screenshots");
    if std::env::var_os("UPDATE_SCREENSHOTS").is_some() {
        fs::create_dir_all(&folder).unwrap();
        screenshot.save(folder.join(&name)).unwrap();
    }
    let expected = image::open(folder.join(&name)).unwrap().into_rgba8();
    assert_eq!(screenshot.dimensions(), expected.dimensions(), "{name}");
    let mut different = HashMap::new();
    for (x, y, pixel) in screenshot.enumerate_pixels() {
        let mut channels = pixel.0.iter().zip(expected.get_pixel(x, y).0);
        if channels.any(|(channel, expected)| channel.abs_diff(expected) > COLOR_TOLERANCE) {
            *different.entry((x / 32, y / 32)).or_insert(0) += 1;
        }
    }
    different.retain(|_, count| *count > PIXEL_TOLERANCE);
    assert!(different.is_empty(), "{name} is different in {different:?}");
}

struct PlanetSheet {
    horizons: Vec<(WindowTokens, Entity<Horizon>)>,
}

impl PlanetSheet {
    fn new(cx: &mut Context<Self>) -> Self {
        let looks = [Shade::Light, Shade::Dark]
            .into_iter()
            .flat_map(|shade| Planet::ALL.map(|planet| (shade, planet)));
        let horizons = looks.map(|(shade, planet)| {
            let theme = Theme {
                planet,
                ..Theme::default()
            };
            let tokens = WindowTokens::new(theme, shade, Reading::default());
            (tokens.clone(), cx.new(|_| Horizon::new(tokens)))
        });
        Self {
            horizons: horizons.collect(),
        }
    }
}

impl Render for PlanetSheet {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let shades = self.horizons.chunks(Planet::ALL.len()).map(|horizons| {
            let planets = horizons.iter().map(|(tokens, horizon)| {
                div()
                    .w(tokens.sidebar_width)
                    .child(planets::icon(tokens.planet, tokens))
                    .child(horizon.clone())
            });
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .p_3()
                .bg(horizons[0].0.surface)
                .children(planets)
        });
        div().size_full().children(shades)
    }
}

#[test]
fn every_planet_looks_the_same_as_its_screenshot() {
    let text_system = text_system();
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
        gpui_platform::current_headless_renderer()
    });
    let window = cx
        .open_window(size(px(1164.), px(776.)), |_, cx| cx.new(PlanetSheet::new))
        .unwrap();
    cx.run_until_parked();
    check_screenshot("Planets", &cx.capture_screenshot(window.into()).unwrap());
}

/// Fills the folder of the drafts for the sidebar.
fn write_folder(mac: &Mac) {
    for folder in ["2025", "2025/talks", "Ideas"] {
        fs::create_dir(mac.path(folder)).unwrap();
    }
    let words = |count: usize| "bread ".repeat(count);
    for (name, count) in [
        ("Why my starter died.md", 1204),
        ("Loaf 10.md", 88),
        ("Loaf 9.md", 640),
        (
            "2025/Ten loaves in ten days, and what each of them taught me.md",
            2310,
        ),
        ("2025/An honest review of my oven.md", 951),
        ("2025/talks/Bread for ten people.md", 1),
        ("Ideas/Questions for the miller.md", 0),
    ] {
        mac.write(name, words(count));
    }
    mac.write("Ideas/Old notes.md", b"caf\xe9");
}

const APP_FOLDER: &str = "PLINY_TEST_APP_FOLDER";

/// `a_killed_pliny_does_not_keep_the_next_one_out` runs this in a process of its own.
#[test]
#[ignore = "it waits until it's killed"]
fn lock_and_wait() {
    let folder = env::var_os(APP_FOLDER).unwrap();
    let _file = lock_folder(folder.as_ref()).unwrap();
    println!("\nlocked");
    loop {
        thread::park();
    }
}

#[test]
fn a_killed_pliny_does_not_keep_the_next_one_out() {
    let folder = tempfile::tempdir().unwrap();
    let mut process = process::Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::lock_and_wait",
            "--ignored",
            "--nocapture",
        ])
        .env(APP_FOLDER, folder.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(process.stdout.take().unwrap());
    let mut lines = output.lines().map(Result::unwrap);
    assert!(lines.any(|line| line == "locked"));
    let locked = lock_folder(folder.path());
    assert!(matches!(locked, Err(TryLockError::WouldBlock)));
    process.kill().unwrap();
    process.wait().unwrap();
    lock_folder(folder.path()).unwrap();
}

/// Pliny is open with these texts in files with the same names, and the last one shows.
fn with_drafts(drafts: &[(&str, &str)]) -> Mac {
    let mac = Mac::with_new_draft();
    for (name, text) in drafts {
        mac.write(name, text);
        mac.open(name);
    }
    mac
}

const THREE: [(&str, &str); 3] = [("a.md", "one"), ("b.md", "two"), ("c.md", "three")];

#[test]
fn drafts_are_edited_and_saved_in_turn() {
    let mac = with_drafts(&THREE[..2]);
    assert_eq!(mac.tabs(), "a.md [b.md]");
    for (keys, typed) in [
        ("cmd-1", "A"),
        ("cmd-2", "B"),
        ("ctrl-tab", "C"),
        ("ctrl-shift-tab", "D"),
    ] {
        mac.press(keys);
        mac.type_text(typed);
        mac.wait(LONG_ENOUGH);
    }
    let files = [mac.file("a.md").unwrap(), mac.file("b.md").unwrap()];
    assert_eq!(files, ["ACone", "BDtwo"]);
    mac.press("cmd-z cmd-z cmd-1 cmd-z");
    mac.wait(LONG_ENOUGH);
    let files = [mac.file("a.md").unwrap(), mac.file("b.md").unwrap()];
    assert_eq!(files, ["Aone", "two"], "each has its own undo steps");
    assert_eq!(mac.app_files("recovery"), [""; 0]);
}

#[test]
fn a_tab_in_the_background_saves_and_keeps_a_recovery_copy() {
    let mut mac = with_drafts(&THREE[..2]);
    mac.type_text("Good ");
    mac.press("cmd-1");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("b.md").unwrap(), "Good two");

    mac.set_problems(|it| it.unwritable = Some("b.md"));
    mac.press("cmd-2");
    mac.type_text("old ");
    mac.press("cmd-1");
    mac.type_text("Very ");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("a.md").unwrap(), "Very one");
    assert_eq!(mac.file("b.md").unwrap(), "Good two");
    assert!(mac.has_recovery_copy("Good old two"));
    mac.crash();
    mac.set_problems(|_| {});
    mac.launch();
    mac.answer("could save “b.md”", "Recover");
    assert_eq!(
        (mac.text().as_str(), mac.tabs().as_str()),
        ("Good old two", "a.md [b.md]")
    );
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("b.md").unwrap(), "Good old two");
    assert_eq!(mac.app_files("recovery"), [""; 0]);
}

/// Pliny with one text in a file and two in none, and none of them saved.
fn three_unsaved() -> Mac {
    let mac = with_drafts(&THREE[..1]);
    mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
    mac.type_text("Good ");
    mac.press("cmd-n");
    mac.type_text("Bread");
    mac.press("cmd-n");
    mac.type_text("Salt");
    mac
}

const UNSAVED: [&str; 3] = ["Good one", "Bread", "Salt"];

#[test]
fn a_crash_with_unsaved_drafts_gives_each_its_text_back() {
    let mut mac = three_unsaved();
    assert_eq!(mac.tabs(), "a.md Untitled [Untitled 2]");
    mac.wait(LONG_ENOUGH);
    mac.crash();
    mac.set_problems(|_| {});
    mac.launch();
    for _ in UNSAVED {
        mac.answer("Pliny closed before", "Recover");
    }
    assert_eq!(mac.question(), None);
    let mut texts = Vec::new();
    for number in ["cmd-1", "cmd-2", "cmd-3"] {
        mac.press(number);
        texts.push(mac.text());
    }
    texts.sort_unstable();
    assert_eq!(texts, ["Bread", "Good one", "Salt"]);
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("a.md").unwrap(), "Good one");
    for text in ["Bread", "Salt"] {
        assert!(mac.has_recovery_copy(text), "{text} is in no file yet");
    }
    mac.crash();

    mac.launch();
    mac.answer("Pliny closed before", "Don't Recover");
    mac.answer("Pliny closed before", "Decide Later");
    assert_eq!((mac.tabs().as_str(), mac.question()), ("[a.md]", None));
    let kept = ["Bread", "Salt"].map(|text| (mac.has_copy(text), mac.has_recovery_copy(text)));
    assert!(
        kept.contains(&(true, false)) && kept.contains(&(false, true)),
        "{kept:?}"
    );
}

#[test]
fn a_system_quit_has_every_recovery_copy_before_it_saves() {
    let mut mac = with_drafts(&THREE);
    mac.type_text("C");
    mac.press("cmd-1");
    mac.type_text("A");
    mac.press("cmd-2");
    mac.type_text("B");
    mac.press("cmd-n");
    mac.compose("Salt");
    mac.set_problems(|it| it.unwritable = Some("b.md"));
    mac.files.written.lock().unwrap().clear();
    mac.quit();

    let written = mac.files.written.lock().unwrap().clone();
    let first_save = written.iter().position(|it| it.ends_with(".md")).unwrap();
    let copies = written.iter().take(first_save);
    let copies = copies.filter(|it| it.starts_with("recovery/")).count();
    assert_eq!(copies, 4, "{written:?}");
    assert_eq!(mac.file("a.md").unwrap(), "Aone");
    assert_eq!(mac.file("b.md").unwrap(), "two");
    assert_eq!(mac.file("c.md").unwrap(), "Cthree");
    assert!(mac.has_recovery_copy("Btwo") && mac.has_recovery_copy("Salt"));
    assert_eq!(mac.app_files("recovery").len(), 2);

    mac.set_problems(|_| {});
    mac.launch();
    for _ in 0..2 {
        mac.answer("Pliny closed before", "Recover");
    }
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("b.md").unwrap(), "Btwo");
    assert!(mac.has_recovery_copy("Salt"));
}

#[test]
fn recovery_copies_of_all_drafts_are_there_before_the_time_to_quit_starts() {
    let mut mac = three_unsaved();
    let window = mac.window();
    mac.app().update(|cx| {
        let saving = window.update(cx, |window, _, cx| window.save_what_it_can(cx));
        drop(saving);
    });
    mac.crash();
    for text in UNSAVED {
        assert!(mac.has_recovery_copy(text), "{text}");
    }
}

#[test]
fn cancel_stops_closing_and_every_draft_goes_on() {
    for (close, _) in WAYS_OUT.into_iter().skip(1) {
        let mut mac = with_drafts(&THREE);
        mac.type_text("C");
        mac.press("cmd-1");
        mac.type_text("A");
        mac.press("cmd-n");
        mac.type_text("Salt");
        mac.set_problems(|it| it.unwritable = Some("a.md"));
        mac.press("cmd-2");
        close(&mac);
        assert_eq!(mac.tabs(), "[a.md] b.md c.md Untitled");
        mac.answer("“a.md” can't be saved", "Close Without Saving");
        assert_eq!(
            mac.tabs(),
            "a.md b.md c.md [Untitled]",
            "the question is about this one"
        );
        assert_eq!(mac.file("c.md").unwrap(), "Cthree");
        mac.answer("save this draft?", "Cancel");
        assert_eq!((mac.question(), mac.is_closed()), (None, false));
        mac.wait(LONG_ENOUGH);
        assert!(mac.has_recovery_copy("Aone"), "it isn't closed any more");
        assert!(mac.has_recovery_copy("Salt"));
        mac.press("cmd-1");
        assert_eq!(mac.text(), "Aone");
        mac.type_text("B");
        mac.set_problems(|_| {});
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("a.md").unwrap(), "ABone");

        close(&mac);
        mac.answer("save this draft?", "Save…");
        mac.app().simulate_new_path_selection(|_| None);
        mac.app().run_until_parked();
        assert_eq!((mac.question(), mac.is_closed()), (None, false));
        close(&mac);
        mac.answer("save this draft?", "Save…");
        mac.choose("salt");
        assert_eq!(mac.file("salt.md").unwrap(), "Salt");
        mac.check_is_closed();
        mac.launch();
        assert_eq!(
            (mac.question(), mac.tabs().as_str()),
            (None, "a.md b.md c.md [salt.md]")
        );
    }
}

#[test]
fn text_typed_into_a_closed_draft_while_others_close_is_kept() {
    let mut mac = with_drafts(&THREE[..2]);
    mac.set_problems(|it| it.unwritable = Some("b.md"));
    mac.type_text("B");
    mac.press("cmd-q");
    let (first, _) = mac.read(|window, _| (window.drafts()[0].clone(), ()));
    mac.app().update(|cx| {
        let editor = first.read(cx).editor().clone();
        editor.update(cx, |editor, cx| editor.run(&Command::Type("A".into()), cx));
    });
    mac.answer("“b.md” can't be saved", "Close Without Saving");
    assert_eq!(mac.file("a.md").unwrap(), "Aone");
    assert!(mac.has_copy("Btwo"));
    mac.check_is_closed();
}

#[test]
fn a_close_goes_on_after_a_file_that_was_saved_is_gone() {
    let changes: [fn(&Mac); 3] = [
        |mac| fs::rename(mac.path("a.md"), mac.path("z.md")).unwrap(),
        |mac| fs::remove_file(mac.path("a.md")).unwrap(),
        |mac| mac.write("a.md", b"\xff\xfe"),
    ];
    for change in changes {
        let start = || {
            let mac = with_drafts(&THREE[..1]);
            mac.press("cmd-n");
            mac.type_text("Salt");
            mac.press("cmd-q");
            mac
        };
        for answer in ["Close Without Saving", "Save as Another File…", "Cancel"] {
            let mut mac = start();
            change(&mac);
            mac.become_active();
            mac.answer("save this draft?", "Don't Save");
            assert_eq!(mac.tabs(), "[a.md] Untitled", "it's about this one");
            mac.answer("“a.md”", answer);
            match answer {
                "Cancel" => {
                    assert_eq!((mac.question(), mac.is_closed()), (None, false));
                    mac.wait(LONG_ENOUGH);
                    assert!(mac.has_recovery_copy("one") && mac.has_recovery_copy("Salt"));
                    mac.press("cmd-n");
                    assert_eq!(mac.tabs(), "a.md Untitled [Untitled 2]");
                    continue;
                }
                "Save as Another File…" => {
                    mac.choose("d.md");
                    assert_eq!(mac.file("d.md").unwrap(), "one");
                }
                _ => assert!(mac.has_copy("one")),
            }
            assert!(mac.has_copy("Salt"));
            mac.check_is_closed();
        }

        let mut mac = start();
        mac.answer("save this draft?", "Save…");
        change(&mac);
        mac.become_active();
        mac.choose("salt.md");
        assert_eq!(mac.file("salt.md").unwrap(), "Salt");
        mac.answer("“a.md”", "Close Without Saving");
        assert!(mac.has_copy("one"));
        mac.check_is_closed();
    }
}

#[test]
fn a_close_goes_on_while_a_file_opens() {
    let closes: [fn(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>); 2] =
        [DraftWindow::close, DraftWindow::close_tab];
    let closes = closes.into_iter().zip([true, false]);
    for (steps, (close, closes_window)) in
        (0..12).flat_map(|steps| closes.clone().map(move |close| (steps, close)))
    {
        for is_last_tab in [false, true] {
            let mut mac = Mac::new();
            mac.write("a.md", "one");
            if is_last_tab {
                mac.launch();
                mac.open("a.md");
                mac.press("cmd-q");
                mac.check_is_closed();
            }
            mac.launch_seeded(steps as u64);
            if !is_last_tab {
                mac.app().run_until_parked();
                let path = mac.path("a.md");
                mac.act(|window, view, cx| window.open(path, view, cx));
            }
            mac.go_on(steps);
            let is_open = mac.tabs() == "[a.md]";
            mac.act(close);
            mac.app().run_until_parked();
            if closes_window {
                assert!(mac.is_closed(), "{steps} {is_last_tab}");
            } else {
                let left = if is_open { "[Untitled]" } else { "[a.md]" };
                assert_eq!(mac.tabs(), left, "{steps} {is_last_tab}");
                mac.press("cmd-q");
            }
            mac.check_is_closed();
            assert_eq!(mac.file("a.md").unwrap(), "one");
        }
    }
}

/// The recovered text belongs to the file that another draft is just being saved as.
#[test]
fn a_close_goes_on_while_a_draft_gets_a_file_and_recovered_text() {
    for steps in 1..12 {
        let (mut mac, recovered) = crashed(false);
        fs::remove_file(mac.path("post.md")).unwrap();
        mac.launch();
        mac.app().simulate_prompt_answer("Recover");
        mac.go_on(steps);
        let path = mac.path("post.md");
        mac.act(|window, view, cx| {
            let draft = window.draft.clone();
            if draft.read(cx).path().is_none() {
                draft.update(cx, |draft, cx| draft.save_as(path, false, cx));
            }
            window.close(view, cx);
        });
        mac.app().run_until_parked();
        if mac.question().is_some() {
            mac.answer("post.md", "Close Without Saving");
        }
        mac.check_is_closed();
        let is_kept = mac.has_copy(&recovered) || mac.has_recovery_copy(&recovered);
        assert!(is_kept || mac.file("post.md") == Some(recovered), "{steps}");
    }
}

#[test]
fn a_conflict_in_a_background_tab_waits_there() {
    let mac = with_drafts(&THREE[..2]);
    mac.press("cmd-1");
    mac.type_text("Mine ");
    mac.write("a.md", "theirs");
    mac.press("cmd-2");
    mac.become_active();
    mac.wait(LONG_ENOUGH);
    assert!(!mac.has_conflict(), "it's in the other tab");
    assert_eq!(mac.file("a.md").unwrap(), "theirs");
    assert!(mac.has_recovery_copy("Mine one"));
    assert!(mac.place_of("tab problem 0").is_some());
    assert!(mac.place_of("tab problem 1").is_none());
    let tree = mac.accessibility_tree();
    let description = "\"description\": \"Another app changed";
    assert!(
        described(&tree, "a").contains(description),
        "{}",
        described(&tree, "a")
    );

    mac.press("cmd-w");
    assert_eq!((mac.question(), mac.has_conflict()), (None, true));
    mac.press("f6 enter");
    assert_eq!(mac.file("a.md").unwrap(), "Mine one");
    assert!(mac.has_copy("theirs"));
    assert!(mac.place_of("tab problem 0").is_none());
}

#[test]
fn other_apps_changes_reach_every_tab() {
    let mac = with_drafts(&THREE);
    for (name, _) in THREE {
        mac.write(name, format!("new {name}"));
    }
    mac.become_active();
    for (keys, (name, _)) in ["cmd-1", "cmd-2", "cmd-3"].into_iter().zip(THREE) {
        mac.press(keys);
        assert_eq!(mac.text(), format!("new {name}"));
    }
}

#[test]
fn a_file_is_open_in_only_one_tab() {
    let mac = with_drafts(&THREE[..2]);
    std::os::unix::fs::symlink(mac.path("a.md"), mac.path("link.md")).unwrap();
    for name in ["a.md", "link.md", "../blog/a.md", "A.md"] {
        mac.press("cmd-2");
        mac.open(name);
        assert_eq!(mac.tabs(), "[a.md] b.md", "{name}");
    }
    mac.press("cmd-w");
    let paths = ["a.md", "link.md", "a.md"].map(|name| mac.path(name));
    let window = mac.window();
    mac.app()
        .update(|cx| {
            window.update(cx, |window, view, cx| {
                paths
                    .into_iter()
                    .for_each(|path| window.open(path, view, cx));
            })
        })
        .unwrap();
    mac.app().run_until_parked();
    assert_eq!(mac.tabs(), "b.md [a.md]", "at the same time");
}

/// Names that a Mac's disk takes for the same one.
const SPELLINGS: [(&str, &str); 2] = [("post.md", "Post.md"), ("caf\u{e9}.md", "cafe\u{301}.md")];

#[test]
fn a_file_with_another_spelling_is_open_in_only_one_tab() {
    for (before, after) in SPELLINGS {
        let mac = with_drafts(&[(before, "one"), ("b.md", "two")]);
        fs::rename(mac.path(before), mac.path(after)).unwrap();
        mac.open(after);
        assert_eq!(mac.tabs(), format!("[{before}] b.md"));
        mac.type_text("Good ");
        mac.press("cmd-2 cmd-shift-s");
        mac.choose(after);
        mac.answer("is open in another tab", "Cancel");
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file(after).unwrap(), "Good one");
        assert_eq!(mac.file("b.md").unwrap(), "two");
        let names = fs::read_dir(mac.path("")).unwrap();
        let mut names = names.map(|entry| entry.unwrap().file_name());
        assert!(names.any(|name| name == after), "a save keeps the new name");
    }
}

#[test]
fn a_draft_is_not_saved_as_a_gone_file_of_another_tab() {
    for (before, after) in SPELLINGS {
        let mac = with_drafts(&[(before, "one"), ("b.md", "two")]);
        fs::remove_file(mac.path(before)).unwrap();
        mac.become_active();
        for name in [before, after] {
            mac.press("cmd-shift-s");
            mac.choose(name);
            mac.answer("is open in another tab", "Cancel");
            assert_eq!((mac.file(name), mac.is_closed()), (None, false));
        }
        mac.press("cmd-shift-s");
        mac.choose("other.md");
        assert_eq!(mac.file("other.md").unwrap(), "two");

        mac.press("cmd-1 cmd-shift-s");
        mac.choose(after);
        assert_eq!(mac.question(), None, "it's this tab's own file");
        assert_eq!(mac.file(after).unwrap(), "one");
    }
}

#[test]
fn two_hard_links_are_two_drafts() {
    let mac = with_drafts(&THREE[..1]);
    fs::hard_link(mac.path("a.md"), mac.path("link.md")).unwrap();
    mac.open("link.md");
    assert_eq!(mac.tabs(), "a.md [link.md]");
    mac.type_text("Link ");
    mac.press("cmd-1");
    mac.type_text("Good ");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("a.md").unwrap(), "Good one");
    assert_eq!(mac.file("link.md").unwrap(), "Link one");
    mac.become_active();
    assert_eq!((mac.text().as_str(), mac.state()), ("Good one", "Saved"));
}

#[test]
fn a_draft_is_not_saved_as_the_file_of_another_tab() {
    let mac = with_drafts(&THREE[..2]);
    std::os::unix::fs::symlink(mac.path("a.md"), mac.path("link.md")).unwrap();
    mac.press("cmd-1");
    mac.type_text("Good ");
    mac.press("cmd-2");
    for name in ["a.md", "a", "link.md", "A.md"] {
        mac.press("cmd-shift-s");
        mac.choose(name);
        mac.answer("“a.md” is open in another tab", "Cancel");
        assert_eq!(mac.tabs(), "a.md [b.md]");
    }
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("a.md").unwrap(), "Good one");
    mac.press("cmd-shift-s");
    mac.choose("a.md");
    mac.answer("open in another tab", "Save as Another File…");
    mac.choose("d.md");
    assert_eq!(
        (mac.file("d.md").unwrap().as_str(), mac.tabs().as_str()),
        ("two", "a.md [d.md]")
    );
    mac.press("cmd-1 cmd-w cmd-shift-s");
    mac.choose("a.md");
    assert_eq!(mac.question(), None, "the panel has asked");
    assert_eq!(mac.file("a.md").unwrap(), "two");
    assert!(mac.has_copy("Good one"));
}

#[test]
fn tabs_come_back_with_their_places() {
    let long = "A line of text.\n\n".repeat(200);
    let mut mac = with_drafts(&[("a.md", &long), ("b.md", "two words"), ("c.md", "three")]);
    mac.press("cmd-1 cmd-down cmd-/ cmd-2");
    mac.select(4, 1);
    let places = |mac: &Mac| {
        mac.read(|window, cx| {
            let tabs = window.tabs.iter();
            let place = |draft: &OpenDraft| (draft.place(cx), draft.mode(cx));
            tabs.map(|tab| place(tab.draft.read(cx)))
                .collect::<Vec<_>>()
        })
    };
    let before = places(&mac);
    assert_eq!(
        (before[0].1, before[0].0.head),
        (ViewMode::Faded, long.len())
    );
    assert!(before[0].0.page > long.len() / 2);
    for close in [
        |mac: &mut Mac| mac.quit(),
        |mac: &mut Mac| {
            mac.press("cmd-q");
            mac.check_is_closed();
        },
        |mac: &mut Mac| {
            mac.wait(LONG_ENOUGH);
            mac.crash();
        },
    ] {
        close(&mut mac);
        let remembered = mac.app_files("tabs").join("");
        assert!(!remembered.contains("words"), "there's no text in it");
        mac.launch();
        assert_eq!(
            (mac.tabs().as_str(), mac.question()),
            ("a.md [b.md] c.md", None)
        );
        assert_eq!(places(&mac), before);
    }
    mac.press("cmd-1");
    assert_eq!(places(&mac), before, "the page is where it was");

    mac.press("cmd-w cmd-w cmd-w");
    assert_eq!(mac.tabs(), "[Untitled]");
    mac.press("cmd-q");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.tabs(), "[Untitled]", "closed tabs don't come back");
}

#[test]
fn a_place_in_a_shorter_file_is_as_near_as_it_can_be() {
    let mut mac = with_drafts(&[("a.md", "one two three")]);
    mac.press("cmd-down");
    mac.press("cmd-q");
    mac.check_is_closed();
    mac.write("a.md", "日本");
    mac.launch();
    assert_eq!(mac.marked(), "日本⟦⟧");
    mac.type_text("語");
    mac.press("cmd-q");
    mac.check_is_closed();
    assert_eq!(mac.file("a.md").unwrap(), "日本語");
}

#[test]
fn a_place_is_never_inside_a_character_of_a_changed_file() {
    for (theirs, saved) in [
        ("ae\u{301}b", "aZe\u{301}b"),
        ("a\r\nb", "aZ\r\nb"),
        ("a👩‍👧b", "aZ👩‍👧b"),
    ] {
        let mut mac = with_drafts(&[("a.md", "one")]);
        mac.select(2, 2);
        mac.press("cmd-q");
        mac.check_is_closed();
        mac.write("a.md", theirs);
        mac.launch();
        mac.type_text("Z");
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("a.md").unwrap(), saved);
    }
}

#[test]
fn tabs_are_not_saved_at_every_key() {
    let mac = with_drafts(&THREE[..1]);
    mac.wait(LONG_ENOUGH);
    mac.files.written.lock().unwrap().clear();
    for _ in 0..40 {
        mac.type_text("a");
        mac.wait(Duration::from_millis(100));
    }
    let written = mac.files.written.lock().unwrap();
    let saves = written.iter().filter(|it| it.starts_with("tabs/")).count();
    assert!((1..=2).contains(&saves), "{saves}");
}

#[test]
fn tabs_that_cannot_be_opened_do_not_stop_the_others() {
    let mut mac = with_drafts(&THREE);
    mac.press("cmd-2 cmd-q");
    mac.check_is_closed();
    fs::remove_file(mac.path("b.md")).unwrap();
    mac.write("a.md", b"\x89PNG\xff");
    mac.launch();
    assert_eq!(
        (mac.tabs().as_str(), mac.text().as_str()),
        ("[c.md]", "three")
    );
    let problem = mac.problem();
    for name in ["“a.md” can't be opened", "“b.md” can't be opened"] {
        assert!(problem.contains(name), "{problem:?}");
    }
    assert_eq!(mac.question(), None);
}

#[test]
fn a_last_tab_and_its_recovered_text_are_one_tab() {
    for (answer, is_gone) in [
        ("Recover", false),
        ("Recover", true),
        ("Don't Recover", false),
    ] {
        let mut mac = with_drafts(&THREE[..2]);
        mac.press("cmd-1");
        mac.set_problems(|it| it.unwritable = Some("a.md"));
        mac.type_text("Good ");
        mac.press("cmd-2");
        mac.wait(LONG_ENOUGH);
        mac.crash();
        mac.set_problems(|_| {});
        if is_gone {
            fs::remove_file(mac.path("a.md")).unwrap();
        }
        mac.launch();
        mac.answer("could save “a.md”", answer);
        assert_eq!(mac.question(), None, "it asks once");
        let is_recovered = answer == "Recover";
        assert_eq!(
            mac.tabs(),
            if is_gone {
                "b.md [a.md]"
            } else {
                "[a.md] b.md"
            }
        );
        assert_eq!(mac.text(), if is_recovered { "Good one" } else { "one" });
        assert!(is_recovered || mac.has_copy("Good one"));
        mac.wait(LONG_ENOUGH);
        if is_recovered && !is_gone {
            assert_eq!(mac.file("a.md").unwrap(), "Good one");
        } else if is_gone {
            assert!(mac.has_recovery_copy("Good one"));
        } else {
            assert_eq!(mac.file("a.md").unwrap(), "one");
        }
    }
}

#[test]
fn damaged_last_tabs_are_reported_and_kept() {
    let mut mac = Mac::new();
    mac.files
        .create_app_file("tabs/7.tabs", b"nonsense")
        .unwrap();
    mac.launch();
    assert_eq!(
        mac.problem(),
        "The last open tabs can't be read: the file is damaged"
    );
    mac.write("a.md", "one");
    mac.open("a.md");
    mac.press("cmd-q");
    mac.check_is_closed();
    assert!(mac.app_files("tabs").contains(&"nonsense".to_owned()));
    mac.launch();
    assert_eq!(mac.tabs(), "[a.md]");
}

#[test]
fn tabs_have_names_that_tell_them_apart() {
    let names = |paths: &[&str]| {
        let drafts: Vec<_> = paths
            .iter()
            .map(|path| ((!path.is_empty()).then_some(Path::new(path)), 1))
            .collect();
        let names = tab_names(&drafts).into_iter().map(|it| it.to_string());
        names.collect::<Vec<_>>().join(" | ")
    };
    for (paths, expected) in [
        (&["/x/a.md", "/x/b.txt", ""][..], "a | b.txt | Untitled"),
        (&["/x/a.md", "/y/a.md"], "a — x | a — y"),
        (
            &["/p/x/a.md", "/q/x/a.md", "/b.md"],
            "a — p/x | a — q/x | b",
        ),
        (&["/x/a", "/x/a.md"], "a | a.md"),
        (&["/x/Untitled.md", ""], "Untitled — x | Untitled"),
        (&["/a.md", "/x/a.md"], "a — / | a — x"),
        (&["/x/.md"], ".md"),
    ] {
        assert_eq!(names(paths), expected, "{paths:?}");
    }
}

#[test]
fn the_mouse_chooses_closes_and_moves_tabs() {
    let mac = with_drafts(&THREE);
    mac.click("tab 0");
    assert_eq!(mac.tabs(), "[a.md] b.md c.md");
    assert!(mac.is_in_text());
    mac.click("close tab 1");
    assert_eq!(mac.tabs(), "[a.md] c.md");
    mac.type_text("A");
    mac.click("close tab 0");
    assert_eq!(
        (mac.tabs().as_str(), mac.file("a.md").unwrap().as_str()),
        ("[c.md]", "Aone")
    );

    let mac = with_drafts(&THREE);
    let center = |name| mac.place_of(name).unwrap().center();
    let (first, last) = (center("tab 0"), center("tab 2"));
    drag(&mac, first, last, || {});
    assert_eq!(mac.tabs(), "b.md [c.md] a.md");
    drag(&mac, last, first, || {});
    assert_eq!(mac.tabs(), "a.md b.md [c.md]");
    mac.run(CloseTab);
    assert_eq!(mac.tabs(), "a.md [b.md]");
}

#[test]
fn keys_go_around_the_tabs() {
    let mac = with_drafts(&THREE);
    for (keys, shown) in [
        ("ctrl-tab", 1),
        ("ctrl-shift-tab", 3),
        ("cmd-shift-[", 2),
        ("cmd-{", 1),
        ("cmd-shift-]", 2),
        ("cmd-}", 3),
        ("cmd-9", 3),
        ("cmd-1", 1),
    ] {
        mac.press(keys);
        let index =
            mac.read(|window, _| window.tabs.iter().position(|it| it.draft == window.draft));
        assert_eq!(index, Some(shown - 1), "{keys}");
        assert!(mac.is_in_text());
    }
}

#[test]
fn tabs_that_do_not_fit_are_in_a_menu() {
    let mac = with_drafts(&THREE);
    assert!(mac.place_of("all tabs").is_none());
    for index in 0..20 {
        let name = format!("draft {index}.md");
        mac.write(&name, &name);
        mac.open(&name);
    }
    let window = mac.window_bounds();
    let is_in_window = |name| {
        let place = mac.place_of(name).unwrap();
        place.left() >= px(0.) && place.right() <= window.size.width
    };
    assert!(is_in_window("tab 22") && !is_in_window("tab 0"));
    assert!(is_in_window("all tabs") && is_in_window("window handle"));
    mac.press("cmd-1");
    assert!(is_in_window("tab 0") && !is_in_window("tab 22"));

    mac.click("all tabs");
    mac.press("up enter");
    assert_eq!(
        (mac.text().as_str(), mac.is_in_text()),
        ("draft 19.md", true)
    );
    mac.click("all tabs");
    mac.click("tab row 18");
    assert_eq!(mac.text(), "draft 15.md");
    mac.click("all tabs");
    mac.press("escape");
    assert!(mac.place_of("tab menu").is_none());
    assert_eq!(mac.text(), "draft 15.md");
}

#[test]
fn screen_readers_find_the_tabs() {
    let mac = with_drafts(&THREE);
    // It has the same names.
    mac.press("cmd-\\");
    let tree = mac.accessibility_tree();
    assert!(described(&tree, "Open drafts").contains("TabList"));
    for (name, is_selected) in [("a", false), ("c", true)] {
        let tab = described(&tree, name);
        assert!(tab.contains("\"role\": \"Tab\""), "{tab}");
        assert_eq!(tab.contains("\"selected\": true"), is_selected, "{tab}");
    }
    assert!(described(&tree, "Close b").contains("Button"));
}

/// The last two are one file on a Mac's disk.
const NAMES: [&str; 4] = ["a.md", "b.md", "c.md", "C.md"];

/// Words of each question's first line, and its answers. The last one lets a close go on, if there's
/// one that does.
const ANSWERS: [(&str, &[&str]); 8] = [
    ("save this draft?", &["Save…", "Cancel", "Don't Save"]),
    (
        "already a file",
        &["Save as Another File…", "Replace", "Cancel"],
    ),
    ("open in another tab", &["Save as Another File…", "Cancel"]),
    (
        "is gone\n",
        &["Create It Again", "Save as Another File…", "Cancel"],
    ),
    (
        "Another app changed",
        &["Save as Another File…", "Cancel", "Close Without Saving"],
    ),
    (
        "can't be saved as",
        &["Try Again", "Save as Another File…", "Cancel"],
    ),
    (
        "can't be saved\n",
        &[
            "Try Again",
            "Save as Another File…",
            "Cancel",
            "Close Without Saving",
        ],
    ),
    (
        "Pliny closed before",
        &["Recover", "Don't Recover", "Decide Later"],
    ),
];

/// A writer, another app and a disk that do anything at any time.
struct Session {
    mac: Mac,
    random: Rng,
    seed: u64,
    /// The drafts that were open at the last check or after the last typing, with their texts.
    open: Vec<(gpui::EntityId, String)>,
    /// Text that no open draft has. Only another app can take it away.
    kept: Vec<String>,
    words: usize,
    /// Whether the window can close, because the writer closed it or quit at some point.
    is_leaving: bool,
    /// What happened, for a check that fails.
    log: Vec<String>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("seed {}:\n{}", self.seed, self.log.join("\n"));
        }
    }
}

impl Session {
    fn new(seed: u64) -> Self {
        let mut session = Self {
            mac: Mac::new(),
            random: Rng::with_seed(seed),
            seed,
            open: Vec::new(),
            kept: Vec::new(),
            words: 0,
            is_leaving: false,
            log: Vec::new(),
        };
        for name in ["a.md", "b.md", "c.md"] {
            session.write_as_other(name);
        }
        let settings = Settings {
            folders: vec![session.mac.path("")],
            ..Settings::default()
        };
        settings.save(&*session.mac.files).unwrap();
        session.mac.launch_seeded(seed);
        session
    }

    fn pick<T: Copy>(&mut self, choices: &[T]) -> T {
        choices[self.random.usize(..choices.len())]
    }

    fn word(&mut self) -> String {
        self.words += 1;
        format!("w{} ", self.words)
    }

    fn drafts(&self) -> Vec<(gpui::EntityId, String)> {
        if self.mac.is_closed() {
            return Vec::new();
        }
        self.mac.read(|window, cx| {
            let drafts = window.drafts().into_iter().map(|draft| {
                let editor = draft.read(cx).editor().read(cx);
                let text = editor.document().file_text(0).unwrap();
                (draft.entity_id(), text)
            });
            drafts.collect()
        })
    }

    fn is_on_disk(&self, text: &str) -> bool {
        text.is_empty()
            || NAMES
                .iter()
                .any(|it| self.mac.file(it).as_deref() == Some(text))
            || self.mac.has_copy(text)
            || self.mac.has_recovery_copy(text)
    }

    /// Forgets the text that was only in a file and that another app takes away.
    fn change_as_other(&mut self, change: impl FnOnce(&Mac)) {
        let open = self.open.iter().map(|(_, text)| text);
        let texts = self.kept.iter().chain(open).cloned();
        let on_disk: Vec<_> = texts.filter(|text| self.is_on_disk(text)).collect();
        change(&self.mac);
        let gone: Vec<_> = on_disk
            .into_iter()
            .filter(|text| !self.is_on_disk(text))
            .collect();
        self.kept.retain(|text| !gone.contains(text));
        self.open.retain(|(_, text)| !gone.contains(text));
    }

    fn write_as_other(&mut self, name: &str) {
        let text = format!("theirs {}", self.word());
        self.change_as_other(|mac| mac.write(name, &text));
        self.kept.push(text);
    }

    fn become_active(&self) {
        // This can close the window.
        self.mac.app().run_until_parked();
        if !self.mac.is_closed() {
            self.mac.become_active();
        }
    }

    /// Lets some of what's due happen, or all of it, or lets time go by too.
    fn go_on(&mut self) {
        match self.random.u32(..3) {
            0 => self.mac.go_on(self.random.usize(..12)),
            1 => self.mac.app().run_until_parked(),
            _ => self.settle(),
        }
    }

    /// Lets so much time go by that everything is saved or has a recovery copy.
    fn settle(&self) {
        if !self.mac.is_closed() {
            self.mac.wait(Duration::from_millis(2500));
        }
    }

    fn step(&mut self) {
        let name = self.pick(&NAMES);
        let new_name = self.pick(&NAMES);
        let path = self.mac.path(name);
        // While something is asked, only another app and the disk do anything.
        let is_asked = self.mac.question().is_some();
        let step = self.random.u32(if is_asked { 14..17 } else { 0..21 });
        self.log
            .push(format!("{step} {name} {new_name} {}", self.mac.tabs()));
        let mac = &self.mac;
        match step {
            0..=3 => {
                let word = self.word();
                self.mac.type_text(&word);
                self.open = self.drafts();
            }
            4 => {
                let index = self.random.usize(..4);
                mac.act(|window, view, cx| window.show_tab(index, view, cx));
            }
            5 => mac.act(|window, view, cx| window.open(path, view, cx)),
            6 => mac.act(|window, _, cx| {
                window
                    .sidebar
                    .update(cx, |_, cx| cx.emit(SidebarEvent::Open(path)));
            }),
            7 => mac.act(DraftWindow::start_new),
            8 => mac.act(DraftWindow::close_tab),
            9 | 10 => {
                self.is_leaving = true;
                mac.act(DraftWindow::close);
            }
            11 => mac.act(DraftWindow::save_as_another),
            12 => mac.act(DraftWindow::save),
            13 if self.random.bool() => mac.act(DraftWindow::keep_mine),
            13 => mac.act(DraftWindow::keep_theirs),
            14 => {
                self.write_as_other(name);
                self.become_active();
            }
            15 => {
                let problem = self.random.bool().then_some(FileError::ReadOnly);
                mac.set_problems(|it| it.writing = problem);
            }
            16 => {
                if path.exists() {
                    self.change_as_other(|_| fs::remove_file(path).unwrap());
                }
                self.become_active();
            }
            17 | 18 => self.settle(),
            19 => self.leave(),
            _ => {
                let request = RenameRequest {
                    number: 0,
                    from: path,
                    name: new_name.into(),
                    is_listed_folder: false,
                };
                mac.act(|window, _, cx| {
                    window
                        .sidebar
                        .update(cx, |_, cx| cx.emit(SidebarEvent::Rename(request)));
                });
            }
        }
    }

    /// The writer or the system quits Pliny, or it crashes, and it's opened again.
    fn leave(&mut self) {
        self.settle();
        let texts = self.drafts();
        match self.random.u32(..4) {
            0 => self.mac.crash(),
            1 => self.mac.quit(),
            _ => {
                self.close();
                self.mac.quit();
            }
        }
        for (_, text) in texts {
            assert!(self.is_on_disk(&text), "{text:?} is gone");
        }
        self.open.clear();
        self.is_leaving = false;
        self.mac.launch_seeded(self.seed);
    }

    /// Answers what's asked, up to a limit, because some answers lead to the same question.
    fn answer(&mut self) {
        for _ in 0..12 {
            if self.mac.is_closed() {
                return;
            }
            if self.mac.app().did_prompt_for_new_path() {
                let name = self.pick(&NAMES);
                let path = (self.random.u32(..4) > 0).then(|| self.mac.path(name));
                self.log.push(format!("  the panel: {path:?}"));
                self.mac.app().simulate_new_path_selection(|_| path);
            } else if let Some(question) = self.mac.question() {
                let answer = self.pick(answers(&question));
                self.log.push(format!("  {question}: {answer}"));
                self.mac.app().simulate_prompt_answer(answer);
            } else {
                return;
            }
            self.go_on();
        }
    }

    fn check(&mut self) {
        let drafts = self.drafts();
        for (_, text) in &drafts {
            assert!(self.is_on_disk(text), "{text:?} isn't safe");
        }
        for (id, text) in std::mem::take(&mut self.open) {
            if !drafts.iter().any(|(open, _)| *open == id) {
                assert!(self.is_on_disk(&text), "{text:?} went with its tab");
                self.kept.push(text);
            }
        }
        self.open = drafts;
        for text in &self.kept {
            assert!(self.is_on_disk(text), "{text:?} is gone");
        }
        if self.mac.is_closed() {
            assert!(self.is_leaving, "the window closed by itself");
        } else {
            let mut paths = self.mac.read(|window, cx| {
                let drafts = window.drafts().into_iter();
                let paths = drafts.filter_map(|it| Some(it.read(cx).path()?.to_path_buf()));
                let names = paths.map(|path| file_name(&path).to_lowercase());
                names.collect::<Vec<_>>()
            });
            let count = paths.len();
            paths.sort_unstable();
            paths.dedup();
            assert_eq!(paths.len(), count, "a file is open in two tabs");
            self.check_tabs();
        }
    }

    /// Once nothing is asked, New always opens a tab and closing it leaves the others.
    fn check_tabs(&self) {
        let is_draft_in_tab =
            |window: &DraftWindow| window.tabs.iter().any(|it| it.draft == window.draft);
        assert!(self.mac.read(|window, _| is_draft_in_tab(window)));
        if self.mac.question().is_some() || self.mac.app().did_prompt_for_new_path() {
            return;
        }
        let before = self.mac.tabs().replace(['[', ']'], "");
        self.mac.act(DraftWindow::start_new);
        assert_eq!(self.mac.text(), "");
        assert!(self.mac.tabs().starts_with(&format!("{before} [Untitled")));
        self.mac.act(DraftWindow::close_tab);
        self.mac.app().run_until_parked();
        assert_eq!(self.mac.tabs().replace(['[', ']'], ""), before);
    }

    fn close(&mut self) {
        self.is_leaving = true;
        self.log.push("quit".into());
        for _ in 0..30 {
            if self.mac.is_closed() {
                return;
            }
            if self.mac.app().did_prompt_for_new_path() {
                self.mac.app().simulate_new_path_selection(|_| None);
            } else if let Some(question) = self.mac.question() {
                let answer = answers(&question).last().unwrap();
                self.mac.app().simulate_prompt_answer(answer);
            } else {
                self.mac.act(DraftWindow::close);
            }
            self.mac.app().run_until_parked();
        }
        panic!(
            "Pliny can't close: {} {:?}",
            self.mac.tabs(),
            self.mac.question()
        );
    }
}

fn answers(question: &str) -> &'static [&'static str] {
    let message = question.split_inclusive('\n').next().unwrap();
    let known = ANSWERS.iter().find(|(words, _)| message.contains(words));
    known.unwrap_or_else(|| panic!("{question:?} is new")).1
}

#[test]
fn random_sessions_lose_nothing_and_can_always_close() {
    for seed in 0..RANDOM_SESSIONS {
        let mut session = Session::new(seed);
        for _ in 0..25 {
            for _ in 0..session.random.usize(1..4) {
                if !session.mac.is_closed() {
                    session.step();
                    session.go_on();
                }
            }
            if session.random.bool() {
                session.answer();
            }
            session.settle();
            session.check();
            if session.mac.is_closed() {
                session.mac.quit();
                session.is_leaving = false;
                session.mac.launch_seeded(seed);
            }
        }
        session.close();
        session.check();
    }
}

/// Pliny is open with the folder of the drafts and these files in it.
fn with_folder(drafts: &[(&str, &str)]) -> Mac {
    with_folders(&[""], drafts)
}

/// Pliny is open with these folders from the folder of the drafts in its sidebar, and these files.
fn with_folders(folders: &[&str], drafts: &[(&str, &str)]) -> Mac {
    let mut mac = Mac::new();
    for folder in folders {
        fs::create_dir_all(mac.path(folder)).unwrap();
    }
    for (name, text) in drafts {
        let path = mac.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let settings = Settings {
        folders: folders.iter().map(|folder| mac.path(folder)).collect(),
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    mac.launch();
    mac
}

impl Mac {
    fn sidebar(&self) -> Vec<String> {
        self.read(|window, cx| window.sidebar.read(cx).described(cx))
    }

    fn highlighted(&self) -> String {
        self.read(|window, cx| window.sidebar.read(cx).highlighted_name().into())
    }

    /// Chooses a folder in the panel that the shortcut opens.
    fn add_folder(&self, folder: PathBuf) {
        self.press("cmd-shift-o");
        self.app().simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files);
            Some(vec![folder])
        });
        self.app().run_until_parked();
    }

    fn remembered_folders(&self) -> Vec<PathBuf> {
        self.read(|window, cx| window.settings.read(cx).get().folders.clone())
    }

    /// Everything in the folder of the drafts.
    fn listing(&self) -> Vec<PathBuf> {
        let mut found = vec![self.path("")];
        let mut index = 0;
        while let Some(path) = found.get(index).cloned() {
            if path.is_dir() {
                found.extend(fs::read_dir(path).unwrap().map(|it| it.unwrap().path()));
            }
            index += 1;
        }
        found.sort();
        found
    }

    fn resize(&self, width: Pixels, height: Pixels) {
        self.window_context().simulate_resize(size(width, height));
        self.app().run_until_parked();
    }
}

const SECTIONS: &str =
    "# Rye\n\none two\n\n## Flour\n\nthree\n\n### Old\n\n## Water\n\nfour five\n";

#[test]
fn without_a_folder_the_sidebar_has_only_the_draft_that_shows() {
    let mac = with_drafts(&[("a.md", "one"), ("b.md", SECTIONS)]);
    let b = [
        "b 9 *",
        "  Opening 3 |",
        "  Flour 2",
        "    Old 1",
        "  Water 3",
    ];
    assert_eq!(mac.sidebar(), b);
    assert!(mac.place_of("add folder").is_some());
    mac.press("cmd-1");
    assert_eq!(mac.sidebar(), ["a 1 *"]);
    mac.press("cmd-n");
    assert_eq!(mac.sidebar(), ["Untitled 0 *"]);
    mac.type_text("Salt");
    mac.app().run_until_parked();
    assert_eq!(mac.sidebar(), ["Untitled 1 *"]);
}

#[test]
fn a_folder_opens_beside_the_tabs_and_comes_back() {
    let mut mac = with_drafts(&[("post 10.md", "one"), ("post 9.md", "one two")]);
    fs::create_dir(mac.path("old")).unwrap();
    mac.write("old/x.md", "one two three");
    mac.write("old/bad.md", b"caf\xe9");
    let before = mac.listing();
    mac.click("add folder");
    let folder = mac.folder.path().join("blog");
    mac.app().simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files);
        Some(vec![folder])
    });
    mac.app().run_until_parked();
    let mut rows = vec![
        "blog",
        "  post 9 2 *",
        "  post 10 1",
        "  old",
        "    bad",
        "    x 3",
    ];
    assert_eq!(mac.sidebar(), rows);
    assert!(mac.place_of("add folder").is_none());
    assert_eq!(mac.highlighted(), "blog");
    assert!(!mac.is_in_text(), "the keys go to the new folder's row");
    assert_eq!(mac.tabs(), "post 10.md [post 9.md]");
    assert_eq!(mac.listing(), before);

    mac.quit();
    mac.launch();
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.listing(), before);

    let empty = mac.folder.path().join("empty");
    fs::create_dir(&empty).unwrap();
    mac.add_folder(empty);
    rows.extend(["empty", "  There are no drafts in this folder."]);
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "empty");
    mac.press("cmd-shift-o");
    mac.app().simulate_path_prompt_response(|_| None);
    mac.app().run_until_parked();
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.listing(), before);

    mac.quit();
    mac.launch();
    assert_eq!(mac.sidebar(), rows);
}

#[test]
fn the_sidebar_hides_and_stays_hidden() {
    let mut mac = Mac::with_post();
    let tokens = mac.read(|window, _| window.tokens.clone());
    let sidebar = mac.place_of("sidebar").unwrap();
    assert_eq!(
        sidebar.size,
        size(tokens.sidebar_width, tokens.window_size.height)
    );
    let button = mac.place_of("sidebar button");
    mac.click("sidebar button");
    assert!(mac.place_of("sidebar").is_none() && mac.is_in_text());
    assert_eq!(mac.place_of("sidebar button"), button);
    mac.quit();
    mac.launch();
    assert!(mac.place_of("sidebar").is_none());
    mac.run(ShowOrHideSidebar);
    assert_eq!(mac.place_of("sidebar"), Some(sidebar));
    mac.press("f6 f6");
    assert!(!mac.is_in_text());
    mac.press("cmd-\\");
    assert!(mac.place_of("sidebar").is_none());
    assert!(mac.is_in_text(), "nothing that's hidden has the focus");

    mac.press("cmd-shift-o");
    mac.choose_to_open("");
    assert!(mac.place_of("sidebar").is_some());
}

#[test]
fn a_click_opens_a_draft_or_goes_to_its_tab() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two"), ("old/a.md", "three")]);
    assert_eq!(
        mac.sidebar(),
        ["Untitled 0 *", "blog", "  a 1", "  b 1", "  old", "    a 1"]
    );
    mac.click("row b");
    assert_eq!(mac.tabs(), "[b.md]");
    assert_eq!(
        mac.sidebar(),
        ["blog", "  a 1", "  b 1 *", "  old", "    a 1"]
    );
    assert!(mac.is_in_text());
    let path = mac.path("a.md");
    mac.act(|window, view, cx| {
        window.open(path.clone(), view, cx);
        window.open(path, view, cx);
    });
    mac.app().run_until_parked();
    mac.click("row b");
    assert_eq!(mac.tabs(), "[b.md] a.md");
    mac.type_text("x ");
    mac.app().run_until_parked();
    mac.press("cmd-2");
    assert_eq!(
        mac.sidebar(),
        ["blog", "  a 1 *", "  b 2", "  old", "    a 1"]
    );
    assert_eq!(mac.file("b.md").unwrap(), "two", "it isn't saved yet");

    fs::remove_file(mac.path("old/a.md")).unwrap();
    mac.press("cmd-w");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.sidebar(), ["blog", "  a 1", "  b 2 *", "  old"]);
}

#[test]
fn a_draft_that_cannot_be_opened_from_the_sidebar_is_reported() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two")]);
    mac.click("row a");
    fs::remove_file(mac.path("b.md")).unwrap();
    mac.click("row b");
    assert!(
        mac.problem().contains("“b.md” can't be opened"),
        "{}",
        mac.problem()
    );
    assert_eq!(mac.tabs(), "[a.md]");
}

#[test]
fn long_names_take_two_lines_only_for_the_draft_that_shows() {
    let long =
        "Ten loaves in ten days, and what each of them taught me about rye flour and salt.md";
    let mac = with_folder(&[(long, "one"), ("x.md", "two")]);
    let tokens = mac.read(|window, _| window.tokens.clone());
    let place = |name: &'static str| mac.place_of(name).unwrap();
    let name =
        "row Ten loaves in ten days, and what each of them taught me about rye flour and salt";
    assert_eq!(place(name).size.height, tokens.sidebar_row_height);
    mac.click(name);
    let two_lines = tokens.sidebar_row_height + tokens.sidebar_line_height;
    assert_eq!(place(name).size.height, two_lines);
    assert_eq!(place("row x").size.height, tokens.sidebar_row_height);
}

#[test]
fn sections_follow_the_text_and_the_cursor() {
    let mac = Mac::with_draft(&format!("⟦⟧{SECTIONS}"));
    let sections = |mac: &Mac| mac.sidebar().split_off(1);
    mac.press("cmd-down");
    mac.type_text("## Salt");
    mac.app().run_until_parked();
    let expected = [
        "  Opening 3",
        "  Flour 2",
        "    Old 1",
        "  Water 3",
        "  Salt 1 |",
    ];
    assert_eq!(sections(&mac), expected);
    mac.press("cmd-up");
    assert_eq!(sections(&mac)[0], "  Opening 3 |");

    mac.click("row Water");
    let water = mac.text().find("Water").unwrap();
    let mut text = mac.text();
    text.insert_str(water, "⟦⟧");
    assert_eq!(mac.marked(), text);
    assert!(mac.is_in_text());
    assert_eq!(sections(&mac)[3], "  Water 3 |");
    mac.type_text("Warm ");
    mac.app().run_until_parked();
    assert_eq!(sections(&mac)[3], "  Warm Water 4 |");
    mac.click("row Opening");
    mac.type_text("x");
    assert!(mac.text().contains("\nxone two"), "{}", mac.text());

    mac.click("twist post");
    assert_eq!(mac.sidebar(), ["> post 11 *"]);
    mac.click("twist post");
    assert_eq!(mac.sidebar().len(), 6);
}

#[test]
fn a_section_goes_to_the_top_of_the_page() {
    let lines = "Words in a line.\n\n".repeat(60);
    let text = format!("# One\n\n{lines}## Two\n\n{lines}## Three\n\n{lines}");
    let mac = Mac::with_draft(&format!("⟦⟧{text}"));
    let tokens = mac.read(|window, _| window.tokens.clone());
    for (row, heading) in [
        ("row Three", "Three"),
        ("row Two", "Two"),
        ("row Opening", "One"),
    ] {
        mac.click(row);
        let start = text.find(heading).unwrap();
        mac.select(start, start + heading.len());
        mac.place_of(row);
        let editor = mac.read(|window, cx| window.editor(cx));
        let distance = mac.app().update(|cx| {
            editor.update(cx, |editor, _| {
                editor.selection_boxes()[0].top() - editor.bounds().top()
            })
        });
        let is_near_top = (px(0.)..=tokens.page_margin).contains(&distance);
        assert!(is_near_top, "{row}: {distance}");
    }
}

#[test]
fn a_section_that_is_chosen_right_after_typing_is_still_the_right_one() {
    let go = |window: &mut DraftWindow, view: &mut Window, cx: &mut Context<DraftWindow>| {
        let draft = window.draft.entity_id();
        window.sidebar.update(cx, |_, cx| {
            cx.emit(SidebarEvent::GoToPart { draft, part: 3 });
        });
        window.focus_editor(view, cx);
    };
    let typed = |mac: &Mac, text: &str| {
        let editor = mac.read(|window, cx| window.editor(cx));
        mac.app().update(|cx| {
            editor.update(cx, |editor, cx| editor.run(&Command::Type(text.into()), cx));
        });
    };
    let mac = Mac::with_draft(&format!("⟦⟧{SECTIONS}"));
    mac.press("down down");
    typed(&mac, "more ");
    mac.act(go);
    mac.app().run_until_parked();
    let water = |mac: &Mac| mac.text().replace("## Water", "## ⟦⟧Water");
    assert_eq!(mac.marked(), water(&mac));

    mac.press("cmd-up");
    mac.compose("か");
    mac.act(go);
    mac.app().run_until_parked();
    assert_eq!(mac.marked(), water(&mac));
    assert!(mac.text().starts_with("# かRye"), "{}", mac.text());

    mac.press("cmd-up");
    typed(&mac, "a");
    mac.act(go);
    typed(&mac, "b");
    mac.app().run_until_parked();
    assert!(mac.marked().starts_with("# ab⟦⟧"), "{}", mac.marked());
}

#[test]
fn a_section_that_is_chosen_right_after_a_heading_comes_or_goes_is_still_the_right_one() {
    let check = |text: &str, command: Command, expected: &str| {
        let mac = Mac::with_draft(text);
        let water = mac.sidebar().iter().position(|row| row.contains("Water"));
        let part = water.unwrap() - 1;
        let editor = mac.read(|window, cx| window.editor(cx));
        mac.act(|window, view, cx| {
            editor.update(cx, |editor, cx| editor.run(&command, cx));
            let draft = window.draft.entity_id();
            window.sidebar.update(cx, |_, cx| {
                cx.emit(SidebarEvent::GoToPart { draft, part });
            });
            window.focus_editor(view, cx);
        });
        mac.app().run_until_parked();
        assert_eq!(mac.marked(), expected);
    };
    check(
        "one\n\n⟦⟧## Flour\n\ntwo\n\n## Water\n\nthree\n",
        Command::Paste("## Salt\n\n".into()),
        "one\n\n## Salt\n\n## Flour\n\ntwo\n\n## ⟦⟧Water\n\nthree\n",
    );
    check(
        "one\n\n⟦## Flour\n\ntwo\n\n⟧## Water\n\nthree\n\n## Salt\n\nfour\n",
        Command::Backspace,
        "one\n\n## ⟦⟧Water\n\nthree\n\n## Salt\n\nfour\n",
    );
}

#[test]
fn groups_close_and_open_again_for_the_draft_that_shows() {
    let mac = with_folder(&[("a.md", "one"), ("old/b.md", "two"), ("old/c.md", "three")]);
    mac.click("row a");
    mac.click("row old");
    assert_eq!(mac.sidebar(), ["blog", "  a 1 *", "  > old"]);
    mac.become_active();
    assert_eq!(mac.sidebar(), ["blog", "  a 1 *", "  > old"]);
    mac.open("old/b.md");
    let open = ["blog", "  a 1", "  old", "    b 1 *", "    c 1"];
    assert_eq!(mac.sidebar(), open);

    mac.click("row blog");
    assert_eq!(mac.sidebar(), ["> blog"]);
    mac.become_active();
    assert_eq!(mac.sidebar(), ["> blog"]);
    mac.press("cmd-1");
    assert_eq!(mac.sidebar()[..2], ["blog", "  a 1 *"]);
    mac.click("twist blog");
    assert_eq!(mac.sidebar(), ["> blog"]);
    mac.click("twist blog");
    assert_eq!(mac.sidebar()[..2], ["blog", "  a 1 *"]);
}

#[test]
fn a_change_by_another_app_shows_once_the_window_is_active() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two"), ("old/c.md", "three")]);
    mac.files.read.lock().unwrap().clear();
    mac.become_active();
    assert_eq!(*mac.files.read.lock().unwrap(), [""; 0]);
    mac.write("b.md", "two and more");
    mac.write("new.md", "four five");
    fs::rename(mac.path("old"), mac.path("older")).unwrap();
    let before = mac.sidebar();
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.sidebar(), before);
    mac.become_active();
    assert_eq!(
        mac.sidebar(),
        [
            "Untitled 0 *",
            "blog",
            "  a 1",
            "  b 3",
            "  new 2",
            "  older",
            "    c 1"
        ]
    );
    assert_eq!(*mac.files.read.lock().unwrap(), ["b.md", "new.md", "c.md"]);
}

#[test]
fn a_folder_that_cannot_be_read_never_stops_writing() {
    let mut mac = with_folder(&[("a.md", "one"), ("locked/b.md", "two")]);
    mac.click("row a");
    let lock = |mac: &Mac, name: &str, mode| {
        fs::set_permissions(mac.path(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    lock(&mac, "locked", 0o000);
    mac.become_active();
    let expected = [
        "blog",
        "  a 1 *",
        "  locked",
        "    Pliny can't read this folder.",
    ];
    assert_eq!(mac.sidebar(), expected);
    lock(&mac, "locked", 0o700);

    let away = mac.folder.path().join("away");
    fs::rename(mac.path(""), &away).unwrap();
    mac.become_active();
    let gone = "  This folder is gone. It was moved, renamed or deleted, or its disk isn't there.";
    assert_eq!(mac.sidebar(), ["a 1 *", "blog", gone]);
    assert!(mac.place_of("add folder").is_some());
    mac.type_text("still ");
    assert_eq!(mac.text(), "still one");
    mac.wait(LONG_ENOUGH);
    mac.quit();
    mac.launch();
    assert_eq!(mac.sidebar(), ["Untitled 0 *", "blog", gone]);
    mac.type_text("new");
    assert_eq!(mac.text(), "new");

    fs::rename(&away, mac.folder.path().join("blog")).unwrap();
    mac.press("f6 f6 tab tab");
    mac.become_active();
    assert_eq!(
        mac.sidebar(),
        ["Untitled 1 *", "blog", "  a 1", "  locked", "    b 1"]
    );
    assert!(mac.place_of("add folder").is_none());
    mac.press("down");
    assert_eq!(mac.highlighted(), "blog", "the rows have the focus");
}

#[test]
fn a_new_draft_starts_in_a_listed_folder_without_a_file() {
    let mac = with_folders(
        &["posts", "notes"],
        &[("posts/a.md", "one"), ("notes/old/b.md", "two")],
    );
    mac.click("row a");
    let before = mac.listing();
    mac.click("new draft");
    assert_eq!(mac.tabs(), "a.md [Untitled]");
    let rows = [
        "Untitled 0 *",
        "posts",
        "  a 1",
        "notes",
        "  old",
        "    b 1",
    ];
    assert_eq!(mac.sidebar(), rows);
    assert!(mac.is_in_text());
    assert_eq!(mac.listing(), before);
    mac.type_text("two three");
    let offered = |mac: &Mac, chosen: Option<PathBuf>| {
        let mut offered = None;
        mac.press("cmd-s");
        mac.app().simulate_new_path_selection(|folder| {
            offered = Some(folder.to_path_buf());
            chosen
        });
        mac.app().run_until_parked();
        offered.unwrap()
    };
    assert_eq!(offered(&mac, None), mac.path("posts"), "the first folder");

    mac.press("f6 f6 down down down down");
    assert_eq!(mac.highlighted(), "old");
    mac.press("escape");
    let old = mac.path("notes/old");
    assert_eq!(offered(&mac, Some(old.join("c.md"))), old);
    assert_eq!(
        mac.sidebar(),
        ["posts", "  a 1", "notes", "  old", "    b 1", "    c 2 *"]
    );
}

#[test]
fn a_narrow_window_is_for_the_draft() {
    let mac = with_folder(&[("a.md", SECTIONS), ("b.md", "two")]);
    let tokens = mac.read(|window, _| window.tokens.clone());
    mac.click("row a");
    let narrowest = tokens.sidebar_width + tokens.draft_least_width;
    mac.resize(narrowest, px(600.));
    let page = mac.place_of("tabs").unwrap();
    assert!(mac.place_of("sidebar").is_some());
    assert_eq!(page.left(), tokens.sidebar_width + tokens.side_padding);
    mac.press("f6 f6");
    mac.resize(narrowest - px(1.), px(600.));
    assert!(mac.place_of("sidebar").is_none() && mac.is_in_text());

    mac.resize(tokens.smallest_window.width, tokens.smallest_window.height);
    let tabs = mac.place_of("tabs");
    mac.click("sidebar button");
    assert!(!mac.is_in_text());
    assert_eq!(mac.place_of("tabs"), tabs, "the text stays where it is");
    for leave in [
        &(|mac: &Mac| mac.press("escape")) as &dyn Fn(&Mac),
        &|mac| mac.press("f6"),
        &|mac| mac.click("sidebar button"),
        &|mac| mac.click("row Water"),
        &|mac| mac.click("row b"),
        &|mac| mac.click("new draft"),
        &|mac| mac.click_at(point(px(400.), px(200.)), 1),
    ] {
        if mac.place_of("sidebar").is_none() {
            mac.press("cmd-\\");
        }
        assert!(mac.place_of("sidebar").is_some());
        leave(&mac);
        assert!(mac.place_of("sidebar").is_none() && mac.is_in_text());
    }
    mac.press("cmd-\\");
    mac.resize(narrowest, px(600.));
    assert!(mac.place_of("sidebar").is_some());
    mac.resize(narrowest - px(1.), px(600.));
    assert!(
        mac.place_of("sidebar").is_none(),
        "it isn't open over the text any more"
    );
}

#[test]
fn the_sidebar_works_with_the_keyboard() {
    let mac = with_folder(&[
        ("a.md", SECTIONS),
        ("old/b.md", "two"),
        ("old/c.md", "three"),
    ]);
    mac.click("row a");
    mac.press("f6 f6");
    let press = |keys| {
        mac.press(keys);
        mac.highlighted()
    };
    assert_eq!(mac.highlighted(), "a");
    assert_eq!(press("down down"), "Flour");
    assert_eq!(press("down"), "Old");
    assert_eq!(press("left"), "Flour");
    assert_eq!(press("left"), "a");
    assert_eq!(press("left"), "a");
    assert_eq!(
        mac.sidebar(),
        ["blog", "  > a 9 *", "  old", "    b 1", "    c 1"]
    );
    assert_eq!(press("right"), "a");
    assert_eq!(press("right"), "Opening");
    assert_eq!(press("right"), "Opening");
    assert_eq!(press("end"), "c");
    assert_eq!(press("down"), "c");
    assert_eq!(press("left"), "old");
    assert_eq!(press("enter"), "old");
    assert!(mac.sidebar().contains(&"  > old".into()));
    assert_eq!(press("home up"), "blog");
    assert_eq!(press("end right down"), "b");
    assert!(!mac.is_in_text());
    mac.press("escape");
    assert!(mac.is_in_text());
    mac.press("f6 f6");
    assert_eq!(mac.highlighted(), "b");
    mac.press("enter");
    assert_eq!(mac.tabs(), "a.md [b.md]");
    assert!(mac.is_in_text());
    mac.press("f6 f6 up up enter");
    assert_eq!(mac.tabs(), "[a.md] b.md");
    mac.press("f6 f6 down down down down enter x");
    assert!(mac.text().contains("## xWater"));
    mac.press("f6 f6 tab tab tab enter");
    assert_eq!(mac.tabs(), "a.md b.md [Untitled]");
    mac.press("f6 f6 down shift-tab space");
    assert_eq!(mac.tabs(), "a.md b.md Untitled [Untitled 2]");
    assert!(mac.is_in_text());
}

#[test]
fn a_row_that_is_chosen_with_keys_is_on_screen() {
    let names: Vec<String> = (0..200).map(|index| format!("{index}.md")).collect();
    let drafts: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "one")).collect();
    let mac = with_folder(&drafts);
    let rows = mac.place_of("sidebar rows").unwrap();
    let is_shown = |name| {
        let place = mac.place_of(name);
        place.is_some_and(|place| place.top() >= rows.top() && place.bottom() <= rows.bottom())
    };
    assert!(is_shown("row 0") && !is_shown("row 199"));
    mac.press("f6 f6 end");
    assert!(is_shown("row 199") && !is_shown("row 0"));
    mac.press("up");
    let place = mac.place_of("row 199");
    assert!(is_shown("row 199"), "it doesn't scroll without a reason");
    mac.become_active();
    assert_eq!(mac.place_of("row 199"), place);
    mac.press("home");
    assert!(is_shown("row 0"));
    mac.open("120.md");
    assert!(is_shown("row 120"));
}

#[test]
fn screen_readers_get_the_sidebar_as_a_tree() {
    let mac = with_folder(&[("a.md", SECTIONS), ("old/b.md", "two")]);
    mac.click("row a");
    mac.press("f6 f6 down");
    let tree = mac.accessibility_tree();
    let has = |label: &str, expected: &[&str]| {
        let described = described(&tree, label);
        for expected in expected {
            assert!(
                described.contains(expected),
                "{described} has no {expected}"
            );
        }
    };
    let item = "\"role\": \"TreeItem\"";
    has("Drafts", &["\"role\": \"Tree\""]);
    has(
        "Hide sidebar",
        &["\"expanded\": true", "\"keyboard_shortcut\": \"⌘\\\\\""],
    );
    has("blog", &[item, "\"level\": 1", "\"expanded\": true"]);
    has("Remove blog from the sidebar", &["\"role\": \"Button\""]);
    has(
        "Flour",
        &[item, "\"description\": \"2 words\"", "\"level\": 3"],
    );
    has(
        "Opening",
        &["\"description\": \"3 words. The cursor is here\""],
    );
    has("Old", &["\"level\": 4"]);
    has("old", &[item, "\"level\": 2", "\"expanded\": true"]);
    has("b", &[item, "\"level\": 3", "\"selected\": false"]);
    assert!(
        !tree.contains("\"active_descendant_focus\": null"),
        "{tree}"
    );
}

#[test]
fn names_show_before_their_word_counts() {
    let mut mac = Mac::new();
    for index in 0..120 {
        mac.write(&format!("{index}.md"), "one two");
    }
    let settings = Settings {
        folders: vec![mac.path("")],
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    mac.launch_seeded(0);
    let mut seen = Vec::new();
    while seen.last() != Some(&(122, 120)) {
        assert!(mac.app().executor().tick(), "{seen:?}");
        let rows = mac.sidebar();
        let has_count = |row: &&String| row.trim_start().ends_with(" 2");
        let counted = rows.iter().filter(has_count).count();
        let state = (rows.len(), counted);
        if seen.last() != Some(&state) {
            seen.push(state);
        }
    }
    let looking = ["Untitled 0 *", "blog", "  Looking for drafts…"];
    assert_eq!(seen[0], (looking.len(), 0));
    assert_eq!(seen[1..], [(122, 0), (122, 50), (122, 100), (122, 120)]);
}

#[test]
fn what_is_found_in_one_folder_does_not_end_up_in_another() {
    let mac = with_folders(&[], &[("one/a.md", "one"), ("two/a.md", "one two")]);
    let check = |is_done: bool| {
        let rows = mac.sidebar();
        for (name, words) in [("one", 1), ("two", 2)] {
            let Some(head) = rows.iter().position(|row| row == name) else {
                continue;
            };
            let below = &rows[head + 1];
            let is_right = *below == format!("  a {words}")
                || !is_done && (below == "  a" || below == "  Looking for drafts…");
            assert!(is_right, "{rows:?}");
        }
        rows
    };
    for steps in 0..16 {
        for name in ["one", "two"] {
            let path = mac.path(name);
            mac.act(|window, _, cx| {
                window.sidebar.update(cx, |sidebar, cx| {
                    for listed in sidebar.folders() {
                        sidebar.remove_folder(&listed, cx);
                    }
                    sidebar.add_folder(path, cx);
                });
            });
            mac.go_on(steps);
            check(false);
        }
    }
    mac.app().run_until_parked();
    assert!(check(true).contains(&"  a 2".to_string()));
}

const TWO_FOLDERS: [(&str, &str); 4] = [
    ("posts/rye.md", "one"),
    ("posts/old/wheat.md", "one two"),
    ("notes/salt.md", "one two three"),
    ("other/oats.md", "one two three four"),
];

const TWO_FOLDERS_ROWS: [&str; 7] = [
    "Untitled 0 *",
    "posts",
    "  rye 1",
    "  old",
    "    wheat 2",
    "notes",
    "  salt 3",
];

#[test]
fn each_listed_folder_shows_its_own_drafts() {
    let mut mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    assert_eq!(mac.sidebar(), TWO_FOLDERS_ROWS);
    assert!(mac.place_of("add folder").is_none());

    mac.click("row salt");
    mac.click("row posts");
    assert_eq!(mac.sidebar(), ["> posts", "notes", "  salt 3 *"]);
    mac.click("row posts");
    mac.click("row rye");
    assert_eq!(mac.tabs(), "salt.md [rye.md]");
    mac.write("notes/pepper.md", "one");
    mac.become_active();
    let rows = [
        "posts",
        "  rye 1 *",
        "  old",
        "    wheat 2",
        "notes",
        "  pepper 1",
        "  salt 3",
    ];
    assert_eq!(mac.sidebar(), rows);

    mac.quit();
    mac.launch();
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(
        mac.remembered_folders(),
        [mac.path("posts"), mac.path("notes")]
    );
}

#[test]
fn another_folder_is_added_from_the_sidebar_with_the_mouse_or_the_keys() {
    let mac = with_folders(&["posts"], &TWO_FOLDERS);
    assert!(mac.place_of("add folder").is_none());
    let choose = |name: &str| {
        let folder = mac.path(name);
        mac.app().simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files);
            Some(vec![folder])
        });
        mac.app().run_until_parked();
    };
    mac.click("add another folder");
    choose("notes");
    assert_eq!(mac.sidebar(), TWO_FOLDERS_ROWS);
    assert_eq!(
        mac.remembered_folders(),
        [mac.path("posts"), mac.path("notes")]
    );
    assert_eq!(mac.highlighted(), "notes");

    mac.press("escape");
    assert!(mac.is_in_text());
    mac.press("f6 f6 tab enter");
    choose("other");
    let mut rows = TWO_FOLDERS_ROWS.to_vec();
    rows.extend(["other", "  oats 4"]);
    assert_eq!(mac.sidebar(), rows);
    mac.press("tab tab tab tab");
    assert_eq!(mac.highlighted(), "other", "the keys come back to the rows");
    mac.press("shift-tab shift-tab shift-tab space");
    mac.app().simulate_path_prompt_response(|_| None);
    mac.app().run_until_parked();
    assert_eq!(mac.sidebar(), rows);

    for name in ["remove posts", "remove notes", "remove other"] {
        mac.click(name);
    }
    assert!(mac.place_of("add another folder").is_none());
    assert!(mac.place_of("add folder").is_some());
}

#[test]
fn a_folder_that_is_added_again_is_only_looked_at_again() {
    let mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    mac.write("notes/pepper.md", "one");
    let link = mac.folder.path().join("link to notes");
    std::os::unix::fs::symlink(mac.path("notes"), &link).unwrap();
    mac.add_folder(link);
    let mut rows = TWO_FOLDERS_ROWS.to_vec();
    rows.insert(6, "  pepper 1");
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "notes");
    assert!(!mac.is_in_text());
    assert_eq!(
        mac.remembered_folders(),
        [mac.path("posts"), mac.path("notes")]
    );

    mac.click("row notes");
    assert_eq!(mac.sidebar().last().unwrap(), "> notes");
    mac.add_folder(mac.path("notes"));
    assert_eq!(mac.sidebar(), rows, "it opens");
}

#[test]
fn a_folder_inside_a_listed_one_only_opens_its_group() {
    let mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    fs::create_dir_all(mac.path("posts/empty/deeper")).unwrap();
    mac.become_active();
    let rows = [
        "Untitled 0 *",
        "posts",
        "  rye 1",
        "  empty",
        "    deeper",
        "  old",
        "    wheat 2",
        "notes",
        "  salt 3",
    ];
    assert_eq!(mac.sidebar(), rows);
    mac.click("row old");
    mac.click("row posts");
    assert_eq!(mac.sidebar()[1], "> posts");
    mac.add_folder(mac.path("posts/old"));
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "old");
    assert_eq!(
        mac.remembered_folders(),
        [mac.path("posts"), mac.path("notes")]
    );

    mac.click("row empty");
    mac.click("row posts");
    mac.add_folder(mac.path("posts/empty/deeper"));
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "deeper", "also without drafts");
    mac.add_folder(mac.path("posts/empty"));
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "empty");

    fs::create_dir_all(mac.path("posts/empty/.hidden/inside")).unwrap();
    mac.add_folder(mac.path("posts/empty/.hidden/inside"));
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "empty", "the nearest folder with a row");
    assert_eq!(mac.remembered_folders().len(), 2);
}

#[test]
fn a_folder_around_listed_ones_takes_their_place() {
    let mut mac = with_folders(&["other", "posts/old", "notes"], &TWO_FOLDERS);
    let before = [
        "Untitled 0 *",
        "other",
        "  oats 4",
        "old",
        "  wheat 2",
        "notes",
        "  salt 3",
    ];
    assert_eq!(mac.sidebar(), before);
    mac.add_folder(mac.path("posts"));
    let rows = [
        "Untitled 0 *",
        "other",
        "  oats 4",
        "posts",
        "  rye 1",
        "  old",
        "    wheat 2",
        "notes",
        "  salt 3",
    ];
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "posts");

    mac.add_folder(mac.path(""));
    let rows = [
        "Untitled 0 *",
        "blog",
        "  notes",
        "    salt 3",
        "  other",
        "    oats 4",
        "  posts",
        "    rye 1",
        "    old",
        "      wheat 2",
    ];
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.remembered_folders(), [mac.path("")]);
    mac.quit();
    mac.launch();
    assert_eq!(mac.sidebar(), rows);
}

#[test]
fn a_folder_leaves_the_sidebar_and_nothing_else() {
    let mut mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    mac.click("row rye");
    mac.click("row salt");
    let before = mac.listing();
    mac.click("remove notes");
    let rows = ["salt 3 *", "posts", "  rye 1", "  old", "    wheat 2"];
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.tabs(), "rye.md [salt.md]");
    assert_eq!(mac.listing(), before);
    assert_eq!(mac.remembered_folders(), [mac.path("posts")]);
    mac.type_text("zero ");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("notes/salt.md").unwrap(), "zero one two three");

    mac.quit();
    mac.launch();
    let rows = ["salt 4 *", "posts", "  rye 1", "  old", "    wheat 2"];
    assert_eq!(mac.sidebar(), rows);

    mac.press("f6 f6 down down delete");
    assert_eq!(mac.sidebar(), rows, "a draft stays");
    mac.press("up backspace");
    assert_eq!(mac.sidebar(), ["salt 4 *"]);
    assert!(mac.place_of("add folder").is_some());
    assert!(mac.remembered_folders().is_empty());
    assert_eq!(mac.tabs(), "rye.md [salt.md]");
    mac.type_text("x");
    assert_eq!(
        mac.text(),
        "zero one two three",
        "the keys aren't for the text"
    );

    mac.add_folder(mac.path("notes"));
    assert_eq!(mac.sidebar(), ["notes", "  salt 4 *"]);
    assert_eq!(mac.listing(), before);
}

#[test]
fn the_button_that_removes_a_folder_is_in_its_row() {
    let mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    let tokens = mac.read(|window, _| window.tokens.clone());
    let row = mac.place_of("row posts").unwrap();
    let button = mac.place_of("remove posts").unwrap();
    assert_eq!(row.size.height, tokens.sidebar_row_height);
    assert!(row.contains(&button.origin) && row.contains(&button.bottom_right()));
    mac.press("f6 f6 down");
    assert_eq!(mac.highlighted(), "posts");
    assert_eq!(mac.place_of("remove posts"), Some(button), "nothing moves");
    mac.click("row posts");
    assert_eq!(
        mac.sidebar()[1],
        "> posts",
        "a click beside the button is for the row"
    );
}

#[test]
fn a_folder_that_cannot_be_read_hides_nothing_of_the_others() {
    let mut mac = with_folders(&["posts", "notes", "gone"], &TWO_FOLDERS);
    fs::remove_dir(mac.path("gone")).unwrap();
    fs::set_permissions(mac.path("notes"), fs::Permissions::from_mode(0o000)).unwrap();
    mac.become_active();
    let gone = "  This folder is gone. It was moved, renamed or deleted, or its disk isn't there.";
    let rows = [
        "Untitled 0 *",
        "posts",
        "  rye 1",
        "  old",
        "    wheat 2",
        "notes",
        "  Your account can't read this folder.",
        "gone",
        gone,
    ];
    assert_eq!(mac.sidebar(), rows);
    assert!(mac.place_of("add folder").is_none());
    mac.click("row rye");
    assert_eq!(mac.tabs(), "[rye.md]");
    mac.press("f6 f6 end");
    assert_eq!(mac.highlighted(), gone.trim_start());
    mac.press("enter left");
    assert_eq!(mac.highlighted(), "gone");
    mac.press("left");
    assert_eq!(mac.sidebar().last().unwrap(), "> gone");

    mac.quit();
    mac.launch();
    fs::set_permissions(mac.path("notes"), fs::Permissions::from_mode(0o700)).unwrap();
    mac.become_active();
    assert_eq!(mac.sidebar()[4..], ["notes", "  salt 3", "gone", gone]);
}

#[test]
fn the_keys_go_through_every_listed_folder() {
    let mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    mac.press("f6 f6");
    let press = |keys| {
        mac.press(keys);
        mac.highlighted()
    };
    assert_eq!(mac.highlighted(), "Untitled");
    assert_eq!(press("down"), "posts");
    assert_eq!(press("right"), "rye");
    assert_eq!(press("down down down"), "notes");
    assert_eq!(press("down"), "salt");
    assert_eq!(press("left"), "notes");
    assert_eq!(press("left"), "notes");
    assert_eq!(mac.sidebar().last().unwrap(), "> notes");
    assert_eq!(press("up"), "wheat");
    assert_eq!(press("left"), "old");
    assert_eq!(press("left"), "old");
    assert_eq!(press("left"), "posts");
    assert_eq!(press("enter"), "posts");
    assert_eq!(mac.sidebar(), ["Untitled 0 *", "> posts", "> notes"]);
    assert_eq!(press("end"), "notes");
    assert_eq!(press("right right"), "salt");
    assert_eq!(press("home down right down down"), "old");
    assert_eq!(press("right"), "old");
    assert_eq!(press("end"), "salt");
    mac.press("enter");
    assert_eq!(mac.tabs(), "[salt.md]");
    assert!(mac.is_in_text());
    mac.press("f6 f6");
    assert_eq!(mac.highlighted(), "salt");
}

#[test]
fn a_draft_follows_the_settings_of_the_folder_it_is_in() {
    let mut mac = Mac::new();
    mac.set_substitutions(english_quotes_and_on_my_way());
    for name in ["posts", "notes", "notes/old"] {
        fs::create_dir_all(mac.path(name)).unwrap();
        mac.write(&format!("{name}/a.md"), "");
    }
    let off = ProjectSettings {
        substitutes_text: false,
    };
    off.save(&*mac.files, &mac.path("notes")).unwrap();
    let settings = Settings {
        folders: vec![mac.path("posts"), mac.path("notes")],
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    mac.launch();
    let typed = |mac: &Mac, name: &str| {
        mac.open(name);
        mac.press("cmd-a");
        mac.type_keys("\"omw\" ");
        mac.text()
    };
    assert_eq!(typed(&mac, "posts/a.md"), "“On my way!” ");
    assert_eq!(typed(&mac, "notes/a.md"), "\"omw\" ");
    assert_eq!(typed(&mac, "notes/old/a.md"), "\"omw\" ");
    mac.press("cmd-1");
    mac.type_keys("'");
    assert_eq!(mac.text(), "“On my way!” ‘", "each tab keeps its own");

    mac.click("remove notes");
    assert_eq!(typed(&mac, "notes/a.md"), "“On my way!” ");
    off.save(&*mac.files, &mac.path("posts")).unwrap();
    mac.add_folder(mac.path("notes"));
    assert_eq!(typed(&mac, "notes/old/a.md"), "\"omw\" ");
    mac.add_folder(mac.path("posts"));
    assert_eq!(typed(&mac, "posts/a.md"), "\"omw\" ");
}

#[test]
fn an_enormous_folder_says_that_it_is_cut() {
    let mac = Mac::with_new_draft();
    for index in 0..5001 {
        mac.write(&format!("{index}.md"), "");
    }
    mac.press("cmd-shift-o");
    mac.choose_to_open("");
    let rows = mac.sidebar();
    assert_eq!(rows.len(), 5003);
    assert_eq!(rows[1], "blog");
    assert!(rows[2].contains("too much in this folder"), "{}", rows[2]);
}

impl Mac {
    fn reading(&self) -> Reading {
        self.read(|window, cx| window.settings.read(cx).get().reading)
    }

    fn mode(&self) -> ViewMode {
        self.read(|window, cx| window.editor(cx).read(cx).viewpoint().mode())
    }

    fn has_options(&self) -> bool {
        self.place_of("options").is_some()
    }

    fn theme(&self) -> Theme {
        self.read(|window, cx| window.settings.read(cx).get().theme)
    }
}

const TYPEWRITER: Reading = Reading {
    face: Face::Typewriter,
    size: TextSize::LARGEST,
    line_spacing: LineSpacing::Open,
    column: Column::Wide,
};

#[test]
fn every_view_option_applies_at_once_and_comes_back() {
    let mut mac = Mac::with_post();
    let flour = POST.find("flour").unwrap();
    mac.select(flour, flour + 5);
    let selected = |mac: &Mac| {
        let editor = mac.read(|window, cx| window.editor(cx));
        mac.place_of("view");
        let mut window = mac.window_context();
        window.update(|_, cx| editor.update(cx, |editor, _| editor.selection_boxes()))
    };
    mac.click("view");
    assert!(mac.has_options() && mac.is_in_text());
    for name in [
        "Column Wide",
        "Reading font Courier Prime",
        "Line spacing Open",
        "Markdown symbols Faded",
        "Appearance Dark",
        "Planet Mars",
    ] {
        let before = selected(&mac);
        mac.click(name);
        assert!(mac.has_options() && mac.is_in_text(), "{name}");
        let is_moved = ["Column", "Reading", "Line"]
            .iter()
            .any(|it| name.starts_with(it));
        assert_eq!(selected(&mac) != before, is_moved, "{name}");
    }
    let before = selected(&mac);
    for _ in 0..20 {
        mac.click("Larger text");
    }
    let after = selected(&mac);
    assert!(after[0].size.height > before[0].size.height);
    let mars = Theme {
        planet: Planet::Mars,
        ..DARK_LAND
    };
    let check = |mac: &Mac| {
        assert_eq!(mac.reading(), TYPEWRITER);
        assert_eq!(mac.mode(), ViewMode::Faded);
        let expected = WindowTokens::new(mars, Shade::Dark, TYPEWRITER);
        assert_eq!(mac.read(|window, _| window.tokens.clone()), expected);
    };
    check(&mac);
    assert_eq!(mac.checked(), ["Dark", "Mars"]);
    mac.press("escape");
    assert!(!mac.has_options() && mac.is_in_text());
    mac.press("cmd-n");
    assert_eq!(mac.mode(), ViewMode::Faded, "new tabs start with it");
    assert_eq!(mac.file("post.md").unwrap(), POST);

    mac.press("cmd-shift-w");
    mac.check_is_closed();
    mac.launch();
    check(&mac);
    mac.press("cmd-n");
    check(&mac);
}

#[test]
fn the_text_size_has_shortcuts_and_an_end() {
    let mac = Mac::with_post();
    let size = || mac.reading().size.get();
    mac.press("cmd-+ cmd-=");
    assert_eq!(size(), 21);
    mac.press("cmd--");
    assert_eq!(size(), 20);
    mac.press("cmd-0");
    assert_eq!(size(), 19);
    for _ in 0..30 {
        mac.run(SmallerText);
    }
    assert_eq!(size(), TextSize::SMALLEST.get());
    mac.click("view");
    assert!(mac.is_dimmed("Smaller text") && !mac.is_dimmed("Larger text"));
    mac.click("Smaller text");
    for _ in 0..30 {
        mac.run(LargerText);
    }
    assert_eq!(size(), TextSize::LARGEST.get());
    assert!(!mac.is_dimmed("Smaller text") && mac.is_dimmed("Larger text"));
    mac.run(UsualTextSize);
    assert_eq!(size(), 19);
    assert_eq!(mac.text(), POST);
}

#[test]
fn symbols_change_in_the_tab_that_shows_and_in_new_ones() {
    let mac = with_drafts(&[("a.md", "**one**"), ("b.md", "two")]);
    mac.press("cmd-/");
    assert_eq!(mac.mode(), ViewMode::Faded);
    mac.press("cmd-1");
    assert_eq!(mac.mode(), ViewMode::Hidden, "the other tab keeps its own");
    mac.press("cmd-n");
    assert_eq!(mac.mode(), ViewMode::Faded);
    mac.click("view");
    let is_chosen = |name| {
        let tree = mac.accessibility_tree();
        described(&tree, name).contains("\"toggled\": \"True\"")
    };
    assert!(is_chosen("Faded") && !is_chosen("Hidden"));
    mac.click("Markdown symbols Hidden");
    assert!(is_chosen("Hidden") && !is_chosen("Faded"));
    mac.press("escape cmd-n");
    assert_eq!(mac.mode(), ViewMode::Hidden);
}

#[test]
fn the_draft_stays_as_it_is_when_the_view_options_change() {
    let mac = Mac::with_post();
    let change_all = || {
        mac.run(SetReadingFont(Face::Clear));
        mac.run(SetLineSpacing(LineSpacing::Tight));
        mac.run(SetColumn(Column::Narrow));
        mac.run(LargerText);
        mac.run(SetSymbols(ViewMode::Faded));
        mac.run(SetSymbols(ViewMode::Hidden));
    };
    mac.select(2, 5);
    change_all();
    mac.press("cmd-b");
    assert_eq!(mac.text(), POST.replace("Rye", "**Rye**"));
    change_all();
    mac.press("cmd-z");
    assert_eq!(mac.text(), POST);
    assert!(mac.marked().contains("⟦Rye⟧"));
    mac.press("right");

    mac.compose("にほ");
    mac.click("view");
    mac.click("Reading font Source Serif 4");
    mac.click("Markdown symbols Faded");
    mac.click("Larger text");
    change_all();
    assert!(mac.has_options());
    assert_eq!(mac.text(), POST, "the text is still unfinished");
    mac.compose("にほん");
    mac.press("right");
    assert_eq!(mac.text(), POST.replace("Rye", "Ryeにほん"));
    mac.press("cmd-z");
    assert_eq!(mac.text(), POST);
}

#[test]
fn the_view_options_work_with_the_keyboard() {
    let mac = Mac::with_post();
    mac.press("cmd-\\ f6 f6 enter");
    assert!(mac.has_options() && !mac.is_in_text());
    mac.press("right");
    assert_eq!(mac.reading().face, Face::Clear);
    mac.press("left left");
    assert_eq!(mac.reading().face, Face::Typewriter);
    mac.press("right");
    assert_eq!(mac.reading().face, Face::Book);
    mac.press("tab right right left up up down");
    assert_eq!(mac.reading().size.get(), 21);
    mac.press("tab left tab right tab right");
    let reading = mac.reading();
    assert_eq!(reading.line_spacing, LineSpacing::Tight);
    assert_eq!(reading.column, Column::Wide);
    assert_eq!(mac.mode(), ViewMode::Faded);
    mac.press("tab left");
    assert_eq!(mac.theme().appearance, Appearance::Dark);
    mac.press("tab shift-tab tab tab right");
    assert_eq!(mac.theme().side, Side::Land);
    mac.press("shift-tab right right down");
    assert_eq!(mac.theme().planet, Planet::Pluto);
    mac.press("up left");
    assert_eq!(mac.theme().planet, Planet::Mars);
    mac.press("tab right");
    assert_eq!(
        mac.reading().face,
        Face::Clear,
        "Mars has only one main color"
    );
    mac.press("escape");
    assert!(!mac.has_options() && mac.is_in_text());
    assert_eq!(mac.text(), POST);

    mac.click("view");
    mac.press("tab right");
    assert_eq!(mac.reading().face, Face::Typewriter);
    mac.press("escape");
    assert!(mac.is_in_text());
    mac.click("view");
    mac.press("escape");
    assert!(!mac.has_options() && mac.is_in_text());
    mac.click("view");
    mac.type_text("x");
    assert!(!mac.has_options() && mac.text().contains('x'));
}

#[test]
fn screen_readers_get_every_view_option_and_its_state() {
    let mac = Mac::with_post();
    let button = mac.accessibility_tree();
    assert!(described(&button, "View").contains("\"expanded\": false"));
    mac.click("view");
    let tree = mac.accessibility_tree();
    for (label, state) in [
        ("View", "\"expanded\": true"),
        ("This changes how the text looks, not the file.", ""),
        ("Reading font", "\"role\": \"RadioGroup\""),
        ("Size", "\"role\": \"SpinButton\""),
        ("Size", "\"numeric_value\": 19"),
        ("Line spacing", "\"role\": \"RadioGroup\""),
        ("Normal", "\"toggled\": \"True\""),
        ("Tight", "\"toggled\": \"False\""),
        ("Column", "\"role\": \"RadioGroup\""),
        ("Medium", "\"toggled\": \"True\""),
        ("Match System", "\"role\": \"RadioButton\""),
        ("Terra", "\"toggled\": \"True\""),
        ("Luna", "\"toggled\": \"False\""),
        ("Main color", "\"role\": \"RadioGroup\""),
        ("Sea", "\"toggled\": \"True\""),
    ] {
        let description = described(&tree, label);
        assert!(description.contains(state), "{label}: {description}");
    }
}

#[test]
fn the_view_options_fit_and_scroll_in_the_smallest_window() {
    let mac = Mac::with_post();
    let smallest = mac.read(|window, _| window.tokens.smallest_window);
    mac.resize(smallest.width, smallest.height);
    let window = Bounds::new(Point::default(), smallest);
    mac.press("f6 f6 enter");
    for name in [
        "option Reading font",
        "option Size",
        "option Line spacing",
        "option Column",
        "option Markdown symbols",
        "option Appearance",
        "option Planet",
        "option Main color",
        "option Reading font",
    ] {
        let options = mac.place_of("options").unwrap();
        assert_eq!(options.intersect(&window), options);
        let place = mac.place_of(name).unwrap();
        assert_eq!(options.intersect(&place), place, "{name} isn't in view");
        mac.press("tab");
    }
}

#[test]
fn the_planet_in_the_sidebar_opens_the_planets() {
    let mac = with_folder(&[("a.md", "one")]);
    mac.click("planet");
    assert!(mac.has_options() && mac.is_in_text());
    assert!(mac.place_of("option Size").is_none());
    mac.click("Main color Land");
    assert_eq!(mac.theme().side, Side::Land);
    mac.click("Planet Saturn");
    assert_eq!(mac.theme().planet, Planet::Saturn);
    assert!(mac.has_options() && mac.place_of("option Main color").is_none());
    mac.click_at(point(px(700.), px(500.)), 1);
    assert!(!mac.has_options());
    mac.press("f6 f6 tab tab enter");
    assert!(mac.has_options() && !mac.is_in_text());
    mac.press("right");
    assert_eq!(mac.theme().planet, Planet::Uranus);
    mac.press("escape");
    assert!(!mac.has_options() && mac.is_in_text());

    let mac = Mac::with_new_draft();
    let least = mac.read(|window, _| window.tokens.smallest_window);
    mac.resize(least.width, least.height);
    mac.press("cmd-\\");
    mac.click("planet");
    mac.click("Planet Mars");
    assert_eq!(mac.theme().planet, Planet::Mars);
}

#[test]
fn the_planet_below_the_sidebar_needs_a_high_window() {
    let mac = with_folder(&[("a.md", "one")]);
    let tokens = mac.read(|window, _| window.tokens.clone());
    let rows = || {
        let button = mac.place_of("add another folder").unwrap();
        let rows = mac.place_of("sidebar rows").unwrap();
        assert_eq!(rows.bottom(), button.top());
        button.bottom() + tokens.gap
    };
    let least = tokens.horizon_least_window_height;
    mac.resize(px(1100.), least);
    assert_eq!(rows(), least);
    mac.resize(px(1100.), least + px(1.));
    assert_eq!(rows(), least + px(1.) - tokens.horizon_height);
}

#[test]
fn a_planet_is_worked_out_once_and_not_while_typing() {
    let mac = with_folder(&[("a.md", "one")]);
    mac.click("row a");
    mac.click("view");
    let pictures = || {
        mac.place_of("sidebar");
        mac.app().read(|cx| {
            let pictures = cx.global::<Pictures>();
            let mut icons: Vec<_> = pictures
                .icons
                .values()
                .map(|picture| picture.id.0)
                .collect();
            icons.sort();
            let window = mac.window().read(cx).unwrap();
            let horizon = window.horizon.read(cx).last_picture();
            (icons, horizon.map(|picture| picture.id.0))
        })
    };
    let before = pictures();
    assert_eq!(before.0.len(), Planet::ALL.len());
    mac.press("escape");
    mac.type_text("two three");
    mac.resize(px(1003.), px(801.));
    mac.run(SetColumn(Column::Wide));
    assert_eq!(pictures(), before);
    mac.run(SetPlanet(Planet::Mars));
    let after = pictures();
    assert_eq!(after.0, before.0);
    assert_ne!(after.1, before.1);
}

/// Pliny is the app in front, with its sidebar open.
fn with_turning_planet() -> Mac {
    let mac = with_folder(&[("a.md", "one")]);
    mac.become_active();
    mac
}

impl Mac {
    fn turned(&self) -> Duration {
        self.read(|window, cx| window.horizon.read(cx).turned())
    }

    fn horizon_picture(&self) -> Arc<RenderImage> {
        let picture = self.read(|window, cx| window.horizon.read(cx).last_picture().cloned());
        picture.unwrap()
    }

    /// Whether anything is going to happen without the writer.
    fn has_timer(&self) -> bool {
        self.app().dispatcher.advance_clock_to_next_timer()
    }
}

#[test]
fn the_planet_below_the_sidebar_turns() {
    let mac = with_turning_planet();
    let tokens = mac.tokens();
    let start = mac.horizon_picture();
    assert_eq!(mac.turned(), Duration::ZERO);
    mac.wait(tokens.horizon_step * 3);
    assert_eq!(mac.turned(), tokens.horizon_step * 3);
    let picture = mac.horizon_picture();
    assert_ne!(picture.as_bytes(0), start.as_bytes(0));

    mac.run(SetPlanet(Planet::Mars));
    assert_eq!(mac.turned(), tokens.horizon_step * 3);
    assert_ne!(mac.horizon_picture().as_bytes(0), picture.as_bytes(0));
    mac.run(SetPlanet(Planet::Terra));
    assert_eq!(mac.horizon_picture().as_bytes(0), picture.as_bytes(0));

    let rest = tokens.horizon_turn - tokens.horizon_step * 3;
    mac.app().executor().advance_clock(rest);
    mac.app().run_until_parked();
    assert_eq!(mac.turned(), Duration::ZERO);
    assert_eq!(mac.horizon_picture().as_bytes(0), start.as_bytes(0));
}

#[test]
fn a_planet_that_nobody_sees_stands_still_and_then_goes_on() {
    let mac = with_turning_planet();
    let tokens = mac.tokens();
    let (width, height) = (px(1100.), tokens.horizon_least_window_height);
    type Act<'a> = &'a dyn Fn();
    let changes: [(&str, Act, Act); 6] = [
        (
            "Reduce Motion",
            &|| mac.app().update(|cx| cx.set_reduce_motion(true)),
            &|| mac.app().update(|cx| cx.set_reduce_motion(false)),
        ),
        ("a closed sidebar", &|| mac.press("cmd-\\"), &|| {
            mac.press("cmd-\\")
        }),
        ("focus mode", &|| mac.press("cmd-shift-f"), &|| {
            mac.press("cmd-shift-f")
        }),
        ("a low window", &|| mac.resize(width, height), &|| {
            mac.resize(width, height + px(1.))
        }),
        (
            "another window in front",
            &|| mac.window_context().deactivate_window(),
            &|| mac.become_active(),
        ),
        (
            "a window out of sight",
            &|| {
                let window = mac.window_context();
                window.simulate_visibility_change(WindowVisibility::Hidden);
            },
            &|| {
                let window = mac.window_context();
                window.simulate_visibility_change(WindowVisibility::Visible);
            },
        ),
    ];
    for (name, stop, go_on) in changes {
        mac.wait(tokens.horizon_step * 2);
        assert!(mac.has_timer(), "before {name}");
        let (turned, picture) = (mac.turned(), mac.horizon_picture());
        stop();
        mac.wait(LONG_ENOUGH * 2);
        assert_eq!(mac.turned(), turned, "{name}");
        assert!(!mac.has_timer(), "{name}");
        go_on();
        mac.app().run_until_parked();
        assert_eq!(mac.turned(), turned, "after {name}");
        assert_eq!(mac.horizon_picture().id, picture.id, "after {name}");
        mac.wait(tokens.horizon_step);
        assert_eq!(mac.turned(), turned + tokens.horizon_step, "after {name}");
    }
}

#[test]
fn old_pictures_of_a_planet_are_released() {
    let mac = with_turning_planet();
    let step = mac.tokens().horizon_step;
    let is_in_atlas = |id| {
        let mut window = mac.window_context();
        window.update(|window, _| window.has_image_frame_atlas_entry(id, 0))
    };
    let mut old = Vec::new();
    for _ in 0..20 {
        let picture = mac.horizon_picture();
        assert!(is_in_atlas(picture.id));
        old.push((picture.id, Arc::downgrade(&picture)));
        drop(picture);
        mac.wait(step);
    }
    for (id, picture) in old {
        assert!(picture.upgrade().is_none() && !is_in_atlas(id));
    }
}

/// The planets in a window whose size and scale don't suit them.
#[test]
fn a_drawn_pixel_covers_whole_pixels_of_the_screen() {
    let text_system = text_system();
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
        gpui_platform::current_headless_renderer()
    });
    let mac = Mac::new();
    let folders = Folders {
        app: mac.folder.path().join("app"),
        documents: mac.path(""),
    };
    let settings = Settings {
        window: Some(place(0, 0, 1101, 777)),
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    let system = mac.system();
    cx.update(|cx| launch_with(mac.files.clone(), system, || Ok(()), folders, cx));
    cx.run_until_parked();
    let window = cx.update(|cx| cx.windows()[0]);
    let tokens = WindowTokens::new(Theme::default(), Shade::Light, Reading::default());
    for scale in [1, 2] {
        cx.simulate_window_scale_factor_change(window, scale as f32);
        cx.run_until_parked();
        let screenshot = cx.capture_screenshot(window).unwrap();
        let pixel = tokens.horizon_pixel.as_f32() as u32 * scale;
        let drawing = pliny_theme::planets::horizon(Planet::Terra, Shade::Light, 91, 0.);
        let bottom = screenshot.height();
        let width = tokens.sidebar_width.as_f32() as u32 * scale - scale;
        for (x, y) in
            (0..width).flat_map(|x| (1..=HORIZON_HEIGHT as u32 * pixel).map(move |y| (x, y)))
        {
            let row = HORIZON_HEIGHT - 1 - ((y - 1) / pixel) as usize;
            let Some(color) = drawing.at((x / pixel) as usize, row) else {
                continue;
            };
            let [_, red, green, blue] = color.0.to_be_bytes();
            let shown = screenshot.get_pixel(x, bottom - y).0;
            assert_eq!(shown[..3], [red, green, blue], "{x}, {y} at {scale}x");
        }
    }
}

#[test]
fn no_tab_is_cut_off_in_the_smallest_window() {
    let mac = with_drafts(&THREE);
    let tokens = mac.read(|window, _| window.tokens.clone());
    mac.resize(tokens.smallest_window.width, tokens.smallest_window.height);
    for (keys, active) in [("cmd-1", 0), ("cmd-2", 1), ("cmd-3", 2)] {
        mac.press(keys);
        let menu = mac.place_of("all tabs").unwrap();
        for (index, name) in ["tab 0", "tab 1", "tab 2"].into_iter().enumerate() {
            let place = mac.place_of(name);
            assert_eq!(place.is_some(), index == active, "{name}");
            if let Some(place) = place {
                let close = tokens.tab_close_size + tokens.tab_close_margin;
                assert!(place.size.width + close >= tokens.active_tab_least_width);
                assert!(place.right() + close <= menu.left());
            }
        }
        let handle = mac.place_of("window handle").unwrap();
        assert!(handle.size.width >= tokens.window_handle_width);
        assert!(menu.right() <= handle.left());
        let view = mac.place_of("view").unwrap();
        assert!(handle.right() <= view.left());
        assert!(view.right() <= tokens.smallest_window.width - tokens.side_padding);
    }
}

const PROSE: &str = "The kitchen is cold in the morning, so the first thing I do is put the jar on the \
    shelf over the radiator. By nine there are bubbles at the edge, and by noon the whole thing has \
    doubled. I used to weigh the flour to the gram and write the numbers in a notebook. Now I go by \
    how it feels, which took about two years to learn and is hard to explain to anybody else. When \
    my neighbor asked for the recipe, I gave them a list of times, and their loaf came out flat. We \
    baked the next one together. It turned out that their oven runs hot, their water is softer than \
    mine, and they had been too polite to say that the list made no sense.";

#[test]
fn the_columns_hold_as_many_characters_in_every_font() {
    let text_system = text_system();
    let cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || Ok(None));
    let text_system = WindowTextSystem::new(cx.text_system().clone());
    for face in Face::ALL {
        let reading = Reading {
            face,
            ..Reading::default()
        };
        let size = px(f32::from(reading.size.get()));
        let run = TextRun {
            len: PROSE.len(),
            font: font(face.font().family),
            ..TextRun::default()
        };
        let line = text_system.layout_line(PROSE, size, &[run], None);
        let average = line.width.as_f32() / PROSE.chars().count() as f32;
        let columns = Column::ALL.map(|column| {
            let reading = Reading { column, ..reading };
            (reading.column_width() / average).round()
        });
        assert_eq!(columns, [55., 65., 75.], "{face:?}");
    }
}

impl Mac {
    fn move_mouse(&self, x: f32, y: f32) {
        let mut window = self.window_context();
        window.simulate_mouse_move(point(px(x), px(y)), None, Modifiers::default());
    }

    /// Moves the mouse from one place over the text to another.
    fn move_mouse_a_lot(&self) {
        self.move_mouse(300., 300.);
        self.move_mouse(340., 320.);
    }

    fn scroll(&self, distance: f32) {
        self.place_of("view");
        let size = self.window_bounds().size;
        self.window_context().simulate_event(ScrollEvent {
            position: point(size.width * 0.75, size.height / 2.),
            delta: ScrollDelta::Pixels(point(px(0.), px(distance))),
            ..ScrollEvent::default()
        });
    }

    fn hold(&self, modifiers: Modifiers) {
        self.window_context().simulate_modifiers_change(modifiers);
    }

    fn tokens(&self) -> WindowTokens {
        self.read(|window, _| window.tokens.clone())
    }

    /// How opaque the tools are. This also checks that they aren't in the window at all at 0.
    fn opacity(&self) -> f32 {
        let opacity = self.read(|window, cx| window.tools_opacity(cx));
        for name in [
            "style",
            "toolbar Bold",
            "tab 0",
            "focus",
            "view",
            "sidebar button",
        ] {
            assert_eq!(self.place_of(name).is_some(), opacity > 0., "{name}");
        }
        opacity
    }

    fn is_focused(&self) -> bool {
        self.read(|window, _| window.focus_mode.is_on())
    }

    /// Where the first row of the selected text is.
    fn selected_row(&self) -> Bounds<Pixels> {
        self.place_of("view");
        let editor = self.read(|window, cx| window.editor(cx));
        let mut window = self.window_context();
        window.update(|_, cx| editor.update(cx, |editor, _| editor.selection_boxes()[0]))
    }
}

/// A draft in focus mode, with the tools hidden and the cursor at the end.
fn in_focus_mode(draft: &str) -> Mac {
    let mac = Mac::with_draft(draft);
    mac.press("cmd-shift-f");
    mac.wait(mac.tokens().tools_pause);
    mac.wait(mac.tokens().fade);
    assert_eq!(mac.opacity(), 0.);
    mac
}

const COMMAND: Modifiers = Modifiers {
    platform: true,
    control: false,
    alt: false,
    shift: false,
    function: false,
};

const SHIFT: Modifiers = Modifiers {
    platform: false,
    shift: true,
    ..COMMAND
};

#[test]
fn typing_hides_the_tools_and_the_mouse_brings_them_back() {
    let mac = Mac::with_draft("one⟦⟧");
    let tokens = mac.tokens();
    mac.type_text(" two");
    assert_eq!(mac.opacity(), 1., "nothing hides outside focus mode");

    mac.click("focus");
    assert!(mac.is_focused() && mac.is_in_text());
    assert!(mac.place_of("sidebar").is_none());
    assert_eq!(mac.opacity(), 1.);
    mac.type_text("x");
    assert_eq!(mac.opacity(), 1., "the fade starts now");
    mac.wait(tokens.fade / 2);
    let half = mac.opacity();
    assert!((0.4..0.6).contains(&half), "{half}");
    mac.wait(tokens.fade / 2);
    assert_eq!(mac.opacity(), 0.);
    assert!(mac.place_of("word count").is_none());

    mac.move_mouse(300., 300.);
    mac.move_mouse(302., 301.);
    mac.move_mouse(299., 299.);
    assert_eq!(mac.opacity(), 0.);
    for x in 300..320 {
        mac.move_mouse(x as f32, 300.);
        mac.type_text("y");
    }
    assert_eq!(mac.opacity(), 0., "the desk shakes with every key");
    mac.move_mouse_a_lot();
    mac.wait(tokens.fade / 2);
    let half = mac.opacity();
    assert!((0.4..0.6).contains(&half), "{half}");
    mac.type_text("z");
    assert_eq!(mac.opacity(), half, "it turns around where it was");
    mac.wait(tokens.fade);
    assert_eq!(mac.opacity(), 0.);

    mac.move_mouse_a_lot();
    mac.wait(tokens.fade);
    assert_eq!(mac.opacity(), 1.);
    mac.wait(tokens.tools_pause - tokens.fade - Duration::from_millis(100));
    mac.move_mouse_a_lot();
    mac.wait(tokens.tools_pause - Duration::from_millis(100));
    assert_eq!(mac.opacity(), 1., "the mouse moved again");
    mac.wait(Duration::from_millis(100));
    mac.wait(tokens.fade);
    assert_eq!(mac.opacity(), 0.);
}

#[test]
fn with_reduced_motion_the_tools_do_not_fade() {
    let mac = in_focus_mode("one⟦⟧");
    mac.app().update(|cx| cx.set_reduce_motion(true));
    mac.move_mouse_a_lot();
    assert_eq!(mac.opacity(), 1.);
    mac.type_text("x");
    assert_eq!(mac.opacity(), 0.);
}

#[test]
fn a_modifier_key_brings_the_tools_back_if_it_is_held_alone() {
    let mac = in_focus_mode("one ⟦two⟧");
    let pause = mac.tokens().modifier_pause;
    mac.hold(SHIFT);
    mac.wait(pause * 3);
    assert_eq!(mac.opacity(), 0., "Shift is for capitals");
    mac.hold(COMMAND);
    mac.wait(pause / 2);
    mac.press("cmd-b");
    mac.wait(pause * 3);
    assert_eq!(mac.opacity(), 0.);
    assert_eq!(mac.marked(), "one **⟦two⟧**");
    mac.hold(COMMAND);
    mac.wait(pause / 2);
    mac.hold(Modifiers::default());
    mac.wait(pause * 3);
    assert_eq!(mac.opacity(), 0.);

    for modifiers in [COMMAND, Modifiers::control(), Modifiers::alt()] {
        mac.hold(modifiers);
        mac.wait(pause);
        mac.wait(mac.tokens().fade);
        assert_eq!(mac.opacity(), 1.);
        mac.hold(Modifiers::default());
        mac.type_text("x");
        mac.wait(mac.tokens().fade);
        assert_eq!(mac.opacity(), 0.);
    }
}

#[test]
fn tab_indents_in_focus_mode_and_leaves_the_tools_hidden() {
    for draft in ["- one\n- two⟦⟧\n", "⟦⟧one"] {
        let normal = Mac::with_draft(draft);
        normal.press("tab");
        assert_ne!(normal.marked(), draft);
        let mac = in_focus_mode(draft);
        mac.press("tab");
        assert_eq!(mac.marked(), normal.marked());
        assert_eq!(mac.opacity(), 0.);
        mac.press("shift-tab");
        assert_eq!(mac.marked(), draft);
        assert_eq!(mac.opacity(), 0.);
    }
}

#[test]
fn tools_that_are_in_use_stay() {
    let mac = in_focus_mode("one ⟦two⟧");
    let long = mac.tokens().tools_pause * 3;
    let hides = |mac: &Mac| {
        mac.wait(long);
        mac.wait(mac.tokens().fade);
        mac.opacity() == 0.
    };
    mac.move_mouse_a_lot();
    mac.wait(mac.tokens().fade);
    mac.click("style");
    assert!(!hides(&mac) && mac.place_of("style menu").is_some());
    mac.press("escape");
    assert!(mac.is_focused(), "Esc only closed the menu");
    assert!(hides(&mac));

    mac.move_mouse_a_lot();
    mac.wait(mac.tokens().fade);
    mac.click("view");
    assert!(!hides(&mac) && mac.has_options());
    mac.press("escape");
    assert!(mac.is_focused() && hides(&mac));

    mac.press("f6");
    assert!(!mac.is_in_text() && !hides(&mac));
    mac.press("right enter");
    assert_eq!(mac.marked(), "one **⟦two⟧**");
    assert_eq!(mac.opacity(), 1., "a tool isn't typing");
    assert!(hides(&mac));

    mac.move_mouse(300., 300.);
    mac.move_mouse(300., 60.);
    assert!(!hides(&mac), "the mouse is on the toolbar");
    mac.click("toolbar Bold");
    assert_eq!(mac.marked(), "one ⟦two⟧");
    assert!(!hides(&mac));
    mac.type_text("x");
    mac.wait(mac.tokens().fade);
    assert_eq!(mac.opacity(), 0., "the system hides the mouse too");
    mac.move_mouse(300., 60.);
    mac.move_mouse(330., 60.);
    assert!(!hides(&mac));
    mac.window_context().simulate_event(MouseExitEvent {
        position: point(px(300.), px(-5.)),
        ..MouseExitEvent::default()
    });
    assert!(hides(&mac), "the mouse left the window");

    mac.accessibility_tree();
    mac.move_mouse_a_lot();
    assert!(!hides(&mac), "a screen reader can be on a tool");
    mac.type_text("x");
    mac.wait(mac.tokens().fade);
    assert_eq!(mac.opacity(), 0.);
    let tree = mac.accessibility_tree();
    assert!(!tree.contains("Paragraph style") && tree.contains("\"Draft\""));
}

#[test]
fn escape_leaves_focus_mode_after_what_is_open() {
    let mac = in_focus_mode("one ⟦two⟧");
    mac.wait(SELECTION_PAUSE);
    assert!(mac.place_of("selection bar").is_some());
    mac.press("escape");
    assert!(mac.place_of("selection bar").is_none() && mac.is_focused());
    mac.press("escape");
    assert!(!mac.is_focused() && mac.is_in_text());
    assert_eq!(mac.opacity(), 1.);
    assert!(mac.place_of("sidebar").is_some());
    mac.press("escape cmd-shift-f cmd-shift-f");
    assert!(!mac.is_focused());
    mac.press("cmd-shift-f");
    mac.click("focus");
    assert!(!mac.is_focused());
}

#[test]
fn the_buttons_fit_in_the_smallest_window() {
    let mac = with_drafts(&THREE);
    let tokens = mac.tokens();
    let width = |name: &'static str| mac.place_of(name).unwrap().size.width;
    assert_eq!(width("focus"), tokens.focus_button_width);
    assert_eq!(width("view"), tokens.view_button_width);
    mac.resize(tokens.smallest_window.width, tokens.smallest_window.height);
    assert_eq!(width("focus"), tokens.tool_size);
    assert_eq!(width("view"), tokens.tool_size);
    let view = mac.place_of("view").unwrap();
    assert!(mac.place_of("tabs").unwrap().right() < mac.place_of("focus").unwrap().left());
    assert!(view.right() <= tokens.smallest_window.width - tokens.side_padding);
}

#[test]
fn the_keyboard_reaches_the_button_for_focus_mode() {
    let mac = Mac::with_draft("one⟦⟧");
    mac.press("f6 f6 f6 left enter");
    assert!(mac.is_focused() && mac.is_in_text());
    mac.press("f6 f6 tab tab enter");
    assert!(mac.has_options());
}

#[test]
fn the_sidebar_and_tabs_work_in_focus_mode() {
    let mac = in_focus_mode("one⟦⟧");
    mac.press("cmd-n");
    mac.wait(mac.tokens().fade);
    assert_eq!(mac.opacity(), 1., "the tabs say which draft this is");
    mac.type_text("two");
    mac.press("cmd-1");
    assert_eq!(mac.text(), "one");
    assert!(mac.is_focused());
    mac.press("cmd-\\");
    assert!(!mac.is_focused() && mac.place_of("sidebar").is_some());

    mac.press("cmd-\\ cmd-shift-f cmd-\\");
    assert!(!mac.is_focused() && mac.place_of("sidebar").is_some());
    mac.press("cmd-shift-f cmd-shift-o");
    mac.choose_to_open("");
    assert!(!mac.is_focused() && mac.place_of("sidebar").is_some());

    let smallest = mac.tokens().smallest_window;
    mac.resize(smallest.width, smallest.height);
    mac.press("cmd-shift-f cmd-\\");
    assert!(!mac.is_focused() && mac.place_of("sidebar").is_some());
    mac.press("cmd-shift-f");
    assert!(mac.is_focused() && mac.place_of("sidebar").is_none());
}

#[test]
fn focus_mode_ends_with_the_window() {
    let mut mac = in_focus_mode("one⟦⟧");
    mac.press("cmd-shift-w");
    mac.check_is_closed();
    mac.launch();
    assert!(!mac.is_focused());
    assert!(mac.place_of("sidebar").is_some());
}

#[test]
fn problems_and_conflicts_show_in_focus_mode_while_typing() {
    let mac = in_focus_mode("one⟦⟧");
    mac.set_problems(|it| it.writing = Some(FileError::DiskFull));
    mac.type_text(" two");
    mac.wait(LONG_ENOUGH);
    mac.type_text(" three");
    mac.wait(Duration::from_millis(500));
    assert_eq!(mac.opacity(), 0.);
    assert!(mac.problem().starts_with("Not saved"));
    for name in ["problem", "saved state"] {
        assert!(mac.place_of(name).is_some());
    }
    mac.set_problems(|it| it.writing = None);
    mac.press("cmd-s");
    mac.wait(LONG_ENOUGH);
    assert!(mac.place_of("problem").is_none());
    assert_eq!(mac.opacity(), 0.);

    mac.write("other.md", "two");
    mac.open("other.md");
    mac.set_problems(|it| it.unwritable = Some("post.md"));
    mac.press("cmd-1");
    mac.type_text("x");
    mac.wait(LONG_ENOUGH);
    mac.press("cmd-2");
    mac.type_text("y");
    mac.wait(mac.tokens().fade);
    assert_eq!(mac.opacity(), 0.);
    assert!(mac.problem().is_empty());
    let shown = mac.read(|window, cx| window.shown_problem(cx)).unwrap();
    assert!(shown.starts_with("“post.md”: Not saved"), "{shown}");
    assert!(mac.place_of("problem").is_some());

    let (mac, _) = conflicted();
    mac.press("cmd-shift-f");
    mac.type_text("x");
    mac.wait(mac.tokens().fade);
    assert_eq!(mac.opacity(), 0.);
    assert!(mac.has_conflict());
    let tree = mac.accessibility_tree();
    for name in ["Keep mine", "Use theirs", "Save mine as another file"] {
        described(&tree, name);
    }
    mac.press("f6");
    assert!(!mac.is_in_text());
    mac.press("enter");
    assert!(!mac.has_conflict() && mac.is_in_text());
}

#[test]
fn the_text_stays_where_it_is_in_focus_mode() {
    let paragraph = format!("{PROSE}\n\n");
    let mut draft = paragraph.repeat(12);
    let middle = paragraph.len() * 6 + PROSE.find("neighbor").unwrap();
    draft.insert(middle + "neighbor".len(), '⟧');
    draft.insert(middle, '⟦');
    let mac = Mac::with_draft(&draft);
    let tokens = mac.tokens();
    let wide = size(px(1100.), px(700.));
    let narrower = size(tokens.sidebar_width + tokens.draft_least_width, px(500.));
    for window_size in [wide, narrower, tokens.smallest_window] {
        mac.resize(window_size.width, window_size.height);
        for scrolled in [-60., 130.] {
            mac.select(middle, middle + "neighbor".len());
            mac.scroll(scrolled);
            let before = mac.selected_row();
            let check = |step: &str| {
                let row = mac.selected_row();
                let moved = (row.top() - before.top()).abs();
                assert!(
                    moved < px(0.01),
                    "{step} in {window_size:?} moved it {moved}"
                );
                assert_eq!(row.size, before.size, "{step} in {window_size:?}");
                row.left()
            };
            mac.press("cmd-shift-f");
            let left = check("entering");
            if window_size == wide {
                assert_eq!(left, before.left() - tokens.sidebar_width / 2.);
            }
            mac.wait(tokens.tools_pause);
            assert_eq!(check("starting to hide"), left);
            mac.wait(tokens.fade / 3);
            assert_eq!(check("hiding"), left);
            mac.wait(tokens.fade);
            assert_eq!(mac.opacity(), 0.);
            assert_eq!(check("hidden"), left);
            mac.move_mouse_a_lot();
            assert_eq!(check("showing"), left);
            mac.wait(tokens.fade);
            assert_eq!(check("shown"), left);
            mac.press("cmd-shift-f");
            assert_eq!(check("leaving"), before.left());
        }
    }
}

#[test]
fn text_takes_the_place_of_hidden_tools() {
    let mac = in_focus_mode(&format!("⟦⟧{}", "one two\n\n".repeat(60)));
    mac.scroll(-500.);
    let tokens = mac.tokens();
    let window = mac.window_bounds().size;
    let start = |mac: &Mac| mac.marked().find('⟦').unwrap();
    mac.place_of("view");
    let middle = window.width / 2.;
    mac.click_at(point(middle, tokens.top_row_height / 2.), 1);
    let top = start(&mac);
    assert!(top > 0 && mac.is_in_text());
    assert_eq!(mac.opacity(), 0.);
    mac.click_at(
        point(middle, window.height - tokens.bottom_row_height / 2.),
        1,
    );
    assert!(start(&mac) > top);

    mac.move_mouse_a_lot();
    mac.wait(tokens.fade);
    let before = mac.marked();
    let lists = mac.place_of("toolbar Numbered list").unwrap();
    mac.click_at(lists.center() + point(lists.size.width * 2., px(0.)), 1);
    assert_eq!(mac.marked(), before, "the toolbar is in front");
}

fn english_quotes_and_on_my_way() -> Substitutions {
    Substitutions {
        quotes: Some(Quotes {
            double_open: "“".into(),
            double_close: "”".into(),
            single_open: "‘".into(),
            single_close: "’".into(),
        }),
        replacements: vec![TextReplacement {
            shortcut: "omw".into(),
            text: "On my way!".into(),
        }],
    }
}

impl Mac {
    /// Types one key at a time, as a writer does.
    fn type_keys(&self, text: &str) {
        for key in text.chars() {
            self.window_context().simulate_input(&key.to_string());
        }
        self.app().run_until_parked();
    }

    fn set_substitutions(&self, substitutions: Substitutions) {
        *self.substitutions.settings.borrow_mut() = substitutions;
    }
}

#[test]
fn quotes_and_replacements_follow_the_system_in_both_modes() {
    let mut mac = Mac::new();
    mac.set_substitutions(english_quotes_and_on_my_way());
    mac.launch();
    mac.type_keys("He said \"omw\"");
    assert_eq!(mac.text(), "He said “On my way!”");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "He said “omw\"");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "");

    mac.press("cmd-/");
    mac.type_keys("**don't** 'omw' ");
    assert_eq!(mac.text(), "**don’t** ‘On my way!’ ");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "");
}

#[test]
fn what_is_typed_is_saved_with_its_substitutions() {
    let mac = Mac::with_post();
    mac.set_substitutions(english_quotes_and_on_my_way());
    mac.become_active();
    let end = POST.len();
    mac.select(end, end);
    mac.type_keys("\"omw\"");
    mac.wait(LONG_ENOUGH);
    assert!(mac.text().ends_with("\n“On my way!”"), "{:?}", mac.text());
    assert_eq!(mac.file("post.md").unwrap(), mac.text());
}

#[test]
fn settings_that_are_off_leave_what_is_typed_and_are_read_when_the_window_is_active() {
    let mac = Mac::with_new_draft();
    mac.type_keys("\"omw\" ");
    assert_eq!(mac.text(), "\"omw\" ");

    mac.set_substitutions(english_quotes_and_on_my_way());
    let reads = mac.substitutions.reads.get();
    mac.type_keys("'omw' ");
    assert_eq!(
        mac.text(),
        "\"omw\" 'omw' ",
        "nothing changes before the window is active"
    );
    assert_eq!(
        mac.substitutions.reads.get(),
        reads,
        "typing doesn't read the settings"
    );
    mac.become_active();
    mac.type_keys("'omw' ");
    assert_eq!(mac.text(), "\"omw\" 'omw' ‘On my way!’ ");

    let mut quotes_only = english_quotes_and_on_my_way();
    quotes_only.replacements.clear();
    mac.set_substitutions(quotes_only);
    mac.become_active();
    mac.type_keys("\"omw\"");
    assert_eq!(mac.text(), "\"omw\" 'omw' ‘On my way!’ “omw”");

    mac.set_substitutions(Substitutions::default());
    mac.become_active();
    mac.type_keys(" \"");
    assert_eq!(mac.text(), "\"omw\" 'omw' ‘On my way!’ “omw” \"");
}

#[test]
fn code_links_and_frontmatter_keep_what_is_typed() {
    let text = "---\ntitle: x\n---\n\nA `b` [c](d) e\n\n```\nf\n```\n";
    let mut mac = Mac::new();
    mac.set_substitutions(english_quotes_and_on_my_way());
    mac.launch();
    mac.write("post.md", text);
    mac.open("post.md");
    mac.press("cmd-/");
    let mut expected = text.to_string();
    for (after, typed) in [
        ("f", "\"omw\" "),
        ("(d", "'omw."),
        ("`b", " \"omw\" "),
        ("x", " \"omw\" "),
    ] {
        let offset = expected.find(after).unwrap() + after.len();
        mac.select(offset, offset);
        mac.type_keys(typed);
        expected.insert_str(offset, typed);
        assert_eq!(mac.text(), expected, "after {after:?}");
    }
    let offset = expected.find(" e").unwrap() + 2;
    mac.select(offset, offset);
    mac.type_keys(" \"omw\"");
    expected.insert_str(offset, " “On my way!”");
    assert_eq!(mac.text(), expected);
}

#[test]
fn a_project_can_turn_substitutions_off_for_its_drafts() {
    let mut mac = Mac::new();
    mac.set_substitutions(english_quotes_and_on_my_way());
    let project = mac.path("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("a.md"), "").unwrap();
    let off = ProjectSettings {
        substitutes_text: false,
    };
    off.save(&*mac.files, &project).unwrap();
    assert!(project.join(".pliny/settings/1.settings").exists());
    let settings = Settings {
        folders: vec![project.clone()],
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    mac.launch();

    mac.type_keys("\"omw\" ");
    assert_eq!(
        mac.text(),
        "“On my way!” ",
        "a new draft isn't in the project"
    );
    mac.click("row a");
    mac.type_keys("\"omw\" ");
    assert_eq!(mac.text(), "\"omw\" ");

    mac.write("b.md", "");
    mac.open("b.md");
    mac.type_keys("\"omw\" ");
    assert_eq!(mac.text(), "“On my way!” ", "a draft outside the project");

    ProjectSettings::default()
        .save(&*mac.files, &project)
        .unwrap();
    mac.press("cmd-shift-o");
    mac.choose_to_open("project");
    mac.click("row a");
    mac.select(0, 0);
    mac.type_keys("'");
    assert_eq!(mac.text(), "‘\"omw\" ");
}

#[test]
fn the_settings_are_read_once_a_frame_is_drawn_and_once_for_each_activation() {
    let mut mac = Mac::new();
    mac.set_substitutions(english_quotes_and_on_my_way());
    let app = mac.start_seeded(0);
    app.run_until_parked();
    assert_eq!(
        mac.substitutions.reads.get(),
        0,
        "nothing is read before the first frame"
    );
    next_frame(&app);
    assert_eq!(mac.substitutions.reads.get(), 1);
    mac.app = Some(app);
    mac.become_active();
    assert_eq!(mac.substitutions.reads.get(), 2);
    mac.type_keys("\"");
    assert_eq!(mac.text(), "“");
}

#[test]
fn a_quote_from_a_dead_key_curls() {
    let mut mac = Mac::new();
    mac.set_substitutions(english_quotes_and_on_my_way());
    mac.launch();
    mac.type_keys("don");
    let editor = mac.read(|window, cx| window.editor(cx));
    let commit = |text: &'static str| {
        mac.window_context().update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, text, window, cx);
            });
        });
        mac.app().run_until_parked();
    };
    commit("'t");
    assert_eq!(mac.text(), "don’t");
    commit(" ");
    commit("\"a");
    assert_eq!(mac.text(), "don’t “a");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "don’t \"a");
}

impl Mac {
    /// The text of each match that shows, with the selected one in `⟦⟧`.
    fn found(&self) -> Vec<String> {
        self.app().run_until_parked();
        self.read(|window, cx| {
            let editor = window.editor(cx).read(cx);
            let text = editor.document().section_text(0).unwrap();
            let passages = editor.passages().iter();
            let found = passages.filter_map(|passage| {
                let word = &text[passage.range.clone()];
                match passage.look {
                    PassageLook::Grey => Some(word.to_string()),
                    PassageLook::Inverted => Some(format!("⟦{word}⟧")),
                    _ => None,
                }
            });
            found.collect()
        })
    }

    fn found_count(&self) -> String {
        self.app().run_until_parked();
        self.read(|window, cx| found_words(window.draft.read(cx).found_count(cx)).to_string())
    }

    fn find_field(&self) -> String {
        self.read(|window, cx| window.find.find_field.read(cx).text().to_string())
    }

    fn has_find_bar(&self) -> bool {
        self.read(|window, _| window.find.is_open)
    }

    fn is_in_find_field(&self) -> bool {
        let field = self.read(|window, _| window.find.find_field.clone());
        self.window_context()
            .update(|window, cx| field.focus_handle(cx).is_focused(window))
    }

    fn focus_editor(&self) {
        self.act(|window, view, cx| window.focus_editor(view, cx));
        self.app().run_until_parked();
    }

    /// Sets the unfinished text in the find field, as an input method does.
    fn compose_in_find_field(&self, text: &str) {
        let field = self.read(|window, _| window.find.find_field.clone());
        self.window_context().update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, text, None, window, cx);
            });
        });
        self.app().run_until_parked();
    }

    fn type_in_replace_field(&self, text: &str) {
        let field = self.read(|window, _| window.find.replace_field.clone());
        self.window_context()
            .update(|window, cx| window.focus(&field.focus_handle(cx), cx));
        self.window_context().simulate_input(text);
        self.app().run_until_parked();
    }
}

#[test]
fn cmd_f_looks_for_a_short_selection_and_puts_the_focus_in_the_bar() {
    let mac = Mac::with_draft("A ⟦cat⟧ saw a Cat, and a cät.\n\nThe cat sat.\n");
    mac.press("cmd-f");
    assert!(mac.has_find_bar());
    assert!(mac.is_in_find_field());
    assert_eq!(mac.find_field(), "cat");
    assert_eq!(mac.found(), ["⟦cat⟧", "Cat", "cät", "cat"]);
    assert_eq!(mac.found_count(), "1 of 4");
    assert_eq!(
        mac.marked(),
        "A ⟦cat⟧ saw a Cat, and a cät.\n\nThe cat sat.\n"
    );
}

#[test]
fn a_long_selection_or_one_across_paragraphs_is_not_looked_for() {
    let mac = Mac::with_draft("A ⟦cat\n\nThe⟧ cat sat.\n");
    mac.press("cmd-f");
    assert_eq!(mac.find_field(), "");
    assert_eq!(mac.found_count(), "");
    assert_eq!(mac.found(), Vec::<String>::new());
}

#[test]
fn typing_in_the_bar_finds_as_it_goes_from_the_cursor() {
    let mac = Mac::with_draft("cat car ⟦⟧cart cat\n");
    mac.press("cmd-f");
    mac.type_text("ca");
    assert_eq!(mac.found(), ["ca", "ca", "⟦ca⟧", "ca"]);
    assert_eq!(mac.found_count(), "3 of 4");
    mac.type_text("t");
    assert_eq!(mac.found(), ["cat", "⟦cat⟧"]);
    assert_eq!(mac.marked(), "cat car cart ⟦cat⟧\n");
    mac.type_text("x");
    assert_eq!(mac.found(), Vec::<String>::new());
    assert_eq!(mac.found_count(), "No matches");
    mac.press("backspace");
    assert_eq!(mac.found_count(), "2 of 2");
    assert!(mac.is_in_find_field());
}

#[test]
fn enter_and_cmd_g_go_to_the_next_match_and_around() {
    let mac = Mac::with_draft("⟦⟧one two one two one\n");
    mac.press("cmd-f");
    mac.type_text("one");
    assert_eq!(mac.found_count(), "1 of 3");
    mac.press("enter");
    assert_eq!(mac.found_count(), "2 of 3");
    assert_eq!(mac.marked(), "one two ⟦one⟧ two one\n");
    mac.press("cmd-g");
    assert_eq!(mac.found_count(), "3 of 3");
    mac.press("enter");
    assert_eq!(mac.found_count(), "1 of 3");
    mac.press("shift-enter");
    assert_eq!(mac.found_count(), "3 of 3");
    mac.press("cmd-shift-g");
    assert_eq!(mac.found_count(), "2 of 3");
    assert_eq!(mac.found(), ["one", "⟦one⟧", "one"]);
    assert!(mac.is_in_find_field());
}

#[test]
fn the_buttons_go_to_the_next_and_previous_match() {
    let mac = Mac::with_draft("⟦⟧one two one\n");
    mac.press("cmd-f");
    mac.type_text("one");
    mac.click("find next");
    assert_eq!(mac.found_count(), "2 of 2");
    mac.click("find previous");
    assert_eq!(mac.found_count(), "1 of 2");
}

#[test]
fn escape_closes_the_bar_and_leaves_the_match_selected() {
    let mac = Mac::with_draft("two ⟦⟧one two\n");
    mac.press("cmd-f");
    mac.type_text("two");
    mac.press("escape");
    assert!(!mac.has_find_bar());
    assert_eq!(mac.found(), Vec::<String>::new());
    assert_eq!(mac.marked(), "two one ⟦two⟧\n");
    mac.press("cmd-g");
    assert_eq!(mac.marked(), "⟦two⟧ one two\n");
    mac.type_text("x");
    assert_eq!(mac.text(), "x one two\n");
}

#[test]
fn matches_follow_typing_in_the_draft_while_the_bar_is_open() {
    let mac = Mac::with_draft("⟦⟧one two\n");
    mac.press("cmd-f");
    mac.type_text("one");
    mac.press("escape");
    mac.press("cmd-f");
    assert_eq!(mac.found(), ["⟦one⟧"]);
    mac.focus_editor();
    mac.press("right");
    mac.type_text(" one");
    assert_eq!(mac.text(), "one one two\n");
    assert_eq!(mac.found(), ["one", "one"]);
    assert_eq!(mac.found_count(), "2 matches");
    assert!(mac.has_find_bar());
}

#[test]
fn matches_move_with_the_text_until_they_are_found_again() {
    let mac = Mac::with_draft("⟦⟧one two\n");
    mac.press("cmd-f");
    mac.type_text("one");
    mac.focus_editor();
    mac.select(0, 0);
    mac.act(|window, _, cx| {
        let editor = window.editor(cx);
        editor.update(cx, |editor, cx| {
            editor.run(&Command::Type("one ".into()), cx)
        });
        let editor = window.editor(cx);
        editor.update(cx, |editor, cx| {
            editor.run(&Command::Type("one ".into()), cx)
        });
    });
    let found = mac.read(|window, cx| {
        let editor = window.editor(cx).read(cx);
        let passages = editor.passages().iter();
        let found = passages.filter(|passage| passage.look == PassageLook::Grey);
        found
            .map(|passage| passage.range.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        found,
        vec![8..11],
        "the match moves with the text until it's found again"
    );
    assert_eq!(mac.found(), ["one", "one", "one"]);
    assert_eq!(mac.text(), "one one one two\n");
}

#[test]
fn hidden_mode_finds_across_formatting_and_faded_mode_finds_symbols() {
    let mac = Mac::with_draft("⟦⟧A **bold** word\n");
    mac.press("cmd-f");
    mac.type_text("bold word");
    assert_eq!(mac.found(), ["⟦bold** word⟧"]);
    mac.focus_editor();
    mac.press("cmd-/");
    assert_eq!(mac.found_count(), "No matches");
    mac.press("cmd-f");
    mac.press("cmd-a");
    mac.type_text("**");
    assert_eq!(mac.found(), ["**", "⟦**⟧"]);
}

#[test]
fn replace_puts_the_text_in_place_of_the_match_and_goes_to_the_next() {
    let mac = Mac::with_draft("⟦⟧A cat and a cat.\n");
    mac.press("cmd-alt-f");
    assert!(mac.is_in_find_field());
    mac.type_text("cat");
    mac.type_in_replace_field("dog");
    mac.click("Replace");
    assert_eq!(mac.marked(), "A dog and a ⟦cat⟧.\n");
    assert_eq!(mac.found(), ["⟦cat⟧"]);
    assert_eq!(mac.found_count(), "1 of 1");
    mac.click("Replace");
    assert_eq!(mac.text(), "A dog and a dog.\n");
    assert_eq!(mac.found_count(), "No matches");
    mac.press("escape");
    mac.press("cmd-z");
    assert_eq!(mac.marked(), "A dog and a ⟦cat⟧.\n");
}

#[test]
fn replace_all_is_one_undo_step() {
    let mac = Mac::with_draft("⟦⟧A cat, a *Cat* and a **cät**.\n");
    mac.press("cmd-alt-f");
    mac.type_text("cat");
    mac.type_in_replace_field("dog");
    mac.click("Replace All");
    assert_eq!(mac.text(), "A dog, a *dog* and a **dog**.\n");
    assert_eq!(mac.found_count(), "No matches");
    mac.press("escape");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "A cat, a *Cat* and a **cät**.\n");
    mac.press("cmd-shift-z");
    assert_eq!(mac.text(), "A dog, a *dog* and a **dog**.\n");
}

#[test]
fn tab_goes_through_the_bar_and_a_button_works_from_the_keyboard() {
    let mac = Mac::with_draft("⟦⟧A cat and a cat.\n");
    mac.press("cmd-alt-f");
    mac.type_text("cat");
    for _ in 0..4 {
        mac.press("tab");
    }
    mac.type_text("dog");
    mac.press("tab tab");
    mac.press("space");
    assert_eq!(mac.text(), "A dog and a dog.\n");
    mac.press("shift-tab shift-tab shift-tab shift-tab");
    assert!(mac.is_in_find_field());
}

#[test]
fn the_bar_follows_the_tab_that_shows() {
    let mac = Mac::with_draft("⟦⟧one\n");
    mac.press("cmd-f");
    mac.type_text("one");
    assert_eq!(mac.found(), ["⟦one⟧"]);
    mac.press("cmd-n");
    mac.type_text("one and one");
    assert!(mac.has_find_bar());
    assert_eq!(mac.found(), ["one", "one"]);
    mac.press("ctrl-tab");
    assert_eq!(mac.found(), ["⟦one⟧"]);
}

#[test]
fn the_bar_never_moves_the_text() {
    let draft = format!("⟦⟧{}last\n", "one two\n\n".repeat(12));
    let last = draft.find("last").unwrap() - "⟦⟧".len();
    for is_focus_mode in [false, true] {
        let mac = Mac::with_draft(&draft);
        if is_focus_mode {
            mac.press("cmd-shift-f");
        }
        let place = || mac.place_of_text(last..last + 4);
        let before = place();
        mac.press("cmd-alt-f");
        mac.type_text("nothing like it");
        assert_eq!(mac.found_count(), "No matches");
        assert_eq!(place(), before, "in focus mode: {is_focus_mode}");
    }
}

#[test]
fn a_match_in_the_first_line_scrolls_out_from_under_the_bar() {
    for is_focus_mode in [false, true] {
        let mac = Mac::with_draft("⟦⟧A title for it\n\nThe text below.\n");
        if is_focus_mode {
            mac.press("cmd-shift-f");
        }
        mac.press("cmd-alt-f");
        mac.type_text("title");
        assert_eq!(mac.found(), ["⟦title⟧"]);
        let bar = mac.place_of("find bar").unwrap();
        let editor = mac.read(|window, cx| window.editor(cx));
        let boxes = mac
            .window_context()
            .update(|_, cx| editor.update(cx, |editor, _| editor.selection_boxes()));
        assert!(
            boxes[0].top() > bar.bottom(),
            "the match is at {:?} under the bar at {bar:?} in focus mode: {is_focus_mode}",
            boxes[0]
        );
    }
}

#[test]
fn undo_and_redo_reach_the_draft_from_the_bar() {
    let mac = Mac::with_draft("⟦⟧A cat and a cat.\n");
    mac.press("cmd-alt-f");
    mac.type_text("cat");
    mac.type_in_replace_field("dog");
    mac.click("Replace All");
    assert_eq!(mac.text(), "A dog and a dog.\n");
    mac.press("cmd-z");
    assert_eq!(mac.text(), "A cat and a cat.\n");
    assert!(mac.has_find_bar());
    mac.press("cmd-shift-z");
    assert_eq!(mac.text(), "A dog and a dog.\n");
    assert_eq!(
        mac.read(|window, cx| window.find.replace_field.read(cx).text().to_string()),
        "dog"
    );
}

#[test]
fn the_search_is_the_finished_text_of_the_field_while_an_input_method_composes() {
    let draft = "A cat and a cat. にほん\n";
    let mac = Mac::with_draft("A ⟦cat⟧ and a cat. にほん\n");
    mac.press("cmd-alt-f");
    mac.type_in_replace_field("dog");
    mac.compose_in_find_field("にほ");
    assert_eq!(mac.find_field(), "にほ");
    assert_eq!(mac.found(), Vec::<String>::new());
    assert_eq!(mac.found_count(), "");
    mac.click("Replace All");
    assert_eq!(mac.text(), draft);
    mac.compose_in_find_field("にほん");
    assert_eq!(mac.found(), Vec::<String>::new());
    let field = mac.read(|window, _| window.find.find_field.clone());
    mac.window_context().update(|window, cx| {
        field.update(cx, |field, cx| field.unmark_text(window, cx));
    });
    assert_eq!(mac.found_count(), "1 of 1");
    mac.click("Replace All");
    assert_eq!(mac.text(), "A cat and a cat. dog\n");
}

#[test]
fn matches_found_in_older_text_are_dropped_when_they_arrive() {
    let mac = Mac::with_draft("⟦⟧one two\n");
    mac.press("cmd-f");
    mac.type_text("one");
    assert_eq!(mac.found(), ["⟦one⟧"]);
    let draft = mac.read(|window, _| window.draft.clone());
    let (version, older) = mac.read(|_, cx| {
        let draft = draft.read(cx);
        let document = draft.editor().read(cx).document().without_history();
        (draft.search_version(), document)
    });
    mac.focus_editor();
    mac.select(0, 0);
    mac.type_text("x ");
    assert_eq!(mac.text(), "x one two\n");
    mac.select(2, 5);
    assert_eq!(mac.found_count(), "1 of 1");
    let older = pliny_doc::Search::new("one").find_all(&older, ViewMode::Hidden);
    mac.act(|_, _, cx| {
        draft.update(cx, |draft, cx| {
            draft.show_found(older, version, ViewMode::Hidden, cx);
        });
    });
    let found = mac.read(|window, cx| {
        let passages = window.editor(cx).read(cx).passages().to_vec();
        let found = passages
            .into_iter()
            .filter(|passage| passage.look == PassageLook::Grey);
        found.map(|passage| passage.range).collect::<Vec<_>>()
    });
    assert_eq!(found, Vec::<Range<usize>>::new());
    assert_eq!(mac.found(), ["⟦one⟧"]);
    assert_eq!(mac.found_count(), "1 of 1");
}

#[test]
fn a_change_to_the_text_keeps_the_cursor_from_going_where_the_search_started() {
    let mac = Mac::with_draft("one two⟦⟧ three\n");
    mac.press("cmd-f");
    let draft = mac.read(|window, _| window.draft.clone());
    mac.act(|_, _, cx| {
        draft.update(cx, |draft, cx| {
            let from = draft.editor().read(cx).viewpoint().selection().start();
            draft.find("four", Some(from), cx);
            draft.editor().clone().update(cx, |editor, cx| {
                editor.select(
                    Selection::cursor(Position {
                        section: 0,
                        offset: 0,
                    }),
                    cx,
                );
                editor.run(&Command::Type("x".into()), cx);
            });
        });
    });
    assert_eq!(mac.found_count(), "No matches");
    assert_eq!(mac.marked(), "x⟦⟧one two three\n");
}

#[test]
fn the_buttons_say_their_shortcuts() {
    let mac = Mac::with_draft("⟦⟧one one\n");
    mac.press("cmd-f");
    mac.type_text("one");
    let tree = mac.accessibility_tree();
    let previous = described(&tree, "Previous");
    assert!(
        previous.contains("\"keyboard_shortcut\": \"⌘⇧G\""),
        "{previous}"
    );
    let next = described(&tree, "Next");
    assert!(next.contains("\"keyboard_shortcut\": \"⌘G\""), "{next}");
}

#[test]
fn a_double_click_in_a_field_selects_a_word() {
    let mac = Mac::with_draft("⟦⟧one\n");
    mac.press("cmd-f");
    mac.type_text("big red fox");
    let field = mac.place_of("field Find").unwrap();
    let place = point(field.left() + px(16.), field.center().y);
    let selected = || mac.read(|window, cx| window.find.find_field.read(cx).selected_text());
    mac.click_at(place, 2);
    assert_eq!(selected().as_deref(), Some("big"));
    mac.click_at(place, 3);
    assert_eq!(selected().as_deref(), Some("big red fox"));
}

#[test]
fn the_bar_finds_japanese_accents_and_emoji_from_an_input_method() {
    let mac = Mac::with_draft("⟦⟧がっこう、Café 👍🏽 and cafe 👍\n");
    mac.press("cmd-f");
    let field = mac.read(|window, _| window.find.find_field.clone());
    mac.window_context().update(|window, cx| {
        field.update(cx, |field, cx| {
            field.replace_and_mark_text_in_range(None, "がっこう", None, window, cx);
        });
    });
    assert_eq!(mac.found_count(), "");
    mac.window_context().update(|window, cx| {
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "がっこう", window, cx)
        });
    });
    assert_eq!(mac.found(), ["⟦がっこう⟧"]);
    mac.press("cmd-a");
    mac.type_text("CAFE");
    assert_eq!(mac.found(), ["⟦Café⟧", "cafe"]);
    mac.press("cmd-a");
    mac.type_text("👍");
    assert_eq!(mac.found(), ["⟦👍🏽⟧", "👍"]);
    mac.press("backspace");
    assert_eq!(mac.find_field(), "");
    assert_eq!(mac.found(), Vec::<String>::new());
}

impl Mac {
    /// Another app copies some text with its formatting as HTML.
    fn copy_html(&self, plain_text: &str, html: &str) {
        let item = ClipboardItem::new_string(plain_text.into());
        self.app().write_to_clipboard(item);
        let formatted = Formatted::Html(html.into());
        *self.clipboard.formatted.borrow_mut() = Some((plain_text.into(), formatted));
    }

    /// Another app copies some text with its formatting as RTF.
    fn copy_rtf(&self, plain_text: &str, rtf: &[u8]) {
        let item = ClipboardItem::new_string(plain_text.into());
        self.app().write_to_clipboard(item);
        let formatted = Formatted::Rtf(rtf.into());
        *self.clipboard.formatted.borrow_mut() = Some((plain_text.into(), formatted));
    }

    /// Runs a command in the editor without waiting for what it leaves for later.
    fn run_in_editor(&self, command: Command) {
        self.act(|window, _, cx| {
            let editor = window.editor(cx);
            editor.update(cx, |editor, cx| editor.run(&command, cx));
        });
    }

    /// Presses keys and stops before anything that they leave for later.
    fn press_only(&self, keys: &'static str) {
        let mut app = self.app().clone();
        for key in keys.split(' ') {
            app.dispatch_keystroke(self.window().into(), Keystroke::parse(key).unwrap());
        }
    }
}

#[test]
fn cmd_v_pastes_formatted_text_from_another_app_as_markdown() {
    let mac = Mac::with_draft("A ⟦⟧ loaf\n");
    let html = "<meta charset='utf-8'><span style=\"font-weight:700\">round</span> <i>rye</i>";
    mac.copy_html("round rye", html);
    mac.press("cmd-v");
    assert_eq!(mac.marked(), "A **round** *rye⟦⟧* loaf\n");
    mac.press("cmd-z");
    assert_eq!(mac.marked(), "A ⟦⟧ loaf\n");
}

#[test]
fn paste_and_match_style_pastes_the_plain_text() {
    let mac = Mac::with_draft("A ⟦⟧ loaf\n");
    mac.copy_html("round *rye*", "<b>round</b> *rye*");
    mac.press("alt-cmd-shift-v");
    assert_eq!(mac.marked(), "A round *rye⟦⟧* loaf\n");
    mac.press("cmd-z");
    mac.window_context().dispatch_action(PasteAndMatchStyle);
    assert_eq!(mac.marked(), "A round *rye⟦⟧* loaf\n");
}

#[test]
fn a_large_paste_becomes_markdown_away_from_the_window() {
    let mac = Mac::with_draft("Start⟦⟧\n");
    let paragraph = "<p>Some <b>bold</b> words and <a href=\"https://example.com\">a link</a>.</p>";
    let html = paragraph.repeat(1_000);
    mac.copy_html("Some bold words and a link.", &html);
    mac.press_only("cmd-v");
    assert_eq!(mac.text(), "Start\n");
    mac.copy_html("end", "<i>end</i>");
    mac.press_only("cmd-v");
    mac.run_in_editor(Command::Type("!".into()));
    assert_eq!(mac.text(), "Start!\n");
    mac.app().run_until_parked();
    let pasted = vec!["Some **bold** words and [a link](https://example.com)."; 1_000].join("\n\n");
    assert_eq!(mac.marked(), format!("Start{pasted}*end*!⟦⟧\n"));
    mac.press("cmd-z");
    assert_eq!(mac.text(), format!("Start{pasted}!\n"));
    mac.press("cmd-z");
    assert_eq!(mac.text(), "Start!\n");
}

#[test]
fn a_large_paste_lands_where_cmd_v_was_pressed() {
    let mac = Mac::with_draft("One⟦⟧ two\n");
    let html = "<p>A <b>bold</b> word.</p>".repeat(2_000);
    mac.copy_html("A bold word.", &html);
    mac.press_only("cmd-v");
    mac.act(|window, _, cx| {
        let editor = window.editor(cx);
        let end = Selection::cursor(Position {
            section: 0,
            offset: "One two".len(),
        });
        editor.update(cx, |editor, cx| editor.select(end, cx));
    });
    mac.run_in_editor(Command::Type("!".into()));
    mac.app().run_until_parked();
    let pasted = vec!["A **bold** word."; 2_000].join("\n\n");
    assert_eq!(mac.marked(), format!("One{pasted} two!⟦⟧\n"));
}

impl Mac {
    /// Presses Cmd-V on a copy that's long enough to become markdown away from the window, and
    /// returns that markdown.
    fn start_large_paste(&self) -> String {
        let html = "<p>A <b>bold</b> word.</p>".repeat(2_000);
        self.copy_html("A bold word.", &html);
        self.press_only("cmd-v");
        vec!["A **bold** word."; 2_000].join("\n\n")
    }

    fn put_cursor_at(&self, offset: usize) {
        self.act(|window, _, cx| {
            let cursor = Selection::cursor(Position { section: 0, offset });
            window
                .editor(cx)
                .update(cx, |editor, cx| editor.select(cursor, cx));
        });
    }

    fn type_at(&self, offset: usize, text: &str) {
        self.put_cursor_at(offset);
        self.run_in_editor(Command::Type(text.into()));
    }

    fn reload(&self, text: &'static str) {
        self.act(|window, _, cx| {
            let editor = window.editor(cx);
            editor.update(cx, |editor, cx| editor.reload(0, text, cx).unwrap());
        });
    }
}

#[test]
fn a_large_paste_keeps_its_place_when_text_is_typed_on_both_sides() {
    let mac = Mac::with_draft("one two⟦⟧ three\n");
    let pasted = mac.start_large_paste();
    mac.type_at(0, "X");
    mac.type_at("Xone two three".len(), "Y");
    mac.app().run_until_parked();
    assert_eq!(mac.text(), format!("Xone two{pasted} threeY\n"));
}

#[test]
fn a_large_paste_keeps_its_place_when_the_text_before_it_is_typed_again() {
    let mac = Mac::with_draft("ab⟦⟧ab\n");
    let pasted = mac.start_large_paste();
    mac.type_at(0, "ab");
    mac.app().run_until_parked();
    assert_eq!(mac.marked(), format!("ab⟦⟧ab{pasted}ab\n"));
}

#[test]
fn a_large_paste_keeps_its_place_through_undo_redo_and_replacing() {
    let mac = Mac::with_draft("⟦⟧one two two three\n");
    mac.run_in_editor(Command::Type("So ".into()));
    mac.put_cursor_at("So one two".len());
    let pasted = mac.start_large_paste();
    mac.run_in_editor(Command::Undo);
    assert_eq!(mac.text(), "one two two three\n");
    mac.run_in_editor(Command::Redo);
    mac.run_in_editor(Command::Undo);
    mac.act(|window, _, cx| {
        let parts = [(4..7, "2".to_string()), (8..11, "2".to_string())];
        let editor = window.editor(cx);
        editor.update(cx, |editor, cx| editor.replace_parts(0, &parts, cx));
    });
    assert_eq!(mac.text(), "one 2 2 three\n");
    mac.app().run_until_parked();
    assert_eq!(mac.text(), format!("one 2{pasted} 2 three\n"));
}

#[test]
fn a_large_paste_is_dropped_if_another_app_changes_the_text_at_its_place() {
    let mac = Mac::with_draft("one two⟦⟧ three\n");
    let pasted = mac.start_large_paste();
    mac.reload("one two three\nand more\n");
    mac.app().run_until_parked();
    assert_eq!(mac.text(), format!("one two{pasted} three\nand more\n"));

    let mac = Mac::with_draft("one two⟦⟧ three\n");
    mac.start_large_paste();
    mac.reload("other text\n");
    mac.app().run_until_parked();
    assert_eq!(mac.text(), "other text\n");
    assert_eq!(
        mac.problem(),
        "Pliny didn't paste, because another app changed the text there"
    );
}

#[test]
fn a_large_paste_gives_its_notes_labels_when_it_lands() {
    let mac = Mac::with_draft("Text⟦⟧\n");
    let html = format!(
        "{}<p>Noted<sup><a id=r href=#n>1</a></sup></p><p id=n>A note <a href=#r>^</a></p>",
        "<p>Words.</p>".repeat(4_000)
    );
    mac.copy_html("Words.", &html);
    mac.press_only("cmd-v");
    mac.run_in_editor(Command::Type("[^1]".into()));
    mac.app().run_until_parked();
    let words = vec!["Words."; 4_000].join("\n\n");
    assert_eq!(
        mac.text(),
        format!("Text{words}\n\nNoted[^2]\n\n[^2]: A note\n\n[^1]\n")
    );
}

#[test]
fn a_short_rtf_paste_lands_at_once() {
    let mac = Mac::with_draft("A ⟦⟧ loaf\n");
    let rtf = br"{\rtf1\ansi{\fonttbl\f0 Helvetica;}\f0 \b round\b0  rye\par}";
    mac.copy_rtf("round rye", rtf);
    mac.press_only("cmd-v");
    assert_eq!(mac.marked(), "A **round** rye⟦⟧ loaf\n");
}

#[test]
fn pictures_that_arent_on_the_web_are_left_out_with_a_message() {
    let mac = Mac::with_draft("⟦⟧\n");
    let html = "<p>A loaf <img src=\"data:image/png;base64,AAAA\" alt=\"\"></p>";
    mac.copy_html("A loaf ", html);
    mac.press("cmd-v");
    assert_eq!(mac.marked(), "A loaf⟦⟧\n");
    assert_eq!(
        mac.problem(),
        "Pliny left out a picture, because it isn't on the web"
    );
    mac.type_text("!");
    assert_eq!(mac.problem(), "");
}

#[test]
fn a_paste_that_loses_its_formatting_says_why() {
    let open: String = (0..250).map(|number| format!("<b id={number}>")).collect();
    let pages = [
        (
            "a".repeat((16 << 20) + 1),
            "Pliny pasted plain text, because the copy is too long to keep its formatting",
        ),
        (
            "<ul></span>".repeat(4_000),
            "Pliny pasted plain text, because the copy's formatting is nested too deep",
        ),
        (
            format!("<p>{open}</p>{}", "<p>x</p>".repeat(2_000)),
            "Pliny pasted plain text, because the copy's formatting is too tangled",
        ),
    ];
    for (html, message) in pages {
        let mac = Mac::with_draft("⟦⟧\n");
        mac.copy_html("plain", &html);
        mac.press("cmd-v");
        assert_eq!(mac.marked(), "plain⟦⟧\n");
        assert_eq!(mac.problem(), message);
        mac.type_text("!");
        assert_eq!(mac.problem(), "");
    }
    assert_eq!(
        fallback_message(Fallback::Unreadable, false),
        "Pliny pasted plain text, because it couldn't read the copy's formatting"
    );
    let mac = Mac::with_draft("⟦⟧\n");
    mac.copy_html("", &"<div>".repeat(300));
    mac.press("cmd-v");
    assert_eq!(mac.marked(), "⟦⟧\n");
    assert_eq!(
        mac.problem(),
        "Pliny pasted nothing, because the copy's formatting is nested too deep"
    );
}

#[test]
fn a_formatted_copy_goes_in_code_as_its_plain_text() {
    let mac = Mac::with_draft("```\nx = ⟦⟧\n```\n");
    mac.copy_html("a[0] * b", "<code>a[0] * b</code>");
    mac.press("cmd-v");
    assert_eq!(mac.marked(), "```\nx = a[0] * b⟦⟧\n```\n");
    mac.press("cmd-z");
    let picture = "<p>a[1] <img src=\"data:image/png;base64,AAAA\" alt=\"\"></p>";
    mac.copy_html("a[1] ", picture);
    mac.press("cmd-v");
    assert_eq!(mac.marked(), "```\nx = a[1] ⟦⟧\n```\n");
    assert_eq!(mac.problem(), "");

    let mac = Mac::with_draft("Call `f(⟦⟧)` and\n");
    let html = "<p>a[0] <b>b</b></p>".repeat(2_000);
    mac.copy_html("a[0] b", &html);
    mac.press_only("cmd-v");
    assert_eq!(mac.text(), "Call `f()` and\n");
    mac.app().run_until_parked();
    assert_eq!(mac.marked(), "Call `f(a[0] b⟦⟧)` and\n");
}

#[test]
fn the_find_field_pastes_formatted_text_as_plain_text() {
    let mac = Mac::with_draft("A ⟦⟧ loaf\n");
    mac.press("cmd-f");
    mac.copy_html("rye", "<b>rye</b>");
    mac.press("cmd-v");
    assert_eq!(mac.find_field(), "rye");
    mac.copy_html("loaf", "<i>loaf</i>");
    mac.press("alt-cmd-shift-v");
    assert_eq!(mac.find_field(), "ryeloaf");
    assert_eq!(mac.marked(), "A ⟦⟧ loaf\n");
}

impl Mac {
    /// Draws the window, which is when Pliny hears that the keys go somewhere else.
    fn draw(&self) {
        let mut window = self.window_context();
        window.update(|window, cx| window.draw(cx).clear(cx));
        self.app().run_until_parked();
    }

    /// The path of the draft that shows.
    fn draft_path(&self) -> Option<PathBuf> {
        self.read(|window, cx| window.draft.read(cx).path().map(Into::into))
    }

    /// Moves the mouse over a row and clicks the button there that renames.
    fn click_rename(&self, row: &str) {
        self.click_in_row(row, &format!("rename {row}"));
    }

    /// Moves the mouse over a row and clicks the button there that makes a folder in it.
    fn click_new_folder(&self, row: &str) {
        self.click_in_row(row, &format!("new folder in {row}"));
    }

    /// Moves the mouse over a row and clicks a button that shows in it then.
    fn click_in_row(&self, row: &str, button: &str) {
        let place = |name: String| self.place_of(Box::leak(name.into_boxed_str()));
        let row_place = place(format!("row {row}")).unwrap_or_else(|| panic!("no row {row}"));
        let none = Modifiers::default();
        let mut window = self.window_context();
        window.simulate_mouse_move(row_place.center(), None, none);
        let button = place(button.into()).unwrap_or_else(|| panic!("no {button}"));
        assert!(row_place.contains(&button.origin) && row_place.contains(&button.bottom_right()));
        self.click_at(button.center(), 1);
    }

    /// Opens the field for a row's name with the row's button, types a name and presses Enter.
    fn rename(&self, row: &str, name: &str) {
        self.click_rename(row);
        self.type_text(name);
        self.press("enter");
    }

    /// The sidebar's row with a field in it.
    fn field_row(&self) -> Option<String> {
        let rows = self.sidebar().into_iter();
        let mut rows = rows.filter(|row| row.contains('['));
        rows.next().map(|row| row.trim_start().into())
    }
}

#[test]
fn a_draft_gets_another_name_from_the_sidebar() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "one two"), ("d.markdown", "x")]);
    let untitled = "Untitled 0 *";
    assert_eq!(
        mac.sidebar(),
        [untitled, "blog", "  a 1", "  b 2", "  d.markdown 1"]
    );
    mac.click_rename("b");
    assert_eq!(mac.field_row().unwrap(), "[b] 2");
    assert!(!mac.is_in_text());
    mac.type_text("zebra");
    assert_eq!(mac.field_row().unwrap(), "[zebra] 2");
    mac.press("enter");
    assert_eq!(
        mac.sidebar(),
        [untitled, "blog", "  a 1", "  d.markdown 1", "  zebra 2"]
    );
    assert_eq!(mac.file("zebra.md").unwrap(), "one two");
    assert_eq!(mac.file("b.md"), None);
    assert_eq!(mac.highlighted(), "zebra");
    assert!(!mac.is_in_text());
    mac.press("up");
    assert_eq!(mac.highlighted(), "d.markdown");

    mac.press("f2");
    assert_eq!(mac.field_row().unwrap(), "[d] 1");
    mac.type_text("  notes ");
    mac.press("enter");
    assert_eq!(mac.file("notes.markdown").unwrap(), "x");
    assert_eq!(mac.highlighted(), "notes.markdown");
    mac.press("f2");
    mac.type_text("Notes.md");
    mac.press("enter");
    assert_eq!(
        mac.sidebar(),
        [untitled, "blog", "  a 1", "  Notes 1", "  zebra 2"]
    );
    assert_eq!(mac.highlighted(), "Notes");
    assert_eq!(mac.listing().len(), 4);
    assert_eq!(
        (mac.tabs(), mac.problem()),
        ("[Untitled]".into(), "".into())
    );
}

#[test]
fn an_open_draft_keeps_its_text_and_its_place_through_a_rename() {
    let mac = with_folder(&[("a.md", "one two"), ("b.md", "x")]);
    mac.click("row a");
    mac.select(3, 3);
    mac.type_text(" and");
    assert_eq!(mac.state(), "Not saved yet");
    mac.press("f6 f6");
    assert_eq!(mac.highlighted(), "a");
    mac.press("f2");
    mac.type_text("Rye bread");
    mac.press("enter");

    assert_eq!(mac.sidebar(), ["blog", "  b 1", "  Rye bread 3 *"]);
    assert_eq!(mac.tabs(), "[Rye bread.md]");
    assert_eq!(mac.title(), "• Rye bread.md");
    assert_eq!(mac.draft_path().unwrap(), mac.path("Rye bread.md"));
    assert_eq!(mac.highlighted(), "Rye bread");
    assert_eq!((mac.problem(), mac.has_conflict()), ("".into(), false));
    assert_eq!(mac.state(), "Not saved yet");
    assert_eq!(mac.file("Rye bread.md").unwrap(), "one two");
    assert_eq!(mac.file("a.md"), None);
    assert!(mac.has_recovery_copy("one and two"));
    mac.become_active();
    assert_eq!((mac.problem(), mac.has_conflict()), ("".into(), false));

    mac.press("escape");
    assert_eq!(mac.marked(), "one and⟦⟧ two");
    mac.type_text("!");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("Rye bread.md").unwrap(), "one and! two");
    assert_eq!(mac.file("a.md"), None);
    assert_eq!((mac.state(), mac.problem()), ("Saved", "".into()));
    assert!(mac.app_files("recovery").is_empty());
    mac.press("cmd-z cmd-z");
    assert_eq!(mac.text(), "one two");
    mac.press("cmd-s");
    assert_eq!(mac.file("Rye bread.md").unwrap(), "one two");
    assert_eq!(mac.listing().len(), 3);
    let written = mac.files.written.lock().unwrap().clone();
    assert!(!written.contains(&"a.md".to_string()), "{written:?}");
}

#[test]
fn a_draft_in_a_renamed_group_saves_to_its_new_folder() {
    let mac = with_folder(&[
        ("a.md", "one"),
        ("old/z.md", "one"),
        ("old/2019/b.md", "two words"),
        ("old/2019/c.md", "x"),
    ]);
    mac.click("row c");
    mac.click("row b");
    mac.type_text("more ");
    mac.click("twist 2019");
    let rows = |group: &str, inside: &str| {
        let rows = ["blog", "  a 1", "  old", "    z 1", group, inside];
        rows.map(String::from)
    };
    assert_eq!(mac.sidebar()[..5], rows("    > 2019", "")[..5]);

    mac.rename("2019", "2020");
    assert_eq!(mac.sidebar()[..5], rows("    > 2020", "")[..5]);
    assert_eq!(mac.highlighted(), "2020");
    assert_eq!(mac.tabs(), "c.md [b.md]");
    assert_eq!(mac.draft_path().unwrap(), mac.path("old/2020/b.md"));
    assert_eq!((mac.problem(), mac.has_conflict()), ("".into(), false));
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("old/2020/b.md").unwrap(), "more two words");
    assert_eq!(mac.listing().len(), 7);
    assert!(!mac.path("old/2019").exists());
    assert_eq!((mac.state(), mac.problem()), ("Saved", "".into()));

    mac.click("row 2020");
    mac.rename("old", "new");
    let open = [
        "blog",
        "  a 1",
        "  new",
        "    z 1",
        "    2020",
        "      b 3 *",
        "      c 1",
    ];
    assert_eq!(mac.sidebar(), open);
    assert_eq!(mac.highlighted(), "new");
    assert_eq!(mac.draft_path().unwrap(), mac.path("new/2020/b.md"));
    mac.press("escape");
    mac.type_text("even ");
    mac.press("cmd-1");
    mac.type_text("y");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("new/2020/b.md").unwrap(), "more even two words");
    assert_eq!(mac.file("new/2020/c.md").unwrap(), "yx");
    assert!(!mac.path("old").exists());
    assert_eq!(mac.problem(), "");
}

#[test]
fn a_listed_folder_gets_another_name_and_comes_back_with_it() {
    for is_in_git in [false, true] {
        let mut mac = Mac::new();
        mac.set_substitutions(english_quotes_and_on_my_way());
        for name in ["posts", "notes"] {
            fs::create_dir_all(mac.path(name)).unwrap();
        }
        if is_in_git {
            fs::create_dir(mac.path(".git")).unwrap();
        }
        mac.write("posts/a.md", "one");
        mac.write("notes/b.md", "two");
        let off = ProjectSettings {
            substitutes_text: false,
        };
        off.save(&*mac.files, &mac.path("posts")).unwrap();
        let settings = Settings {
            folders: vec![mac.path("posts"), mac.path("notes")],
            ..Settings::default()
        };
        settings.save(&*mac.files).unwrap();
        mac.launch();
        mac.click("row a");
        mac.click("row b");
        mac.click("row a");
        mac.type_keys("\"");
        mac.click("twist notes");

        mac.rename("posts", "essays");
        let rows = ["essays", "  a 1 *", "> notes"];
        assert_eq!(mac.sidebar(), rows);
        assert_eq!(mac.highlighted(), "essays");
        assert_eq!(
            mac.remembered_folders(),
            [mac.path("essays"), mac.path("notes")]
        );
        assert_eq!(mac.tabs(), "[a.md] b.md");
        assert_eq!(mac.draft_path().unwrap(), mac.path("essays/a.md"));
        assert_eq!(mac.problem(), "");
        let found = |name: &str| find_project_settings(&*mac.files, &mac.path(name));
        assert_eq!(found("essays"), (off, None));
        assert_eq!(found("posts"), (ProjectSettings::default(), None));
        assert_eq!(mac.app_files("projects").len(), usize::from(is_in_git));
        assert_eq!(mac.path("essays/.pliny").exists(), !is_in_git);
        mac.press("escape");
        mac.type_keys("'");
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("essays/a.md").unwrap(), "\"'one", "{is_in_git}");
        assert!(!mac.path("posts").exists());

        mac.quit();
        mac.launch();
        assert_eq!(mac.sidebar(), ["essays", "  a 1 *", "notes", "  b 1"]);
        assert_eq!(mac.tabs(), "[a.md] b.md");
        assert_eq!(mac.problem(), "");
        mac.type_keys("\"");
        assert_eq!(mac.text(), "\"'\"one");
        mac.quit();
    }
}

#[test]
fn a_name_that_cannot_be_used_is_refused_with_the_reason() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two"), ("old/c.md", "x")]);
    let before = mac.listing();
    mac.press("f6 f6 down down f2");
    assert_eq!(mac.field_row().unwrap(), "[a] 1");
    for (typed, problem) in [
        ("", "Type a name first."),
        ("   ", "Type a name first."),
        ("a/b", "A name can't have a slash in it."),
        (".", "“.” and “..” can't be names."),
        ("..", "“.” and “..” can't be names."),
        (
            ".a",
            "A name can't start with a dot, because Pliny hides those.",
        ),
        ("b", "That name is taken."),
        ("b.md", "That name is taken."),
    ] {
        mac.press("cmd-a backspace");
        mac.type_text(typed);
        mac.press("enter");
        assert_eq!(mac.field_row().unwrap(), format!("[{typed}] ({problem}) 1"));
        assert_eq!(mac.listing(), before);
        assert!(!mac.is_in_text());
    }
    let tree = mac.accessibility_tree();
    let described = described(&tree, "That name is taken.");
    assert!(described.contains("\"role\": \"Status\""), "{described}");
    assert!(mac.place_of("name problem").is_some());
    mac.press("left left left");
    mac.type_text("older");
    assert_eq!(mac.field_row().unwrap(), "[bolder.md] 1");
    assert!(mac.place_of("name problem").is_none());
    mac.press("enter");
    assert_eq!(mac.file("bolder.md").unwrap(), "one");
    assert_eq!(mac.highlighted(), "bolder");
    assert_eq!(mac.problem(), "");

    mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
    mac.press("f2");
    mac.type_text("locked");
    mac.press("enter");
    let problem = "Pliny can't change the name: the file, its folder or its disk is locked or \
                   read-only.";
    assert_eq!(mac.field_row().unwrap(), format!("[locked] ({problem}) 1"));
    mac.set_problems(|_| {});
    mac.press("enter");
    assert_eq!(mac.file("locked.md").unwrap(), "one");
}

#[test]
fn escape_puts_the_old_name_back() {
    let mac = with_folder(&[("a.md", "one"), ("old/c.md", "x")]);
    let before = (mac.sidebar(), mac.listing());
    for (keys, name) in [("f6 f6 down", "blog"), ("down", "a"), ("down", "old")] {
        mac.press(keys);
        mac.press("f2");
        mac.type_text("other");
        assert_eq!(mac.field_row().unwrap().split(']').next(), Some("[other"));
        mac.press("escape");
        assert_eq!((mac.sidebar(), mac.listing()), before);
        assert_eq!(mac.highlighted(), name);
        assert!(!mac.is_in_text());
    }
    mac.press("escape");
    assert!(mac.is_in_text());
}

#[test]
fn leaving_the_field_renames_if_the_name_is_new_and_can_be_one() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two")]);
    mac.become_active();
    let start = |name: &str| {
        if mac.is_focused() {
            mac.press("cmd-shift-f");
        }
        mac.focus_editor();
        mac.press("f6 f6 home");
        while mac.highlighted() != name {
            mac.press("down");
        }
        mac.press("f2");
        assert!(mac.field_row().is_some());
    };
    let leave = || {
        mac.focus_editor();
        mac.draw();
    };

    start("a");
    mac.type_text("c");
    mac.window_context().deactivate_window();
    mac.draw();
    assert_eq!(mac.field_row().unwrap(), "[c] 1", "another app is in front");
    mac.window_context()
        .update(|window, _| window.activate_window());
    mac.draw();
    assert_eq!(mac.field_row().unwrap(), "[c] 1");
    leave();
    assert_eq!(mac.field_row(), None);
    assert_eq!(mac.sidebar()[2..], ["  b 1", "  c 1"]);
    assert!(mac.is_in_text(), "the keys stay where the writer went");
    assert_eq!(mac.highlighted(), "c");

    for typed in [".hidden", "a/b", "b", "c", " c "] {
        let before = mac.listing();
        start("c");
        mac.press("cmd-a backspace");
        mac.type_text(typed);
        leave();
        assert_eq!(mac.field_row(), None, "{typed}");
        assert_eq!(mac.listing(), before, "{typed}");
        assert!(mac.is_in_text());
        if typed == "a/b" {
            assert_eq!(mac.problem(), "");
        } else if typed == "b" {
            assert_eq!(mac.problem(), "That name is taken.");
        }
    }

    start("c");
    mac.type_text("d");
    mac.click("row b");
    assert_eq!(mac.sidebar()[1..], ["  b 1 *", "  d 1"]);
    assert_eq!(mac.tabs(), "[b.md]");

    start("d");
    mac.type_text("e");
    mac.press("f6");
    mac.draw();
    assert_eq!(mac.sidebar()[1..], ["  b 1 *", "  e 1"]);

    start("e");
    mac.type_text("f");
    mac.press("tab");
    mac.draw();
    assert_eq!(mac.sidebar()[1..], ["  b 1 *", "  f 1"]);

    start("f");
    mac.type_text("g");
    mac.press("cmd-\\");
    mac.draw();
    assert!(mac.place_of("sidebar").is_none() && mac.is_in_text());
    assert_eq!(mac.sidebar()[1..], ["  b 1 *", "  g 1"]);
    mac.press("cmd-\\");

    start("g");
    mac.type_text("h");
    mac.press("cmd-shift-f");
    mac.draw();
    assert_eq!(mac.sidebar()[1..], ["  b 1 *", "  h 1"]);
    assert!(mac.file("h.md").is_some() && mac.file("a.md").is_none());
}

#[test]
fn only_a_draft_or_folder_on_the_disk_can_be_renamed() {
    let mac = with_folders(&["posts", "empty"], &[("posts/a.md", SECTIONS)]);
    mac.click("row a");
    mac.press("cmd-n");
    let rows = mac.sidebar();
    let note = "  There are no drafts in this folder.";
    assert_eq!(rows, ["Untitled 0 *", "posts", "  a 9", "empty", note]);
    let no_drafts = "rename There are no drafts in this folder.";
    assert_eq!(mac.place_of("rename Untitled"), None);
    assert_eq!(mac.place_of(no_drafts), None);
    mac.press("f6 f6 home f2");
    assert_eq!(mac.sidebar(), rows);
    mac.press("end f2");
    assert_eq!(mac.highlighted(), note.trim_start());
    assert_eq!(mac.sidebar(), rows);
    mac.press("cmd-1 f6 f6 down f2");
    assert_eq!(mac.highlighted(), "Opening");
    assert_eq!(mac.field_row(), None);
    assert_eq!(mac.place_of("rename Opening"), None);
    mac.rename("empty", "full");
    assert_eq!(mac.sidebar()[6..], ["full", note]);
    assert!(mac.path("full").is_dir() && !mac.path("empty").exists());

    let mac = with_drafts(&[("a.md", "one")]);
    assert_eq!(mac.sidebar(), ["a 1 *"]);
    mac.rename("a", "b");
    assert_eq!(mac.sidebar(), ["b 1 *"]);
    assert_eq!(
        (mac.tabs(), mac.highlighted()),
        ("[b.md]".into(), "b".into())
    );
    assert_eq!(mac.file("b.md").unwrap(), "one");
    assert_eq!(mac.file("a.md"), None);
    mac.press("escape");
    mac.type_text("zero ");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("b.md").unwrap(), "zero one");
}

#[test]
fn the_keys_in_the_field_are_for_the_name_and_not_the_rows() {
    let mac = with_folders(&["posts", "notes"], &TWO_FOLDERS);
    mac.press("f6 f6 down f2");
    assert_eq!(mac.field_row().unwrap(), "[posts]");
    let field = || mac.field_row().unwrap();
    mac.press("backspace");
    assert_eq!(field(), "[]");
    mac.press("delete backspace");
    assert_eq!(mac.remembered_folders().len(), 2, "the folder stays");
    mac.type_text("abcd");
    mac.press("left left delete home delete end backspace");
    assert_eq!(field(), "[b]");
    mac.press("up");
    mac.type_text("a");
    mac.press("down");
    mac.type_text("c");
    mac.press("left right right");
    mac.type_text("d");
    assert_eq!(field(), "[abcd]");
    mac.press("f2");
    assert_eq!(field(), "[abcd]");
    mac.press("shift-left shift-left");
    mac.type_text(" e");
    assert_eq!(field(), "[ab e]");
    assert_eq!(mac.sidebar().len(), TWO_FOLDERS_ROWS.len());
    assert_eq!(mac.highlighted(), "posts");
    mac.press("enter");
    assert_eq!(mac.sidebar()[1], "ab e");
    assert!(mac.path("ab e/rye.md").exists());
    mac.press("backspace");
    assert_eq!(mac.remembered_folders(), [mac.path("notes")]);
}

#[test]
fn text_from_an_input_method_becomes_the_name() {
    let mac = with_folder(&[("a.md", "one")]);
    mac.click_rename("a");
    mac.draw();
    let field = mac.read(|window, cx| window.sidebar.read(cx).field().unwrap());
    mac.window_context().update(|window, cx| {
        field.update(cx, |field, cx| {
            field.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
        });
    });
    assert_eq!(mac.field_row().unwrap(), "[にほん] 1");
    mac.window_context().update(|window, cx| {
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "日本 👍🏽 café", window, cx)
        });
    });
    mac.press("enter");
    assert_eq!(mac.sidebar()[2], "  日本 👍🏽 café 1");
    assert_eq!(mac.file("日本 👍🏽 café.md").unwrap(), "one");
}

#[test]
fn a_crash_right_after_a_rename_recovers_to_the_new_name() {
    let mut mac = with_folder(&[("a.md", "one"), ("old/b.md", "two")]);
    mac.click("row b");
    mac.type_text("three ");
    mac.click("row a");
    mac.type_text("zero ");
    mac.rename("a", "c");
    mac.rename("old", "new");
    assert_eq!(mac.tabs(), "b.md [c.md]");
    mac.crash();

    assert_eq!(mac.file("c.md").unwrap(), "one");
    assert_eq!(mac.file("new/b.md").unwrap(), "two");
    mac.launch();
    assert_eq!(mac.tabs().replace(['[', ']'], ""), "b.md c.md");
    assert_eq!(mac.problem(), "");
    mac.answer("could save “b.md”", "Recover");
    mac.answer("could save “c.md”", "Recover");
    assert_eq!(mac.question(), None);
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("c.md").unwrap(), "zero one");
    assert_eq!(mac.file("new/b.md").unwrap(), "three two");
    assert_eq!(mac.listing().len(), 4);
    assert_eq!(mac.problem(), "");
}

#[test]
fn text_from_before_a_crash_follows_a_rename_before_it_is_recovered() {
    let mut mac = with_folder(&[("a.md", "one"), ("old/b.md", "two")]);
    mac.click("row b");
    mac.type_text("three");
    mac.wait(Duration::from_millis(800));
    mac.type_text(" ");
    mac.wait(Duration::from_millis(800));
    assert!(mac.has_recovery_copy("three two"));
    mac.crash();
    mac.launch();
    assert!(mac.question().unwrap().contains("could save “b.md”"));
    mac.answer("b.md", "Decide Later");
    mac.press("cmd-w");
    assert_eq!(mac.tabs(), "[Untitled]");

    mac.rename("old", "new");
    assert_eq!(mac.problem(), "");
    mac.click("row b");
    mac.answer("could save “b.md”", "Recover");
    assert_eq!(mac.text(), "three two");
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("new/b.md").unwrap(), "three two");
    assert!(!mac.path("old").exists());
    assert!(mac.app_files("recovery").is_empty());
}

#[test]
fn a_rename_waits_for_a_save_that_is_running() {
    for seed in 0..10 {
        let mut mac = Mac::new();
        mac.write("a.md", "one");
        let settings = Settings {
            folders: vec![mac.path("")],
            ..Settings::default()
        };
        settings.save(&*mac.files).unwrap();
        mac.launch_seeded(seed);
        mac.app().run_until_parked();
        mac.click("row a");
        mac.type_during("zero ", DraftWindow::save);
        let request = RenameRequest {
            number: 1,
            from: mac.path("a.md"),
            name: "b.md".into(),
            is_listed_folder: false,
        };
        mac.act(|window, _, cx| {
            window.draft.update(cx, OpenDraft::save);
            window
                .sidebar
                .update(cx, |_, cx| cx.emit(SidebarEvent::Rename(request)));
        });
        mac.type_text("less ");
        mac.app().run_until_parked();
        assert_eq!(mac.tabs(), "[b.md]", "{seed}");
        assert_eq!((mac.problem(), mac.has_conflict()), ("".into(), false));
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("b.md").unwrap(), "zero less one", "{seed}");
        assert_eq!(mac.file("a.md"), None);
        assert_eq!((mac.state(), mac.problem()), ("Saved", "".into()));
        mac.quit();
    }
}

#[test]
fn the_file_menu_renames_the_draft_that_shows() {
    let mac = with_folder(&[("a.md", "one"), ("old/b.md", "two")]);
    mac.run(RenameDraft);
    assert_eq!(mac.field_row(), None);
    assert!(mac.problem().contains("no file to rename yet"));
    mac.click("row b");
    mac.click("twist old");
    mac.press("cmd-\\");
    assert!(mac.place_of("sidebar").is_none());
    mac.run(RenameDraft);
    assert!(mac.place_of("sidebar").is_some() && !mac.is_in_text());
    assert_eq!(mac.field_row().unwrap(), "[b] 1 *");
    mac.type_text("c");
    mac.press("enter");
    assert_eq!(mac.sidebar(), ["blog", "  a 1", "  old", "    c 1 *"]);
    assert_eq!(mac.tabs(), "[c.md]");

    mac.press("escape cmd-shift-f");
    mac.run(RenameDraft);
    assert!(!mac.is_focused() && mac.place_of("sidebar").is_some());
    assert_eq!(mac.field_row().unwrap(), "[c] 1 *");
    let menus = mac.app().update(|cx| cx.get_menus().unwrap());
    let file = menus.iter().find(|menu| menu.name == "File").unwrap();
    let has_rename = |item: &OwnedMenuItem| matches!(item, OwnedMenuItem::Action { name, .. } if name == "Rename…");
    assert!(file.items.iter().any(has_rename));
}

#[test]
fn the_button_that_renames_shows_under_the_mouse_and_on_the_highlighted_row() {
    let mac = with_folder(&[("a.md", "one"), ("old/b.md", "two")]);
    let tokens = mac.read(|window, _| window.tokens.clone());
    let place = |name: String| mac.place_of(Box::leak(name.into_boxed_str()));
    for (row, height) in [
        ("blog", tokens.sidebar_row_height),
        ("a", tokens.sidebar_row_height),
        ("old", tokens.sidebar_group_height),
    ] {
        let before = place(format!("row {row}")).unwrap();
        assert_eq!(before.size.height, height, "{row}");
        mac.click_rename(row);
        let field = mac.place_of("field Name").unwrap();
        assert_eq!(field.size.height, tokens.sidebar_line_height);
        assert_eq!(place(format!("row {row}")), Some(before), "nothing moves");
        mac.press("escape");
    }

    mac.window_context().simulate_event(MouseExitEvent {
        position: point(px(600.), px(300.)),
        ..MouseExitEvent::default()
    });
    mac.window_context()
        .simulate_mouse_move(point(px(600.), px(300.)), None, Modifiers::default());
    assert_eq!(mac.place_of("rename a"), None);
    mac.focus_editor();
    mac.press("f6 f6 home down down");
    assert_eq!(mac.highlighted(), "a");
    let row = mac.place_of("row a").unwrap();
    let shown = mac.place_of("rename a").unwrap();
    assert!(row.contains(&shown.origin) && row.contains(&shown.bottom_right()));
    mac.click("rename a");
    assert_eq!(mac.field_row().unwrap(), "[a] 1");
    mac.press("escape");

    let tree = mac.accessibility_tree();
    let button = described(&tree, "Rename a");
    assert!(button.contains("\"role\": \"Button\""), "{button}");
    mac.press("f2");
    let tree = mac.accessibility_tree();
    assert!(described(&tree, "Name").contains("\"role\": \"TextInput\""));
    mac.press("escape");
    let tooltip = |name: &'static str| {
        let button = mac.place_of(name).unwrap();
        let none = Modifiers::default();
        mac.window_context()
            .simulate_mouse_move(button.center(), None, none);
        mac.wait(Duration::from_secs(2));
        mac.place_of("tooltip").is_some()
    };
    assert!(tooltip("rename a"));
}

#[test]
fn a_name_that_a_draft_in_another_tab_has_is_taken() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two")]);
    mac.click("row a");
    mac.click("row b");
    mac.type_text("zero ");
    fs::remove_file(mac.path("b.md")).unwrap();
    mac.become_active();
    assert_eq!(mac.sidebar(), ["b 2 *", "blog", "  a 1"]);
    mac.click_rename("a");
    for name in ["b", "B"] {
        mac.press("cmd-a");
        mac.type_text(name);
        mac.press("enter");
        let row = format!("[{name}] (That name is taken.) 1");
        assert_eq!(mac.field_row().unwrap(), row);
    }
    assert_eq!(mac.tabs(), "a.md [b.md]");
    assert_eq!(mac.file("a.md").unwrap(), "one");
    assert_eq!(mac.file("b.md"), None);
    assert!(mac.has_recovery_copy("zero two"));
}

#[test]
fn the_field_closes_when_its_draft_goes_away() {
    let mac = with_folder(&[("a.md", "one"), ("b.md", "two")]);
    mac.become_active();
    mac.press("f6 f6 end f2");
    mac.type_text("c");
    assert_eq!(mac.field_row().unwrap(), "[c] 1");
    fs::remove_file(mac.path("b.md")).unwrap();
    mac.become_active();
    mac.draw();
    assert_eq!(mac.sidebar(), ["Untitled 0 *", "blog", "  a 1"]);
    assert_eq!(mac.listing().len(), 2);
    assert_eq!(mac.problem(), "");
    assert!(!mac.is_in_text());
    mac.press("home");
    assert_eq!(mac.highlighted(), "Untitled");
}

#[test]
fn a_listed_link_gets_another_name_and_its_folder_keeps_its_own() {
    let mut mac = Mac::new();
    fs::create_dir(mac.path("posts")).unwrap();
    mac.write("posts/a.md", "one");
    let link = mac.folder.path().join("link");
    std::os::unix::fs::symlink(mac.path("posts"), &link).unwrap();
    let settings = Settings {
        folders: vec![link.clone()],
        ..Settings::default()
    };
    settings.save(&*mac.files).unwrap();
    mac.launch();
    mac.click("row a");
    mac.type_text("zero ");

    mac.rename("link", "alias");
    assert_eq!(mac.sidebar(), ["alias", "  a 2 *"]);
    assert_eq!(mac.highlighted(), "alias");
    let alias = link.with_file_name("alias");
    assert_eq!(mac.remembered_folders(), std::slice::from_ref(&alias));
    assert_eq!(fs::read_link(&alias).unwrap(), mac.path("posts"));
    assert!(!link.exists());
    assert_eq!(mac.draft_path().unwrap(), mac.path("posts/a.md"));
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("posts/a.md").unwrap(), "zero one");
    assert_eq!(mac.problem(), "");

    mac.quit();
    mac.launch();
    assert_eq!(mac.sidebar(), ["alias", "  a 2 *"]);
}

const TREE: [(&str, &str); 5] = [
    ("a.md", "one"),
    ("2025/b.md", "one two"),
    ("2025/talks/c.md", SECTIONS),
    ("2025/talks/slides/d.md", "x"),
    ("ideas/e.md", "x"),
];

const TREE_ROWS: [&str; 14] = [
    "Untitled 0 *",
    "blog",
    "  a 1",
    "  2025",
    "    b 2",
    "    talks",
    "      c 9",
    "      empty",
    "      slides",
    "        d 1",
    "  ideas",
    "    e 1",
    "  outer",
    "    inner",
];

/// Pliny is open with a folder that has folders three deep, an empty one among them and one that
/// only holds a folder.
fn with_tree() -> Mac {
    let mac = with_folder(&TREE);
    fs::create_dir(mac.path("2025/talks/empty")).unwrap();
    fs::create_dir_all(mac.path("outer/inner")).unwrap();
    mac.become_active();
    mac
}

impl Mac {
    fn press_and_highlighted(&self, keys: &'static str) -> String {
        self.press(keys);
        self.highlighted()
    }

    /// Presses down from the first row until the row with this name is highlighted.
    fn go_to_row(&self, name: &str) {
        self.focus_editor();
        self.press("f6 f6 home");
        for _ in 0..self.sidebar().len() {
            if self.highlighted() == name {
                return;
            }
            self.press("down");
        }
        panic!("no row {name}");
    }
}

#[test]
fn folders_show_inside_their_folders_also_without_drafts() {
    let mac = with_tree();
    assert_eq!(mac.sidebar(), TREE_ROWS);

    fs::remove_file(mac.path("ideas/e.md")).unwrap();
    fs::create_dir_all(mac.path("2025/talks/slides/2/3/4")).unwrap();
    mac.write("2025/talks/slides/2/3/4/f.md", "one two three");
    mac.become_active();
    let mut rows = TREE_ROWS.map(String::from).to_vec();
    rows.remove(11);
    let deep = ["2", "  3", "    4", "      f 3"];
    rows.splice(10..10, deep.map(|row| format!("        {row}")));
    assert_eq!(mac.sidebar(), rows);
    assert!(mac.place_of("twist ideas").is_some());
    mac.click("twist ideas");
    mac.click("row ideas");
    assert_eq!(
        mac.sidebar(),
        rows,
        "a folder with nothing in it doesn't close"
    );
}

#[test]
fn a_folder_that_opens_again_has_what_was_open_inside_it() {
    let mac = with_tree();
    mac.click("twist slides");
    mac.click("row 2025");
    let closed = [
        "Untitled 0 *",
        "blog",
        "  a 1",
        "  > 2025",
        "  ideas",
        "    e 1",
        "  outer",
        "    inner",
    ];
    assert_eq!(mac.sidebar(), closed);
    mac.become_active();
    assert_eq!(mac.sidebar(), closed);
    mac.click("twist 2025");
    let mut rows = TREE_ROWS.map(String::from).to_vec();
    rows.remove(9);
    rows[8] = "      > slides".into();
    assert_eq!(mac.sidebar(), rows);

    mac.click("row talks");
    mac.click("row blog");
    assert_eq!(mac.sidebar(), ["Untitled 0 *", "> blog"]);
    mac.click("row blog");
    assert_eq!(mac.sidebar()[..5], rows[..5]);
    assert_eq!(mac.sidebar()[5..7], ["    > talks", "  ideas"]);

    mac.open("2025/talks/slides/d.md");
    let mut rows = TREE_ROWS.map(String::from).to_vec();
    rows.remove(0);
    rows[8] = "        d 1 *".into();
    assert_eq!(mac.sidebar(), rows, "every folder around the draft opens");
}

#[test]
fn the_keys_go_in_and_out_of_folders_at_any_depth() {
    let mac = with_tree();
    mac.click("row c");
    mac.press("f6 f6");
    let press = |keys| {
        mac.press(keys);
        mac.highlighted()
    };
    assert_eq!(mac.highlighted(), "c");
    assert_eq!(press("down down down"), "Old");
    assert_eq!(press("left"), "Flour");
    assert_eq!(press("left"), "c");
    assert_eq!(press("left"), "c");
    assert!(mac.sidebar().contains(&"      > c 9 *".into()));
    assert_eq!(press("left"), "talks");
    assert_eq!(press("left"), "talks");
    assert!(mac.sidebar().contains(&"    > talks".into()));
    assert_eq!(press("left"), "2025");
    assert_eq!(press("right"), "b");
    assert_eq!(press("down"), "talks");
    assert_eq!(press("down"), "ideas");
    assert_eq!(press("up right"), "talks");
    assert_eq!(press("right"), "c");
    assert_eq!(press("down"), "empty");
    assert_eq!(press("right"), "empty");
    assert_eq!(press("left"), "talks");
    assert_eq!(press("down down down"), "slides");
    assert_eq!(press("right"), "d");
    assert_eq!(press("right"), "d");
    assert_eq!(press("left"), "slides");
    assert_eq!(press("left"), "slides");
    assert_eq!(press("down"), "ideas");
    assert_eq!(press("up left"), "talks");
    assert_eq!(press("end"), "inner");
    assert_eq!(press("left"), "outer");
    assert_eq!(press("left left"), "blog");
    assert_eq!(press("up"), "blog");
    assert_eq!(press("left"), "blog");
    assert_eq!(mac.sidebar(), ["> blog"]);
}

#[test]
fn screen_readers_get_the_depth_of_every_folder() {
    let mac = with_tree();
    mac.click("row c");
    mac.click("twist slides");
    mac.press("f6 f6");
    let tree = mac.accessibility_tree();
    let has = |label: &str, expected: &[&str]| {
        let described = described(&tree, label);
        for expected in expected {
            assert!(
                described.contains(expected),
                "{described} has no {expected}"
            );
        }
    };
    let item = "\"role\": \"TreeItem\"";
    has("blog", &[item, "\"level\": 1", "\"expanded\": true"]);
    has("2025", &[item, "\"level\": 2", "\"expanded\": true"]);
    has("b", &[item, "\"level\": 3"]);
    has("talks", &[item, "\"level\": 3", "\"expanded\": true"]);
    has("c", &[item, "\"level\": 4", "\"selected\": true"]);
    has("Flour", &[item, "\"level\": 5"]);
    has("Old", &[item, "\"level\": 6"]);
    has("empty", &[item, "\"level\": 4"]);
    assert!(!described(&tree, "empty").contains("expanded"));
    has("slides", &[item, "\"level\": 4", "\"expanded\": false"]);
    has("inner", &[item, "\"level\": 3"]);

    mac.go_to_row("talks");
    let tree = mac.accessibility_tree();
    let button = described(&tree, "New folder in talks");
    assert!(button.contains("\"role\": \"Button\""), "{button}");
    assert!(
        button.contains("\"keyboard_shortcut\": \"⌘⇧N\""),
        "{button}"
    );
    mac.go_to_row("empty");
    mac.press("cmd-shift-n");
    let tree = mac.accessibility_tree();
    let field = described(&tree, "Name of the new folder");
    assert!(field.contains("\"role\": \"TextInput\""), "{field}");
    let row = described(&tree, "New Folder");
    assert!(row.contains("\"level\": 5"), "{row}");
    assert!(described(&tree, "empty").contains("\"expanded\": true"));
}

#[test]
fn a_folder_is_made_in_a_listed_folder_with_the_button_or_the_key() {
    let mac = with_tree();
    let before = mac.listing();
    mac.click_new_folder("blog");
    assert_eq!(
        mac.sidebar()[..5],
        ["Untitled 0 *", "blog", "  a 1", "  []", "  2025"]
    );
    assert_eq!(mac.highlighted(), "New Folder");
    assert_eq!(mac.listing(), before, "there's no folder without a name");
    mac.type_text(" drafts ");
    assert_eq!(mac.field_row().unwrap(), "[ drafts ]");
    mac.press("enter");
    assert!(mac.path("drafts").is_dir());
    assert_eq!(mac.listing().len(), before.len() + 1);
    assert_eq!(mac.highlighted(), "drafts");
    assert_eq!(mac.field_row(), None);
    assert!(!mac.is_in_text());
    let mut rows = TREE_ROWS.map(String::from).to_vec();
    rows.insert(10, "  drafts".into());
    assert_eq!(mac.sidebar(), rows);
    mac.become_active();
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.highlighted(), "drafts");

    mac.press("up up up up up up up up up");
    assert_eq!(mac.highlighted(), "blog");
    mac.press("left");
    assert_eq!(mac.sidebar(), ["Untitled 0 *", "> blog"]);
    mac.press("cmd-shift-n");
    assert_eq!(mac.sidebar()[1..4], ["blog", "  a 1", "  []"]);
    mac.type_text("zines");
    mac.press("enter");
    assert!(mac.path("zines").is_dir());
    assert_eq!(mac.highlighted(), "zines");
    rows.push("  zines".into());
    assert_eq!(mac.sidebar(), rows);
    assert_eq!(mac.problem(), "");
}

#[test]
fn a_folder_is_made_deep_inside_and_opens_the_folder_that_it_is_in() {
    let mac = with_tree();
    mac.click("twist slides");
    mac.click("row talks");
    mac.click("row 2025");
    mac.click("row 2025");
    assert_eq!(mac.sidebar()[5..7], ["    > talks", "  ideas"]);
    mac.click_new_folder("talks");
    assert_eq!(
        mac.sidebar()[5..10],
        [
            "    talks",
            "      c 9",
            "      []",
            "      empty",
            "      > slides"
        ]
    );
    mac.type_text("日本 👍🏽");
    mac.press("enter");
    assert!(mac.path("2025/talks/日本 👍🏽").is_dir());
    assert_eq!(mac.highlighted(), "日本 👍🏽");
    assert!(mac.sidebar().contains(&"      日本 👍🏽".into()));
    assert!(mac.sidebar().contains(&"      > slides".into()));

    mac.go_to_row("empty");
    mac.press("cmd-shift-n");
    assert_eq!(mac.field_row().unwrap(), "[]");
    mac.type_text("inside");
    mac.press("enter");
    assert!(mac.path("2025/talks/empty/inside").is_dir());
    assert_eq!(mac.highlighted(), "inside");
    let place = mac.sidebar().iter().position(|row| row == "      empty");
    assert_eq!(mac.sidebar()[place.unwrap() + 1], "        inside");
    assert_eq!(mac.press_and_highlighted("left"), "empty");
    assert_eq!(mac.press_and_highlighted("left"), "empty");
    assert!(mac.sidebar().contains(&"      > empty".into()));

    mac.go_to_row("slides");
    mac.press("cmd-shift-n");
    mac.type_text("2");
    mac.press("enter");
    assert!(mac.path("2025/talks/slides/2").is_dir());
    let place = mac.sidebar().iter().position(|row| row == "      slides");
    assert_eq!(
        mac.sidebar()[place.unwrap() + 1..][..2],
        ["        d 1", "        2"]
    );
}

#[test]
fn a_draft_is_saved_into_a_folder_that_was_just_made() {
    let mac = with_tree();
    mac.go_to_row("empty");
    mac.press("cmd-shift-n");
    mac.type_text("inside");
    mac.press("enter");
    mac.press("cmd-n");
    mac.type_text("two three");
    mac.go_to_row("inside");
    mac.press("escape");
    let inside = mac.path("2025/talks/empty/inside");
    let mut offered = None;
    mac.press("cmd-s");
    mac.app().simulate_new_path_selection(|folder| {
        offered = Some(folder.to_path_buf());
        Some(inside.join("f.md"))
    });
    mac.app().run_until_parked();
    assert_eq!(offered.unwrap(), inside);
    assert_eq!(
        fs::read_to_string(inside.join("f.md")).unwrap(),
        "two three"
    );
    let place = mac.sidebar().iter().position(|row| row == "      empty");
    assert_eq!(
        mac.sidebar()[place.unwrap()..][..4],
        [
            "      empty",
            "        inside",
            "          f 2 *",
            "      slides"
        ]
    );
}

#[test]
fn a_folder_with_a_name_that_cannot_be_used_is_not_made() {
    let mac = with_tree();
    let before = mac.listing();
    mac.go_to_row("2025");
    mac.press("cmd-shift-n");
    assert_eq!(mac.field_row().unwrap(), "[]");
    for (typed, problem) in [
        ("", "Type a name first."),
        ("   ", "Type a name first."),
        ("a/b", "A name can't have a slash in it."),
        (".", "“.” and “..” can't be names."),
        ("..", "“.” and “..” can't be names."),
        (
            ".a",
            "A name can't start with a dot, because Pliny hides those.",
        ),
        ("talks", "That name is taken."),
        ("b.md", "That name is taken."),
    ] {
        mac.press("cmd-a backspace");
        mac.type_text(typed);
        mac.press("enter");
        assert_eq!(mac.field_row().unwrap(), format!("[{typed}] ({problem})"));
        assert_eq!(mac.listing(), before);
        assert!(!mac.is_in_text());
    }
    let tree = mac.accessibility_tree();
    let described = described(&tree, "That name is taken.");
    assert!(described.contains("\"role\": \"Status\""), "{described}");
    mac.type_text("x");
    assert_eq!(mac.field_row().unwrap(), "[b.mdx]");

    mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
    mac.press("enter");
    let problem = "Pliny can't make the folder: the file, its folder or its disk is locked or \
                   read-only.";
    assert_eq!(mac.field_row().unwrap(), format!("[b.mdx] ({problem})"));
    assert_eq!(mac.listing(), before);
    mac.set_problems(|_| {});
    mac.press("enter");
    assert!(mac.path("2025/b.mdx").is_dir());
    assert_eq!(mac.highlighted(), "b.mdx");
    assert_eq!(mac.problem(), "");
}

#[test]
fn escape_or_leaving_the_field_without_a_name_makes_no_folder() {
    let mac = with_tree();
    let before = (mac.sidebar(), mac.listing());
    for row in ["blog", "talks", "empty"] {
        mac.go_to_row(row);
        mac.press("cmd-shift-n");
        mac.type_text("other");
        assert_eq!(mac.field_row().unwrap(), "[other]");
        mac.press("escape");
        assert_eq!((mac.sidebar(), mac.listing()), before);
        assert_eq!(mac.highlighted(), row);
        assert!(!mac.is_in_text());

        for typed in ["", "  ", ".hidden", "a/b"] {
            mac.press("cmd-shift-n");
            mac.type_text(typed);
            mac.focus_editor();
            mac.draw();
            assert_eq!((mac.sidebar(), mac.listing()), before, "{typed:?}");
            assert!(mac.is_in_text());
            assert_eq!(mac.problem(), "");
            mac.press("f6 f6");
            assert_eq!(mac.highlighted(), row);
        }
    }
    mac.press("escape");
    assert!(mac.is_in_text());
}

#[test]
fn leaving_the_field_with_a_name_makes_the_folder() {
    let mac = with_tree();
    mac.become_active();
    mac.go_to_row("talks");
    mac.press("cmd-shift-n");
    mac.type_text("made");
    mac.window_context().deactivate_window();
    mac.draw();
    assert_eq!(
        mac.field_row().unwrap(),
        "[made]",
        "another app is in front"
    );
    assert!(!mac.path("2025/talks/made").exists());
    mac.window_context()
        .update(|window, _| window.activate_window());
    mac.draw();
    assert_eq!(mac.field_row().unwrap(), "[made]");
    mac.focus_editor();
    mac.draw();
    assert!(mac.path("2025/talks/made").is_dir());
    assert_eq!(mac.field_row(), None);
    assert!(mac.sidebar().contains(&"      made".into()));
    assert!(mac.is_in_text(), "the keys stay where the writer went");

    let before = mac.listing();
    mac.go_to_row("talks");
    mac.press("cmd-shift-n");
    mac.type_text("made");
    mac.focus_editor();
    mac.draw();
    assert_eq!(mac.field_row(), None);
    assert_eq!(mac.listing(), before);
    assert_eq!(mac.problem(), "That name is taken.");

    mac.go_to_row("blog");
    mac.press("cmd-shift-n");
    mac.type_text("clicked");
    mac.click("row e");
    assert!(mac.path("clicked").is_dir());
    assert_eq!(mac.tabs(), "[e.md]");

    mac.go_to_row("blog");
    mac.press("cmd-shift-n");
    mac.click("row b");
    assert_eq!(mac.tabs(), "e.md [b.md]", "the row that was clicked opens");
    assert_eq!(mac.field_row(), None);

    mac.go_to_row("blog");
    mac.press("cmd-shift-n");
    mac.type_text("first");
    mac.click_new_folder("ideas");
    assert!(mac.path("first").is_dir());
    assert_eq!(
        mac.field_row(),
        None,
        "the button only made the first folder"
    );
    mac.click_new_folder("ideas");
    assert_eq!(mac.field_row().unwrap(), "[]");
    mac.click_rename("outer");
    assert_eq!(
        mac.field_row().unwrap(),
        "[outer]",
        "an empty field just closes"
    );
    mac.press("escape");
}

#[test]
fn a_draft_two_folders_below_a_renamed_one_saves_to_its_new_place() {
    let mac = with_tree();
    mac.click("row d");
    mac.type_text("more ");
    mac.click("row c");
    mac.click("twist slides");
    mac.click_rename("2025");
    assert_eq!(mac.field_row().unwrap(), "[2025]");
    mac.type_text("2026");
    mac.press("enter");
    let rows = |top: &str, middle: &str| {
        [
            "blog".into(),
            "  a 1".into(),
            format!("  {top}"),
            "    b 2".into(),
            format!("    {middle}"),
            "      c 9 *".into(),
        ]
    };
    assert_eq!(mac.sidebar()[..6], rows("2026", "talks"));
    assert!(mac.sidebar().contains(&"      > slides".into()));
    assert_eq!(mac.highlighted(), "2026");
    assert_eq!(mac.tabs(), "d.md [c.md]");
    mac.press("cmd-1");
    let path = mac.draft_path().unwrap();
    assert_eq!(path, mac.path("2026/talks/slides/d.md"));
    mac.wait(LONG_ENOUGH);
    assert_eq!(mac.file("2026/talks/slides/d.md").unwrap(), "more x");
    assert!(!mac.path("2025").exists());
    assert_eq!((mac.state(), mac.problem()), ("Saved", "".into()));
    assert!(mac.sidebar().contains(&"        d 2 *".into()));

    mac.click("twist slides");
    mac.click_rename("talks");
    assert_eq!(mac.field_row().unwrap(), "[talks]");
    mac.type_text("speeches");
    mac.press("enter");
    assert_eq!(mac.sidebar()[..5], rows("2026", "speeches")[..5]);
    assert_eq!(mac.sidebar()[5], "      c 9");
    assert!(mac.sidebar().contains(&"      > slides".into()));
    assert_eq!(mac.highlighted(), "speeches");
    let path = mac.draft_path().unwrap();
    assert_eq!(path, mac.path("2026/speeches/slides/d.md"));
    mac.press("escape");
    mac.type_text("even ");
    mac.press("cmd-2");
    mac.type_text("y");
    mac.wait(LONG_ENOUGH);
    let saved = mac.file("2026/speeches/slides/d.md").unwrap();
    assert_eq!(saved, "more even x");
    assert_ne!(mac.file("2026/speeches/c.md").unwrap(), SECTIONS);
    assert!(!mac.path("2026/talks").exists());
    assert_eq!(mac.problem(), "");
}

#[test]
fn the_buttons_of_a_folder_show_under_the_mouse_and_on_the_highlighted_row() {
    let mac = with_tree();
    let tokens = mac.read(|window, _| window.tokens.clone());
    let place = |name: String| mac.place_of(Box::leak(name.into_boxed_str()));
    for (row, height) in [
        ("blog", tokens.sidebar_row_height),
        ("talks", tokens.sidebar_group_height),
    ] {
        assert_eq!(place(format!("new folder in {row}")), None);
        mac.go_to_row(row);
        let whole = place(format!("row {row}")).unwrap();
        assert_eq!(whole.size.height, height);
        let twist = place(format!("twist {row}")).unwrap();
        let add = place(format!("new folder in {row}")).unwrap();
        let rename = place(format!("rename {row}")).unwrap();
        assert!(whole.contains(&add.origin) && whole.contains(&rename.bottom_right()));
        assert!(add.right() <= rename.left());
        let name = add.left() - twist.right();
        assert!(
            name >= tokens.sidebar_width / 3.,
            "{row} has {name} for its name"
        );
        if let Some(remove) = place(format!("remove {row}")) {
            assert!(rename.right() <= remove.left() && whole.contains(&remove.bottom_right()));
        }
    }
    assert_eq!(place("new folder in c".into()), None);
    mac.go_to_row("c");
    assert_eq!(place("new folder in c".into()), None);
    assert!(place("rename c".into()).is_some());

    let button = mac.place_of("new folder in talks");
    assert_eq!(button, None);
    let row = mac.place_of("row talks").unwrap();
    let none = Modifiers::default();
    mac.window_context()
        .simulate_mouse_move(row.center(), None, none);
    let button = mac.place_of("new folder in talks").unwrap();
    mac.window_context()
        .simulate_mouse_move(button.center(), None, none);
    mac.wait(Duration::from_secs(2));
    assert!(mac.place_of("tooltip").is_some());
}

#[test]
fn a_folder_that_cannot_be_read_gets_no_folder_inside() {
    let mac = with_tree();
    fs::set_permissions(mac.path("ideas"), fs::Permissions::from_mode(0o000)).unwrap();
    mac.become_active();
    let rows = mac.sidebar();
    let place = rows.iter().position(|row| row == "  ideas").unwrap();
    assert_eq!(rows[place + 1], "    Pliny can't read this folder.");
    mac.go_to_row("ideas");
    assert_eq!(mac.place_of("new folder in ideas"), None);
    mac.press("cmd-shift-n");
    assert_eq!(mac.field_row(), None);
    fs::set_permissions(mac.path("ideas"), fs::Permissions::from_mode(0o755)).unwrap();
}
