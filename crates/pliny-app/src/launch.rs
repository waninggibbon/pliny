use std::{
    env,
    fs::{DirBuilder, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::Context as _;
use gpui::{
    Action, App, AppContext as _, Bounds, Context, DisplayId, EmptyView, Global, KeyBinding, Menu,
    MenuItem, OsAction, Pixels, PromptButton, PromptLevel, QuitMode, Size, Task, TitlebarOptions,
    Window, WindowBounds, WindowOptions, actions, point, px, size,
};
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use pliny_core::{
    FileAccess, FoundSettings, LastTabs, Recoverable, SavedFileProblem, WindowPlace,
    find_last_tabs, find_recoverable, find_settings,
};
use pliny_doc::{BlockFormat, Command, Format};
use pliny_editor::{
    Copy, Cut, Paste, PasteAndMatchStyle, RunCommand, SelectAll, SwitchView, register_font,
};
use pliny_theme::{Appearance, FontFile, Planet, Reading, Shade, Side, Theme, tokens::fonts};

use crate::{
    MacFiles,
    bars::{self, WindowTokens},
    clipboard::MacClipboard,
    draft_window::System,
    draft_window::{DraftWindow, Start, display_name},
    find_bar::{self, FindNext, FindPrevious, ShowFind, ShowFindAndReplace},
    focus_mode::{self, EnterOrLeaveFocusMode},
    link_field::{self, RemoveLink, ShowLink},
    settings::{
        LargerText, OpenSettings, SetAppearance, SetPlanet, SetSide, SmallerText, TabMemory,
        UsualTextSize,
    },
    sidebar,
    spelling::MacSpelling,
    substitutions::MacSubstitutions,
    text_field, toolbar,
    view_options::{self, SetSymbols, ShowViewOptions},
};

actions!(
    pliny,
    [
        NewDraft,
        OpenDraft,
        AddFolder,
        SaveDraft,
        SaveDraftAs,
        /// Opens the field for the name of the draft that shows, in the sidebar.
        RenameDraft,
        /// Closes the tab that shows. An empty draft takes the place of the only one.
        CloseTab,
        CloseWindow,
        MinimizeWindow,
        ShowNextTab,
        ShowPreviousTab,
        ShowOrHideSidebar,
        HidePliny,
        HideOthers,
        ShowAll,
        Quit,
        /// Goes from the text to the question about a conflict if there is one, then to the
        /// toolbar, to the sidebar if it shows, to the View button, and then back to the text.
        FocusBar,
    ]
);

/// Shows the tab with this number, from 1 on.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct ShowTab(pub usize);

/// A Pliny that's quitting can still have the app folder for a moment.
const LOCK_TRIES: usize = 10;
const LOCK_PAUSE: Duration = Duration::from_millis(100);

/// Where Pliny keeps its own data, and where it suggests to save drafts.
#[derive(Clone, Debug)]
pub struct Folders {
    pub app: PathBuf,
    pub documents: PathBuf,
}

impl Folders {
    pub fn of_this_account() -> anyhow::Result<Self> {
        let home = env::home_dir().context("this account has no home folder")?;
        Ok(Self {
            app: home.join("Library/Application Support/Pliny"),
            documents: home.join("Documents"),
        })
    }
}

/// Opens Pliny's window, or says that it's already open.
pub fn launch(folders: Folders, cx: &mut App) {
    cx.set_reduce_motion(reduces_motion());
    cx.observe_new(|_: &mut DraftWindow, window, cx| {
        if let Some(window) = window {
            // The setting is in another app, so it changes while this window isn't active.
            cx.observe_window_activation(window, |_, _, cx| {
                cx.set_reduce_motion(reduces_motion());
            })
            .detach();
        }
    })
    .detach();
    let files = Arc::new(MacFiles::new(folders.app.clone()));
    let load_fonts = {
        let (files, app_folder) = (files.clone(), folders.app.clone());
        move || load_fonts(&*files, &app_folder)
    };
    let system = System {
        clipboard: Rc::new(MacClipboard),
        spelling: Rc::new(MacSpelling),
        substitutions: Rc::new(MacSubstitutions),
    };
    launch_with(files, system, load_fonts, folders, cx);
}

/// Puts the fonts in the app folder, because macOS takes them only from files, and lets this
/// process use them. One that can't be used doesn't stop the others. The error is the first one.
pub(crate) fn load_fonts(files: &dyn FileAccess, app_folder: &Path) -> anyhow::Result<()> {
    let load = |font: &FontFile| {
        let path = format!("fonts/{}", font.path);
        let is_there = files
            .read_app_file(&path)
            .is_ok_and(|contents| contents == font.contents);
        if !is_there {
            files.remove_app_file(&path)?;
            files.create_app_file(&path, font.contents)?;
        }
        register_font(&app_folder.join(path))
    };
    let results: Vec<_> = fonts::FILES.iter().map(load).collect();
    results.into_iter().collect()
}

/// Whether the Mac's Reduce Motion setting is on. GPUI doesn't ask the system.
fn reduces_motion() -> bool {
    // SAFETY: both methods take nothing and are called on the thread that draws the window. The
    // shared workspace is never nil.
    unsafe {
        let workspace: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        msg_send![&*workspace, accessibilityDisplayShouldReduceMotion]
    }
}

/// `load_fonts` runs away from the thread that draws the window, and before there is one.
pub(crate) fn launch_with(
    files: Arc<dyn FileAccess>,
    system: System,
    load_fonts: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    folders: Folders,
    cx: &mut App,
) {
    cx.set_quit_mode(QuitMode::LastWindowClosed);
    pliny_editor::bind_keys(cx);
    bars::bind_keys(cx);
    sidebar::bind_keys(cx);
    focus_mode::bind_keys(cx);
    find_bar::bind_keys(cx);
    link_field::bind_keys(cx);
    text_field::bind_keys(cx);
    toolbar::bind_keys(cx);
    view_options::bind_keys(cx);
    bind_keys(cx);
    add_actions(cx);
    cx.set_menus(menus(Theme::default()));
    cx.spawn(async move |cx| {
        let looking = cx.background_spawn({
            let files = files.clone();
            let executor = cx.background_executor().clone();
            async move {
                let is_open = |lock: &Result<_, _>| matches!(lock, Err(TryLockError::WouldBlock));
                let mut lock = lock_folder(&folders.app);
                for _ in 0..LOCK_TRIES {
                    if is_open(&lock) {
                        executor.timer(LOCK_PAUSE).await;
                        lock = lock_folder(&folders.app);
                    }
                }
                (!is_open(&lock)).then(|| {
                    let found = Found {
                        recoverable: find_recoverable(&*files),
                        settings: find_settings(&*files),
                        last_tabs: find_last_tabs(&*files),
                        fonts: load_fonts(),
                    };
                    (lock, found)
                })
            }
        });
        let opening = match looking.await {
            Some((lock, found)) => {
                cx.update(|cx| open_window(files, system, folders.documents, lock, found, cx))
            }
            None => cx.update(say_already_open),
        };
        match opening.await {
            Ok(()) => cx.update(|cx| cx.activate(true)),
            Err(error) => {
                eprintln!("Pliny couldn't open its window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        }
    })
    .detach();
}

struct Found {
    recoverable: Recoverable,
    settings: FoundSettings,
    last_tabs: (LastTabs, Option<SavedFileProblem>),
    fonts: anyhow::Result<()>,
}

/// Pliny has the app folder to itself for as long as this is open. The system closes it even if
/// Pliny is killed.
pub(crate) struct Lock {
    pub _file: File,
}

impl Global for Lock {}

pub(crate) fn lock_folder(app_folder: &Path) -> Result<File, TryLockError> {
    let open = || {
        let mut folders = DirBuilder::new();
        folders.recursive(true).mode(0o700).create(app_folder)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false).mode(0o600);
        options.open(app_folder.join("lock"))
    };
    let file = open().map_err(TryLockError::Error)?;
    file.try_lock()?;
    Ok(file)
}

fn open_window(
    files: Arc<dyn FileAccess>,
    system: System,
    documents: PathBuf,
    lock: Result<File, TryLockError>,
    found: Found,
    cx: &mut App,
) -> Task<anyhow::Result<()>> {
    // Without its folder Pliny has no recovery copies that a second one could take, so it can open.
    let folder_problem = match lock {
        Ok(file) => {
            cx.set_global(Lock { _file: file });
            None
        }
        Err(error) => {
            let error = io::Error::from(error);
            Some(format!(
                "Pliny can't use its folder, so a crash could lose text: {error}"
            ))
        }
    };
    let (last_tabs, tabs_problem) = found.last_tabs;
    let recoverable = found.recoverable;
    // The others all follow from a folder that can't be used.
    let problem = folder_problem.or_else(|| {
        let text = recoverable
            .problem
            .map(|error| format!("Text from before a crash can't be read: {error}"));
        let tabs = tabs_problem.map(|it| format!("The last open tabs can't be read: {it}"));
        let fonts = found.fonts.err();
        let fonts = fonts.map(|error| format!("Pliny's fonts can't be used: {error:#}"));
        let problems: Vec<String> = text.into_iter().chain(tabs).chain(fonts).collect();
        (!problems.is_empty()).then(|| problems.join(". "))
    });
    let settings = found.settings;
    let tokens = default_tokens();
    let (display_id, bounds) = place_to_open(settings.settings.window.as_ref(), &tokens, cx);
    let settings = OpenSettings::start(files.clone(), settings, cx);
    let tab_memory = TabMemory::start(files.clone(), last_tabs.clone(), cx);
    let start = Start {
        system,
        recovered: recoverable.drafts,
        last_tabs,
        problem,
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(tokens.smallest_window),
        display_id,
        titlebar: Some(TitlebarOptions {
            title: Some("Pliny".into()),
            appears_transparent: true,
            traffic_light_position: Some(tokens.system_buttons),
        }),
        app_owns_titlebar_drag: true,
        ..WindowOptions::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        cx.new(|cx| DraftWindow::new(files, documents, start, settings, tab_memory, window, cx))
    });
    cx.foreground_executor()
        .spawn(async move { opening.await.map(|_| ()) })
}

/// Where the window was, on the main display if its own is gone. Without a last place, that's the
/// middle of the main display.
fn place_to_open(
    place: Option<&WindowPlace>,
    tokens: &WindowTokens,
    cx: &App,
) -> (Option<DisplayId>, Bounds<Pixels>) {
    let Some(place) = place else {
        return (None, Bounds::centered(None, tokens.window_size, cx));
    };
    let name = Some(&place.display).filter(|name| !name.is_empty());
    let mut displays = cx.displays().into_iter();
    let display = displays
        .find(|display| name.is_some() && display_name(&**display).as_ref() == name)
        .or_else(|| cx.primary_display());
    let Some(display) = display else {
        return (None, Bounds::centered(None, tokens.window_size, cx));
    };
    let bounds = fit(place, tokens.smallest_window, display.visible_bounds());
    (Some(display.id()), bounds)
}

/// Moves and shrinks a place as much as it takes to be all on screen.
pub(crate) fn fit(
    place: &WindowPlace,
    smallest: Size<Pixels>,
    screen: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let last = size(px(place.width as f32), px(place.height as f32));
    let size = last.max(&smallest).min(&screen.size);
    let origin = point(px(place.left as f32), px(place.top as f32));
    let furthest = screen.bottom_right() - point(size.width, size.height);
    Bounds {
        origin: origin.min(&furthest).max(&screen.origin),
        size,
    }
}

/// For what's needed before there's a window to say how it looks.
fn default_tokens() -> WindowTokens {
    WindowTokens::new(Theme::default(), Shade::Light, Reading::default())
}

fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Pliny".into()),
            ..TitlebarOptions::default()
        }),
        ..WindowOptions::default()
    }
}

fn say_already_open(cx: &mut App) -> Task<anyhow::Result<()>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            None,
            default_tokens().smallest_window,
            cx,
        )),
        ..window_options()
    };
    let opening = cx.open_window(options, |_, cx| cx.new(|_| EmptyView));
    cx.spawn(async move |cx| {
        let window = opening.await?;
        let answer = window.update(cx, |_, window, cx| {
            window.prompt(
                PromptLevel::Info,
                "Pliny is already open",
                Some("Only one can be open at a time. Look for its window, or for Pliny in the Dock."),
                &[PromptButton::ok("Quit")],
                cx,
            )
        })?;
        cx.spawn(async move |cx| {
            // Closing the window answers it too.
            if answer.await.is_err() {
                eprintln!("Pliny is already open");
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
        Ok(())
    })
}

type InWindow = fn(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>);

/// These work whatever has the focus, and after something that had it is gone.
fn add_actions(cx: &mut App) {
    fn add<A: Action>(act: InWindow, cx: &mut App) {
        cx.on_action(move |_: &A, cx| {
            // The window is still busy with the key press.
            cx.defer(move |cx| {
                in_window(act, cx);
            });
        });
    }
    add::<NewDraft>(DraftWindow::start_new, cx);
    add::<OpenDraft>(DraftWindow::choose_draft, cx);
    add::<AddFolder>(DraftWindow::choose_folder, cx);
    add::<SaveDraft>(DraftWindow::save, cx);
    add::<SaveDraftAs>(DraftWindow::save_as_another, cx);
    add::<RenameDraft>(DraftWindow::rename_draft, cx);
    add::<CloseTab>(DraftWindow::close_tab, cx);
    add::<CloseWindow>(DraftWindow::close, cx);
    add::<ShowNextTab>(DraftWindow::show_next_tab, cx);
    add::<ShowPreviousTab>(DraftWindow::show_previous_tab, cx);
    cx.on_action(|ShowTab(number): &ShowTab, cx| {
        let index = number.saturating_sub(1);
        cx.defer(move |cx| {
            in_window(|this, window, cx| this.show_tab(index, window, cx), cx);
        });
    });
    add::<ShowOrHideSidebar>(DraftWindow::show_or_hide_sidebar, cx);
    cx.on_action(|SetSymbols(mode): &SetSymbols, cx| {
        let mode = *mode;
        cx.defer(move |cx| {
            in_window(|this, _, cx| this.set_symbols(mode, cx), cx);
        });
    });
    add::<EnterOrLeaveFocusMode>(DraftWindow::enter_or_leave_focus_mode, cx);
    add::<ShowViewOptions>(DraftWindow::show_view_options, cx);
    add::<FocusBar>(DraftWindow::focus_bar, cx);
    add::<MinimizeWindow>(|_, window, _| window.minimize_window(), cx);
    cx.on_action(|_: &HidePliny, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| {
        cx.defer(|cx| {
            if !in_window(DraftWindow::close, cx) {
                cx.quit();
            }
        });
    });
}

/// Returns whether there's a window.
fn in_window(
    act: impl FnOnce(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>),
    cx: &mut App,
) -> bool {
    let mut windows = cx.windows().into_iter();
    let Some(window) = windows.find_map(|window| window.downcast::<DraftWindow>()) else {
        return false;
    };
    if let Err(error) = window.update(cx, act) {
        eprintln!("Pliny's window can't be reached: {error:#}");
        return false;
    }
    true
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-n", NewDraft, None),
        KeyBinding::new("cmd-o", OpenDraft, None),
        KeyBinding::new("cmd-shift-o", AddFolder, None),
        KeyBinding::new("cmd-s", SaveDraft, None),
        KeyBinding::new("cmd-shift-s", SaveDraftAs, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-shift-w", CloseWindow, None),
        KeyBinding::new("ctrl-tab", ShowNextTab, None),
        KeyBinding::new("ctrl-shift-tab", ShowPreviousTab, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
        KeyBinding::new("cmd-h", HidePliny, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-\\", ShowOrHideSidebar, None),
        KeyBinding::new("f6", FocusBar, None),
        KeyBinding::new("cmd-+", LargerText, None),
        KeyBinding::new("cmd-=", LargerText, None),
        KeyBinding::new("cmd-shift-=", LargerText, None),
        KeyBinding::new("cmd--", SmallerText, None),
        KeyBinding::new("cmd-0", UsualTextSize, None),
    ]);
    // A Mac can report these keys as the characters that Shift makes of them.
    for keys in ["cmd-shift-]", "cmd-}"] {
        cx.bind_keys([KeyBinding::new(keys, ShowNextTab, None)]);
    }
    for keys in ["cmd-shift-[", "cmd-{"] {
        cx.bind_keys([KeyBinding::new(keys, ShowPreviousTab, None)]);
    }
    let numbered = [
        "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
    ];
    let numbered = numbered.into_iter().zip(1..);
    cx.bind_keys(numbered.map(|(keys, number)| KeyBinding::new(keys, ShowTab(number), None)));
}

pub(crate) fn menus(theme: Theme) -> Vec<Menu> {
    let run = |name: &'static str, command| MenuItem::action(name, RunCommand(command));
    let format = |name, format| run(name, Command::Format(format));
    let block = |name, format| run(name, Command::Block(format));
    let insert = |name, insertion| run(name, Command::Insert(insertion));
    let menu = |name: &'static str, items| Menu {
        name: name.into(),
        items,
        disabled: false,
    };
    let appearances = Appearance::ALL
        .map(|it| MenuItem::action(it.name(), SetAppearance(it)).checked(theme.appearance == it));
    let planets = Planet::ALL
        .map(|it| MenuItem::action(it.name(), SetPlanet(it)).checked(theme.planet == it));
    let is_terra = theme.planet == Planet::Terra;
    let sides = Side::ALL
        .map(|it| MenuItem::action(it.name(), SetSide(it)).checked(is_terra && theme.side == it));
    let planets = planets
        .into_iter()
        .chain([MenuItem::separator()])
        .chain(sides);
    vec![
        menu(
            "Pliny",
            vec![
                MenuItem::action("Hide Pliny", HidePliny),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                MenuItem::separator(),
                MenuItem::action("Quit Pliny", Quit),
            ],
        ),
        menu(
            "File",
            vec![
                MenuItem::action("New", NewDraft),
                MenuItem::action("Open…", OpenDraft),
                MenuItem::action("Add Folder…", AddFolder),
                MenuItem::separator(),
                MenuItem::action("Close Tab", CloseTab),
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::action("Save", SaveDraft),
                MenuItem::action("Save As…", SaveDraftAs),
                MenuItem::action("Rename…", RenameDraft),
            ],
        ),
        menu(
            "Edit",
            vec![
                run("Undo", Command::Undo),
                run("Redo", Command::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", Copy, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::action("Paste and Match Style", PasteAndMatchStyle),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::submenu(menu(
                    "Find",
                    vec![
                        MenuItem::action("Find…", ShowFind),
                        MenuItem::action("Find and Replace…", ShowFindAndReplace),
                        MenuItem::action("Find Next", FindNext),
                        MenuItem::action("Find Previous", FindPrevious),
                    ],
                )),
            ],
        ),
        menu(
            "Insert",
            toolbar::INSERTIONS
                .iter()
                .map(|(insertion, name)| insert(*name, *insertion))
                .collect(),
        ),
        menu(
            "Format",
            vec![
                format("Bold", Format::Bold),
                format("Italic", Format::Italic),
                format("Strikethrough", Format::Strikethrough),
                format("Code", Format::Code),
                MenuItem::separator(),
                MenuItem::action("Link…", ShowLink),
                MenuItem::action("Remove Link", RemoveLink),
                MenuItem::separator(),
                block("Paragraph", BlockFormat::Paragraph),
                block("Heading 1", BlockFormat::Heading(1)),
                block("Heading 2", BlockFormat::Heading(2)),
                block("Heading 3", BlockFormat::Heading(3)),
                block("Heading 4", BlockFormat::Heading(4)),
                block("Heading 5", BlockFormat::Heading(5)),
                block("Heading 6", BlockFormat::Heading(6)),
                MenuItem::separator(),
                block("Numbered List", BlockFormat::NumberedList),
                block("Bulleted List", BlockFormat::BulletedList),
                block("Task List", BlockFormat::TaskList),
                run("Check or Uncheck Task", Command::ToggleDone),
                block("Quote", BlockFormat::Quote),
            ],
        ),
        menu(
            "View",
            vec![
                MenuItem::action("Show or Hide Markdown Symbols", SwitchView),
                MenuItem::action("Show or Hide Sidebar", ShowOrHideSidebar),
                MenuItem::action("Enter or Leave Focus Mode", EnterOrLeaveFocusMode),
                MenuItem::separator(),
                MenuItem::action("Larger Text", LargerText),
                MenuItem::action("Smaller Text", SmallerText),
                MenuItem::action("Usual Text Size", UsualTextSize),
                MenuItem::action("Show View Options", ShowViewOptions),
                MenuItem::separator(),
                MenuItem::submenu(menu("Appearance", appearances.into())),
                MenuItem::submenu(menu("Planet", planets.collect())),
            ],
        ),
        // GPUI gives the menu with this name to the system, which lists the window in it.
        menu(
            "Window",
            vec![
                MenuItem::action("Minimize", MinimizeWindow),
                MenuItem::separator(),
                MenuItem::action("Show Next Tab", ShowNextTab),
                MenuItem::action("Show Previous Tab", ShowPreviousTab),
            ],
        ),
    ]
}
