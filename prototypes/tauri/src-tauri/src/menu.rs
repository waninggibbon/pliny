//! The menu bar.
//!
//! Tauri's default menu isn't safe for this app in three places:
//! - Undo and Redo go to WebKit's own undo stack, which knows nothing about CodeMirror's.
//! - Select All selects only the lines CodeMirror has drawn, about two screens of the draft.
//! - Quit ends the process without asking about unsaved changes.
//!
//! Those are our own items here. Cut, Copy and Paste stay native: WebKit turns them into the DOM
//! events that CodeMirror already handles.

use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem as Native, Submenu};
use tauri::{AppHandle, Manager};

use crate::{Editor, PageEvent, request_close};

pub fn build(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let item =
        |id: &str, text: &str, keys: &str| MenuItem::with_id(app, id, text, true, Some(keys));
    let name = app.package_info().name.clone();
    let line = || Native::separator(app);
    Menu::with_items(
        app,
        &[
            &Submenu::with_items(
                app,
                &name,
                true,
                &[
                    &Native::about(app, None, Some(AboutMetadata::default()))?,
                    &line()?,
                    &Native::services(app, None)?,
                    &line()?,
                    &Native::hide(app, None)?,
                    &Native::hide_others(app, None)?,
                    &Native::show_all(app, None)?,
                    &line()?,
                    &item("quit", &format!("Quit {name}"), "Cmd+Q")?,
                ],
            )?,
            &Submenu::with_items(
                app,
                "File",
                true,
                &[
                    &item("save", "Save", "CmdOrCtrl+S")?,
                    &line()?,
                    &Native::close_window(app, None)?,
                ],
            )?,
            // macOS adds dictation and the emoji picker to a menu with exactly this name.
            &Submenu::with_items(
                app,
                "Edit",
                true,
                &[
                    &item("undo", "Undo", "CmdOrCtrl+Z")?,
                    &item("redo", "Redo", "CmdOrCtrl+Shift+Z")?,
                    &line()?,
                    &Native::cut(app, None)?,
                    &Native::copy(app, None)?,
                    &Native::paste(app, None)?,
                    &item("select_all", "Select All", "CmdOrCtrl+A")?,
                ],
            )?,
            &Submenu::with_items(app, "View", true, &[&Native::fullscreen(app, None)?])?,
            &Submenu::with_items(
                app,
                "Window",
                true,
                &[&Native::minimize(app, None)?, &Native::maximize(app, None)?],
            )?,
        ],
    )
}

pub fn handle(app: &AppHandle, id: &str) {
    let event = match id {
        "undo" => PageEvent::Undo,
        "redo" => PageEvent::Redo,
        "select_all" => PageEvent::SelectAll,
        "save" => PageEvent::Save,
        "quit" => {
            if request_close(app) {
                app.exit(0);
            }
            return;
        }
        _ => return,
    };
    if let Some(editor) = app.try_state::<Editor>() {
        editor.tell_page(event);
    }
}
