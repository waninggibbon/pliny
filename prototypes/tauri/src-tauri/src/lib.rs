//! The Tauri version of the Pliny editor prototype.
//!
//! CodeMirror in the web view does the editing. This side opens and saves files through the shared
//! core, owns the window, menu and dialogs, and fixes a few WebKit defaults.

mod commands;
#[cfg(target_os = "macos")]
mod mac;
mod menu;
#[cfg(target_os = "macos")]
mod selftest;
mod session;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::utils::config::Color;
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use session::Session;

const WINDOW: &str = "main";
const PAGE: Color = Color(0xfb, 0xfa, 0xf7, 0xff);

/// WKWebView leaves `Version/` out of its user agent. CodeMirror reads the Safari version from it
/// to decide which WebKit bugs to work around, so we send what Safari sends.
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
    AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15";

/// Something the page should do.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum PageEvent {
    Undo,
    Redo,
    SelectAll,
    Save,
    /// The window wants to close. The page answers with `ask_about_changes` or `close`.
    CloseRequested,
    ChangedOnDisk,
}

struct Editor {
    /// The file's name. Kept outside the lock so that a slow save can't hold up the title bar.
    name: String,
    session: Mutex<Session>,
    /// How to reach the page. `None` until it has loaded.
    page: Mutex<Option<Channel<PageEvent>>>,
    /// The writer has settled what to do with unsaved changes, so closing can go ahead.
    may_close: AtomicBool,
    self_test: bool,
}

impl Editor {
    fn session(&self) -> MutexGuard<'_, Session> {
        lock(&self.session)
    }

    /// Returns false if the page isn't there to hear it.
    fn tell_page(&self, event: PageEvent) -> bool {
        let page = lock(&self.page);
        page.as_ref().is_some_and(|page| page.send(event).is_ok())
    }
}

/// A panic in one command shouldn't stop the writer from saving in the next.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn run() {
    let mut self_test = false;
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--self-test" {
            self_test = true;
        } else {
            path = Some(PathBuf::from(arg));
        }
    }
    if self_test && path.is_none() {
        eprintln!("usage: pliny-tauri --self-test path/to/file.md");
        std::process::exit(2);
    }

    #[cfg(target_os = "macos")]
    mac::register_defaults();

    let builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init());
    let app = commands::register(builder)
        .menu(menu::build)
        .on_menu_event(|app, event| menu::handle(app, event.id().as_ref()))
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                if !request_close(window.app_handle()) {
                    api.prevent_close();
                }
            }
            WindowEvent::Focused(true) => check_disk(window.app_handle()),
            _ => {}
        })
        .setup(move |app| {
            let app = app.handle().clone();
            #[cfg(target_os = "macos")]
            mac::ask_before_terminating(&app);
            match path {
                #[cfg(target_os = "macos")]
                Some(path) if self_test => {
                    let copy = selftest::prepare(&app, &path)?;
                    open_editor(&app, &copy, true);
                }
                Some(path) => open_editor(&app, &path, false),
                None => choose_file(app),
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("couldn't start Tauri");
    app.run(|_, _| {});
}

fn choose_file(app: AppHandle) {
    let dialog = app
        .dialog()
        .file()
        .add_filter("Markdown", &["md", "markdown", "txt"]);
    dialog.pick_file(move |file| match file.map(|f| f.into_path()) {
        Some(Ok(path)) => {
            let window = app.clone();
            let _ = app.run_on_main_thread(move || open_editor(&window, &path, false));
        }
        _ => app.exit(0),
    });
}

fn open_editor(app: &AppHandle, path: &Path, self_test: bool) {
    let result = Session::open(path)
        .map_err(|e| e.to_string())
        .and_then(|session| {
            build_window(app, session, self_test)
                .map_err(|e| format!("Couldn't open a window: {e}"))
        });
    if let Err(message) = result {
        eprintln!("pliny: {message}");
        if self_test {
            std::process::exit(1);
        }
        let app = app.clone();
        app.clone()
            .dialog()
            .message(message)
            .title("Pliny can't open this file")
            .kind(MessageDialogKind::Error)
            .show(move |_| app.exit(1));
    }
}

fn build_window(app: &AppHandle, session: Session, self_test: bool) -> tauri::Result<()> {
    let name = session.name();
    app.manage(Editor {
        name: name.clone(),
        session: Mutex::new(session),
        page: Mutex::new(None),
        may_close: AtomicBool::new(false),
        self_test,
    });
    let builder = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("index.html".into()))
        .title(name)
        .inner_size(1200.0, 850.0)
        .min_inner_size(720.0, 400.0)
        .background_color(PAGE)
        .user_agent(USER_AGENT)
        // Tauri's own file-drop handling would swallow dragging text around inside the editor.
        .disable_drag_drop_handler()
        .on_navigation(is_our_page)
        .on_new_window(|_, _| NewWindowResponse::Deny);
    #[cfg(target_os = "macos")]
    let builder = match objc2::MainThreadMarker::new() {
        Some(mtm) => builder.with_webview_configuration(mac::full_frame_rate(mtm)),
        None => builder,
    };
    let window = builder.build()?;
    #[cfg(target_os = "macos")]
    if self_test {
        window.with_webview(|webview| selftest::attach(&webview))?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
    Ok(())
}

/// Nothing may replace the editor: not a dropped file, not a link.
fn is_our_page(url: &Url) -> bool {
    url.scheme() == "tauri" || (url.scheme() == "http" && url.host_str() == Some("tauri.localhost"))
}

/// Every way of closing comes through here. Returns true if it can go ahead now. Otherwise the page
/// has been asked to sort out unsaved changes and will call `close` when it's ready.
fn request_close(app: &AppHandle) -> bool {
    let Some(editor) = app.try_state::<Editor>() else {
        return true;
    };
    editor.may_close.load(Ordering::Relaxed) || !editor.tell_page(PageEvent::CloseRequested)
}

fn check_disk(app: &AppHandle) {
    if let Some(editor) = app.try_state::<Editor>()
        && editor.session().changed_on_disk().unwrap_or(false)
    {
        editor.tell_page(PageEvent::ChangedOnDisk);
    }
}
