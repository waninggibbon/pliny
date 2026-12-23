//! What the page can call. `capabilities/editor.json` lists the ones it may.
//!
//! The commands that read or write files are `(async)`, which in Tauri means "not on the main
//! thread", so a slow disk can't freeze typing. The page waits for each call before the next.

use std::sync::atomic::Ordering;

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State, WebviewWindow, Wry};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogResult};

use crate::session::{CommentView, DocumentView, SaveReply, Step};
use crate::{Editor, PageEvent, lock};

pub fn register(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    #[cfg(target_os = "macos")]
    use crate::selftest;
    builder.invoke_handler(tauri::generate_handler![
        connect,
        sync,
        save,
        overwrite,
        reload,
        set_edited,
        ask_about_changes,
        close,
        #[cfg(target_os = "macos")]
        selftest::selftest_start,
        #[cfg(target_os = "macos")]
        selftest::selftest_progress,
        #[cfg(target_os = "macos")]
        selftest::selftest_front,
        #[cfg(target_os = "macos")]
        selftest::selftest_input,
        #[cfg(target_os = "macos")]
        selftest::selftest_switch,
        #[cfg(target_os = "macos")]
        selftest::selftest_disk,
        #[cfg(target_os = "macos")]
        selftest::selftest_write_outside,
        #[cfg(target_os = "macos")]
        selftest::selftest_caret,
        #[cfg(target_os = "macos")]
        selftest::selftest_snapshot,
        #[cfg(target_os = "macos")]
        selftest::selftest_probe,
        #[cfg(target_os = "macos")]
        selftest::selftest_finish,
    ])
}

type Reply<T> = Result<T, String>;

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[derive(Serialize)]
pub struct Welcome {
    document: DocumentView,
    self_test: bool,
}

/// The page's first call. Later events reach it through `page`.
#[tauri::command(async)]
fn connect(editor: State<'_, Editor>, page: Channel<PageEvent>) -> Reply<Welcome> {
    *lock(&editor.page) = Some(page);
    Ok(Welcome {
        document: editor.session().view().map_err(text)?,
        self_test: editor.self_test,
    })
}

#[tauri::command(async)]
fn sync(editor: State<'_, Editor>, steps: Vec<Step>) -> Reply<Vec<CommentView>> {
    editor.session().sync(&steps).map_err(text)
}

#[tauri::command(async)]
fn save(editor: State<'_, Editor>, content: &str) -> Reply<SaveReply> {
    editor.session().save(content).map_err(text)
}

#[tauri::command(async)]
fn overwrite(editor: State<'_, Editor>, content: &str) -> Reply<SaveReply> {
    editor.session().overwrite(content).map_err(text)
}

#[tauri::command(async)]
fn reload(editor: State<'_, Editor>) -> Reply<DocumentView> {
    editor.session().reload().map_err(text)
}

#[tauri::command]
fn set_edited(window: WebviewWindow, editor: State<'_, Editor>, edited: bool) -> Reply<()> {
    let name = &editor.name;
    let title = if edited {
        format!("{name} — Edited")
    } else {
        name.clone()
    };
    #[cfg(target_os = "macos")]
    crate::mac::set_document_edited(&window, edited);
    window.set_title(&title).map_err(text)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Save,
    Discard,
    Cancel,
}

#[tauri::command(async)]
fn ask_about_changes(window: WebviewWindow, editor: State<'_, Editor>) -> Answer {
    const SAVE: &str = "Save";
    const DISCARD: &str = "Don't Save";
    let question = format!("Save the changes to {}?", editor.name);
    let buttons =
        MessageDialogButtons::YesNoCancelCustom(SAVE.into(), DISCARD.into(), "Cancel".into());
    let answer = window
        .dialog()
        .message("Your changes will be lost if you don't save them.")
        .title(question)
        .buttons(buttons)
        .parent(&window)
        .blocking_show_with_result();
    match answer {
        MessageDialogResult::Custom(label) if label == SAVE => Answer::Save,
        MessageDialogResult::Custom(label) if label == DISCARD => Answer::Discard,
        _ => Answer::Cancel,
    }
}

/// Closes for real. This is a one-window app, so it quits too.
#[tauri::command]
fn close(app: AppHandle, editor: State<'_, Editor>) {
    editor.may_close.store(true, Ordering::Relaxed);
    app.exit(0);
}
