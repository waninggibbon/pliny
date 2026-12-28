#![cfg(target_os = "macos")]

use std::{
    collections::HashMap,
    env,
    fs::{self, TryLockError},
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{self, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use gpui::{
    Bounds, ClickEvent, ClipboardItem, Context, EntityInputHandler as _, HeadlessAppContext,
    KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, OperatingSystem,
    OwnedMenuItem, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext, TestDispatcher,
    VisualTestContext, Window, WindowAppearance, WindowHandle, point, px, size,
};
use pliny_core::{FileAccess, FileError, Settings, WindowPlace};
use pliny_doc::{Command, Position, Selection, ViewMode};
use pliny_editor::Tokens;
use pliny_theme::{Appearance, Colors, Planet, Shade, Side, Theme};
use tempfile::TempDir;

use crate::{
    Folders, MacFiles,
    bars::{WindowTokens, WordCount},
    draft_window::DraftWindow,
    launch::{Lock, fit, launch_with, lock_folder},
    settings::{SetAppearance, SetPlanet, SetSide},
    toolbar::{SELECTION_PAUSE, place_beside},
};

const POST: &str = "# Rye bread\n\nMix the flour and the water.\n";
const THEIRS: &str = "# Rye bread\n\nMix the flour, the water and the salt.\n";
const LONG_ENOUGH: Duration = Duration::from_secs(5);

/// The real files in a temporary folder, with problems on request.
struct Files {
    files: MacFiles,
    problems: Mutex<Problems>,
}

#[derive(Clone, Default)]
struct Problems {
    reading: Option<FileError>,
    writing: Option<FileError>,
    app_folder: Option<FileError>,
}

impl Files {
    fn problem(&self, which: impl Fn(&Problems) -> &Option<FileError>) -> Result<(), FileError> {
        match which(&self.problems.lock().unwrap()) {
            Some(problem) => Err(problem.clone()),
            None => Ok(()),
        }
    }
}

impl FileAccess for Files {
    fn read_draft(&self, draft: &Path) -> Result<Vec<u8>, FileError> {
        self.problem(|it| &it.reading)?;
        self.files.read_draft(draft)
    }

    fn replace_draft(
        &self,
        draft: &Path,
        expected: &[u8],
        contents: &[u8],
    ) -> Result<(), FileError> {
        self.problem(|it| &it.writing)?;
        self.files.replace_draft(draft, expected, contents)
    }

    fn create_draft(&self, draft: &Path, contents: &[u8]) -> Result<(), FileError> {
        self.problem(|it| &it.writing)?;
        self.files.create_draft(draft, contents)
    }

    fn app_files(&self, folder: &str) -> Result<Vec<String>, FileError> {
        self.files.app_files(folder)
    }

    fn read_app_file(&self, path: &str) -> Result<Vec<u8>, FileError> {
        self.files.read_app_file(path)
    }

    fn create_app_file(&self, path: &str, contents: &[u8]) -> Result<(), FileError> {
        self.problem(|it| &it.app_folder)?;
        self.files.create_app_file(path, contents)
    }

    fn remove_app_file(&self, path: &str) -> Result<(), FileError> {
        self.problem(|it| &it.app_folder)?;
        self.files.remove_app_file(path)
    }
}

/// A Mac with a temporary disk, where Pliny can be open.
struct Mac {
    folder: TempDir,
    files: Arc<Files>,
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
        });
        Self {
            folder,
            files,
            app: None,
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
        let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
        let app = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system);
        let folders = Folders {
            app: self.folder.path().join("app"),
            documents: self.folder.path().join("blog"),
        };
        app.update(|cx| launch_with(self.files.clone(), folders, cx));
        app.run_until_parked();
        app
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
        let step = Duration::from_millis(50);
        for _ in 0..time.as_millis() / step.as_millis() {
            self.app().executor().advance_clock(step);
            self.app().run_until_parked();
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
    fn check_colors(&self, colors: Colors) {
        let tokens = self.read(|window, _| window.tokens.clone());
        assert_eq!(tokens, WindowTokens::new(colors));
        let tokens = Tokens::new(colors);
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

    fn has_copy(&self, text: &str) -> bool {
        self.app_files("copies").iter().any(|copy| copy == text)
    }

    fn has_recovery_copy(&self, text: &str) -> bool {
        let copies = self.app_files("recovery");
        copies.iter().any(|copy| copy.ends_with(text))
    }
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

    mac.press("cmd-w");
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
    mac.press("cmd-w");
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

/// Every way to close the window. The menu runs the same actions as the keys.
const WAYS_OUT: [fn(&Mac); 3] = [
    |mac| mac.press("cmd-w"),
    |mac| mac.press("cmd-q"),
    |mac| {
        assert!(
            !mac.window_context().simulate_close(),
            "Pliny closes it itself"
        );
        mac.app().run_until_parked();
    },
];

#[test]
fn every_way_out_saves_first() {
    for close in WAYS_OUT {
        let mut mac = Mac::with_post();
        mac.type_text("New: ");
        close(&mac);
        assert_eq!(mac.question(), None);
        assert_eq!(
            mac.file("post.md").unwrap(),
            format!("# New: {}", &POST[2..])
        );
        mac.check_is_closed();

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
        mac.check_is_closed();

        let mut mac = Mac::with_new_draft();
        mac.type_text("Bread");
        close(&mac);
        mac.answer("save this draft?", "Don't Save");
        assert!(mac.has_copy("Bread"));
        mac.check_is_closed();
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

    for command in WAYS_OUT.into_iter().chain(keys) {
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
    for command in WAYS_OUT.into_iter().chain(keys.into_iter().skip(1)) {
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
        for close in WAYS_OUT {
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
            mac.check_is_closed();

            let mut mac = refused();
            mac.answer(words, "Close Without Saving");
            assert!(mac.has_copy(&typed));
            assert_eq!(mac.file("post.md").unwrap(), POST);
            mac.check_is_closed();

            let mut mac = refused();
            mac.answer(words, "Save as Another File…");
            mac.choose("other.md");
            mac.answer("can't be saved as “other.md”", "Try Again");
            mac.set_problems(|_| {});
            mac.answer("can't be saved as “other.md”", "Try Again");
            assert_eq!(mac.file("other.md").unwrap(), typed);
            mac.check_is_closed();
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
    for close in WAYS_OUT {
        let (mac, mine) = conflicted();
        close(&mac);
        mac.answer("Another app changed “post.md” too", "Cancel");
        assert_eq!((mac.text(), mac.has_conflict()), (mine.clone(), true));

        let (mut mac, mine) = conflicted();
        close(&mac);
        mac.answer("Another app changed", "Close Without Saving");
        assert!(mac.has_copy(&mine));
        assert_eq!(mac.file("post.md").unwrap(), THEIRS);
        mac.check_is_closed();

        let (mut mac, mine) = conflicted();
        close(&mac);
        mac.answer("Another app changed", "Save as Another File…");
        mac.choose("mine.md");
        assert_eq!(mac.file("mine.md").unwrap(), mine);
        assert_eq!(mac.file("post.md").unwrap(), THEIRS);
        mac.check_is_closed();
    }
}

#[test]
fn new_and_open_close_the_draft_first() {
    type Replace = fn(&Mac);
    let replace: [(&str, Replace); 2] = [
        ("", |mac| mac.press("cmd-n")),
        (THEIRS, |mac| mac.open("other.md")),
    ];
    for (text, replace) in replace {
        let mac = Mac::with_post();
        mac.write("other.md", THEIRS);
        mac.type_text("Good ");
        let typed = mac.text();
        replace(&mac);
        assert_eq!((mac.text().as_str(), mac.question()), (text, None));
        assert_eq!(mac.file("post.md").unwrap(), typed);
        mac.press("cmd-z");
        assert_eq!(mac.text(), text, "undo stays in this draft");

        let new_draft = || {
            let mac = Mac::with_new_draft();
            mac.write("other.md", THEIRS);
            mac.type_text("Bread");
            replace(&mac);
            mac
        };
        let mac = new_draft();
        mac.answer("save this draft?", "Cancel");
        assert_eq!(mac.text(), "Bread");
        replace(&mac);
        mac.answer("save this draft?", "Save…");
        mac.choose("bread");
        assert_eq!(
            (mac.text().as_str(), mac.file("bread.md").unwrap().as_str()),
            (text, "Bread")
        );
        let mac = new_draft();
        mac.answer("save this draft?", "Don't Save");
        assert_eq!(mac.text(), text);
        assert!(mac.has_copy("Bread"));

        let mac = Mac::with_post();
        mac.write("other.md", THEIRS);
        mac.type_text("Good ");
        mac.set_problems(|it| it.writing = Some(FileError::ReadOnly));
        replace(&mac);
        mac.answer("“post.md” can't be saved", "Cancel");
        assert_eq!(mac.text(), typed);
        assert_eq!(mac.title(), "• post.md");
        mac.type_text("old ");
        mac.set_problems(|_| {});
        mac.wait(LONG_ENOUGH);
        assert_eq!(mac.file("post.md").unwrap(), mac.text());
    }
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
    assert_eq!(mac.title(), "post.md");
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
fn text_from_before_a_crash_waits_for_an_answer() {
    for is_new in [false, true] {
        let (mut mac, text) = crashed(is_new);
        for _ in 0..2 {
            mac.launch();
            mac.answer("Pliny closed before", "Decide Later");
            assert_eq!(
                (mac.text().as_str(), mac.title().as_str()),
                ("", "Untitled")
            );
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
        assert_eq!((mac.text().as_str(), mac.question()), ("", None));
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
    mac.type_text("Third");
    mac.open("post.md");
    mac.answer("save this draft?", "Don't Save");
    mac.answer("could save “post.md”", "Recover");
    assert_eq!(mac.text(), text);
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
    for act in [DraftWindow::start_new, DraftWindow::close] {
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
    assert_eq!(mac.file("post.md").unwrap(), text);
    assert_eq!(mac.text(), THEIRS);

    let (mut mac, recovered) = crashed(false);
    mac.launch();
    mac.app().simulate_prompt_answer("Recover");
    mac.type_during("Salt", |_, _, _| {});
    mac.app().run_until_parked();
    mac.answer("save this draft?", "Don't Save");
    assert!(mac.has_copy("Salt"));
    assert_eq!(mac.text(), recovered);
}

#[test]
fn a_draft_that_changed_while_the_last_one_closed_is_read_again() {
    let mac = Mac::with_new_draft();
    mac.type_text("Bread");
    mac.write("post.md", POST);
    mac.open("post.md");
    mac.write("post.md", THEIRS);
    mac.answer("save this draft?", "Don't Save");
    assert_eq!((mac.text().as_str(), mac.state()), (THEIRS, "Saved"));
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
    for close in WAYS_OUT {
        let mut mac = Mac::with_post();
        mac.compose("にほ");
        assert_eq!(mac.title(), "post.md", "it isn't in the draft yet");
        close(&mac);
        assert_eq!(
            mac.file("post.md").unwrap(),
            format!("# にほ{}", &POST[2..])
        );
        mac.check_is_closed();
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
    mac.press("cmd-n");
    mac.answer("save", "Don't Save");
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
    for (keys, before, after) in cases {
        let start = before.find('⟦').unwrap();
        let end = before.find('⟧').unwrap() - '⟦'.len_utf8();
        mac.write("case.md", before.replace(['⟦', '⟧'], ""));
        mac.open("case.md");
        mac.select(start, end);
        mac.press(keys);
        assert_eq!(mac.text(), after, "{keys} in {before:?}");
        mac.press("cmd-n");
    }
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
        "File: Close cmd-w",
        "File: Save cmd-s",
        "File: Save As… cmd-shift-s",
        "Edit: Undo cmd-z",
        "Edit: Redo cmd-shift-z",
        "Edit: Cut cmd-x",
        "Edit: Copy cmd-c",
        "Edit: Paste cmd-v",
        "Edit: Select All cmd-a",
        "Format: Bold cmd-b",
        "Format: Italic cmd-i",
        "Format: Strikethrough cmd-shift-x",
        "Format: Code cmd-e",
        "Format: Paragraph alt-cmd-0",
        "Format: Heading 1 alt-cmd-1",
        "Format: Heading 2 alt-cmd-2",
        "Format: Heading 3 alt-cmd-3",
        "Format: Heading 4 alt-cmd-4",
        "Format: Heading 5 alt-cmd-5",
        "Format: Heading 6 alt-cmd-6",
        "Format: Numbered List cmd-shift-7",
        "Format: Bulleted List cmd-shift-8",
        "Format: Quote cmd-shift-9",
        "View: Show or Hide Markdown Symbols cmd-/",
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
    mac.check_colors(Theme::default().colors(Shade::Light));

    mac.run(SetAppearance(Appearance::Dark));
    mac.run(SetPlanet(Planet::Mars));
    assert_eq!(mac.checked(), ["Dark", "Mars"]);
    let mars = Theme {
        planet: Planet::Mars,
        ..DARK_LAND
    };
    mac.check_colors(mars.colors(Shade::Light));
    mac.run(SetSide(Side::Land));
    assert_eq!(mac.checked(), ["Dark", "Terra", "Land"]);
    mac.check_colors(DARK_LAND.colors(Shade::Light));
    assert_eq!(mac.problem(), "");

    mac.press("cmd-w");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.checked(), ["Dark", "Terra", "Land"]);
    mac.check_colors(DARK_LAND.colors(Shade::Light));
    mac.write("post.md", POST);
    mac.open("post.md");
    mac.check_colors(DARK_LAND.colors(Shade::Light));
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
    mac.check_colors(Theme::default().colors(Shade::Dark));
    system_changes(WindowAppearance::Light);
    mac.check_colors(Theme::default().colors(Shade::Light));

    mac.run(SetAppearance(Appearance::Light));
    system_changes(WindowAppearance::Dark);
    mac.check_colors(Theme::default().colors(Shade::Light));
    mac.run(SetAppearance(Appearance::MatchSystem));
    mac.check_colors(Theme::default().colors(Shade::Dark));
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
    mac.press("cmd-w");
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
    mac.check_colors(DARK_LAND.colors(Shade::Light));
    mac.press("right");
    assert_eq!(mac.problem(), problem);

    mac.set_problems(|_| {});
    mac.run(SetSide(Side::Land));
    assert_eq!(mac.problem(), "");
    mac.press("cmd-w");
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
    mac.press("cmd-w");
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
    mac.press("cmd-w");
    mac.check_is_closed();
    assert_eq!(mac.app_files("settings"), ["pliny settings 2\n"]);

    mac.launch();
    mac.window_context()
        .simulate_resize(size(px(800.), px(600.)));
    mac.run(SetPlanet(Planet::Mars));
    mac.press("cmd-w");
    mac.check_is_closed();
    mac.launch();
    assert_eq!(mac.window_bounds().size, size(px(800.), px(600.)));
}

#[test]
fn the_title_moves_over_in_full_screen() {
    let mac = Mac::with_post();
    let mut window = mac.window_context();
    let tokens = mac.read(|window, _| window.tokens.clone());
    let mut title = || window.debug_bounds("title").unwrap();
    let before = title();
    assert_eq!(before.left(), tokens.system_buttons_width);
    let toggle = || {
        mac.window_context()
            .update(|window, _| window.toggle_fullscreen());
        mac.app().run_until_parked();
    };
    toggle();
    assert_eq!(title().left(), tokens.side_padding);
    toggle();
    assert_eq!(title(), before);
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
    mac.press("cmd-w");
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

const TOGGLES: [(&str, &str); 5] = [
    ("Bold", "toolbar Bold"),
    ("Italic", "toolbar Italic"),
    ("Strikethrough", "toolbar Strikethrough"),
    ("Bulleted list", "toolbar Bulleted list"),
    ("Numbered list", "toolbar Numbered list"),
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
    assert!(mac.is_in_text());
    mac.press("f6 tab escape");
    assert!(mac.is_in_text());

    let (mac, mine) = conflicted();
    mac.press("f6 f6 tab enter x");
    let bold = format!("{}**x**{}", &mine[..11], &mine[11..]);
    assert_eq!(mac.text(), bold);
    assert!(mac.has_conflict());
    mac.press("f6 f6 f6");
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
        let ends = ["toolbar Undo", "toolbar Redo"];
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

/// How much a pixel's color can differ before it counts as another color.
const COLOR_TOLERANCE: u8 = 24;

/// How many pixels in a square of 32 by 32 can be another color, because versions of macOS smooth
/// letters differently.
const PIXEL_TOLERANCE: usize = 100;

/// The page in hidden mode, in faded mode with a conflict and a problem, the same in dark, and the
/// smallest window with all of that. Then the style menu and the bar on selected text.
#[test]
fn looks_the_same_as_its_screenshots() {
    let tokens = WindowTokens::new(Theme::default().colors(Shade::Light));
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
    ] {
        let mac = Mac::new();
        let (width, height) = (window_size.width.as_f32(), window_size.height.as_f32());
        let settings = Settings {
            window: Some(place(0, 0, width as u32, height as u32)),
            ..Settings::default()
        };
        settings.save(&*mac.files).unwrap();
        mac.write("rye.md", DRAFT);
        let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
        let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
            gpui_platform::current_headless_renderer()
        });
        let folders = Folders {
            app: mac.folder.path().join("app"),
            documents: mac.path(""),
        };
        cx.update(|cx| launch_with(mac.files.clone(), folders, cx));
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
        if name.ends_with("StyleMenu") {
            cx.update(|cx| {
                window.update(cx, |view, window, cx| {
                    view.open_menu(&ClickEvent::default(), window, cx);
                })
            })
            .unwrap();
        }
        if name.ends_with("SelectionBar") {
            cx.advance_clock(SELECTION_PAUSE);
            cx.run_until_parked();
        }
        if mode == ViewMode::Faded {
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
