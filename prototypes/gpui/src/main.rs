//! Pliny's editor prototype on GPUI. See `README.md`.

mod a11y;
mod editor;
mod layout;
mod markdown;
mod movement;
mod native;
#[cfg(feature = "capture")]
mod screenshot;
mod selftest;
mod undo;
mod view;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, KeyBinding, Menu, MenuItem, OsAction,
    PathPromptOptions, QuitMode, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, px, size,
};

use crate::editor::Editor;
use crate::layout::GpuiShaper;
use crate::view::EditorView;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["--startup", path] => return selftest::startup(Path::new(path)),
        ["--repeat", check, count, path] => {
            let Ok(count) = count.parse() else {
                eprintln!("{count} is not a number");
                return ExitCode::from(2);
            };
            return selftest::repeat(check, count, Path::new(path));
        }
        ["--self-test", path] => return selftest::run(Path::new(path)),
        #[cfg(feature = "capture")]
        ["--screenshots", path, folder] => {
            return screenshot::run(Path::new(path), PathBuf::from(folder));
        }
        [] => run(None),
        [path] if !path.starts_with('-') => run(Some(PathBuf::from(path))),
        _ => {
            eprintln!("usage: pliny-gpui [--self-test] [FILE.md]");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn run(path: Option<PathBuf>) {
    launch(async move |cx| {
        let path = match path {
            Some(path) => path,
            None => ask_for_file(cx).await.ok_or("no file chosen")?,
        };
        open_window(&path, false, cx).await?;
        Ok(())
    });
}

/// Starts GPUI and runs `start`. If that fails, prints why and quits.
fn launch(start: impl AsyncFnOnce(&mut AsyncApp) -> Result<(), OpenError> + 'static) {
    gpui_platform::application().run(move |cx: &mut App| {
        set_up(cx);
        cx.spawn(async move |cx| {
            if let Err(error) = start(cx).await {
                eprintln!("{error}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

fn set_up(cx: &mut App) {
    cx.set_quit_mode(QuitMode::LastWindowClosed);
    cx.bind_keys(view::key_bindings());
    cx.bind_keys([KeyBinding::new("cmd-q", view::Quit, None)]);
    // macOS then asks `native::ask_before_quitting`.
    cx.on_action(|_: &view::Quit, cx| cx.quit());
    cx.set_menus([
        Menu::new("Pliny").items([MenuItem::action("Quit Pliny", view::Quit)]),
        Menu::new("File").items([
            MenuItem::action("Save", view::Save),
            MenuItem::action("Close", view::CloseWindow),
        ]),
        // AppKit adds dictation and the character palette to a menu called Edit.
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", view::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", view::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", view::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", view::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", view::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", view::SelectAll, OsAction::SelectAll),
        ]),
    ]);
}

async fn ask_for_file(cx: &mut AsyncApp) -> Option<PathBuf> {
    let answer = cx.update(|cx| {
        cx.activate(true);
        cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        })
    });
    match answer.await {
        Ok(Ok(Some(paths))) => paths.into_iter().next(),
        _ => None,
    }
}

type OpenError = Box<dyn std::error::Error>;

async fn open_window(
    path: &Path,
    testing: bool,
    cx: &mut AsyncApp,
) -> Result<WindowHandle<EditorView>, OpenError> {
    let (document, comments) = editor::read(path)?;
    let opening = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(1200.0), px(850.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(360.0), px(240.0))),
            titlebar: Some(TitlebarOptions::default()),
            ..WindowOptions::default()
        };
        // GPUI slows down windows that aren't in front, which would spoil the timings if someone
        // clicks another app during a test.
        let options = if testing {
            WindowOptions {
                inactive_frame_interval: None,
                ..options
            }
        } else {
            options
        };
        cx.open_window(options, move |window, cx| {
            let shaper = Box::new(GpuiShaper(window.text_system().clone()));
            let editor = Editor::new(document, comments, shaper);
            let view = cx.new(|cx| {
                let mut view = EditorView::new(editor, window, cx);
                view.drawn = testing.then(Vec::new);
                view
            });
            native::fix_accessibility_focus(window);
            window.on_window_should_close(cx, {
                let view = view.clone();
                move |window, cx| view.update(cx, |view, cx| view.may_close(false, window, cx))
            });
            view
        })
    });
    let window = opening.await?;
    let quitting = cx.clone();
    native::ask_before_quitting(move || {
        let ask = |view: &mut EditorView, window: &mut Window, cx: &mut Context<EditorView>| {
            view.may_close(true, window, cx)
        };
        // There is nothing to ask once the window has closed.
        window.update(&mut quitting.clone(), ask).unwrap_or(true)
    });
    cx.update(|cx| cx.activate(true));
    Ok(window)
}
