//! The iPhone app: copies the bundled draft into Documents, opens it and connects Apple's text
//! selection to it.

mod cursor_menu;
mod equality;
mod fonts;
pub mod native;
mod selftest;
mod tokenizer;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, AppContext as _, AsyncApp, WindowHandle, WindowOptions};

use crate::editor::{self, Editor};
use crate::layout::GpuiShaper;
use crate::phone::native::{EditCommand, Row, SystemText, TextArea};
use crate::view::EditorView;

const DRAFT: &str = "draft-10k.md";

type OpenError = Box<dyn std::error::Error>;

pub fn main() {
    native::start_log();
    gpui_platform::application().run(|cx: &mut App| {
        cx.spawn(async move |cx| {
            if let Err(error) = start(cx).await {
                eprintln!("{error}");
            }
        })
        .detach();
    });
}

/// Reads the launch arguments: `--self-test`, or `--find WORDS` to start at a passage.
async fn start(cx: &mut AsyncApp) -> Result<(), OpenError> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--self-test") => {
            // A fresh copy, so that it doesn't touch the draft in Documents.
            let folder = std::env::temp_dir().join("self-test");
            copy_draft(&bundled_drafts()?, &folder)?;
            selftest::run(&folder.join(DRAFT), cx).await
        }
        Some("--find") => {
            let words = args.next().ok_or("--find needs some words")?;
            let window = open_window(&install_draft()?, false, cx).await?;
            window.update(cx, |view, _, cx| {
                let mut editor = view.editor.borrow_mut();
                if let Some(at) = editor.text().find(&words) {
                    editor.select(at, at);
                }
                cx.notify();
            })?;
            Ok(())
        }
        _ => open_window(&install_draft()?, false, cx).await.map(|_| ()),
    }
}

fn bundled_drafts() -> io::Result<PathBuf> {
    let app = std::env::current_exe()?;
    let folder = app.parent().ok_or(io::ErrorKind::NotFound)?;
    Ok(folder.join("drafts"))
}

/// Copies the draft and its comments out of the app, which is read-only, unless an earlier launch
/// already did.
fn install_draft() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?;
    let documents = PathBuf::from(home).join("Documents");
    let draft = documents.join(DRAFT);
    if !draft.exists() {
        copy_draft(&bundled_drafts()?, &documents)?;
    }
    Ok(draft)
}

fn copy_draft(from: &Path, to: &Path) -> io::Result<()> {
    let comments = format!("{DRAFT}.comments.json");
    fs::create_dir_all(to.join(".pliny"))?;
    // Bundled without the dot, because code signing treats hidden folders differently. The draft
    // goes last, so that a copy cut short is tried again.
    fs::copy(
        from.join("comments").join(&comments),
        to.join(".pliny").join(&comments),
    )?;
    fs::copy(from.join(DRAFT), to.join(DRAFT))?;
    Ok(())
}

async fn open_window(
    path: &Path,
    testing: bool,
    cx: &mut AsyncApp,
) -> Result<WindowHandle<EditorView>, OpenError> {
    let (document, comments) = editor::read(path)?;
    let opening = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), move |window, cx| {
            let shaper = Box::new(GpuiShaper(window.text_system().clone()));
            let editor = Editor::new(document, comments, shaper);
            cx.new(|cx| {
                let mut view = EditorView::new(editor, window, cx);
                view.drawn = testing.then(Vec::new);
                view
            })
        })
    });
    let window = opening.await?;
    let area = Area {
        window,
        cx: cx.clone(),
    };
    window.update(cx, |view, window, _| {
        view.system_text = SystemText::attach(window, Rc::new(area)).map(Rc::new);
        if view.system_text.is_none() {
            eprintln!("GPUI's text input view was not found, so touch selection is off");
        }
    })?;
    Ok(window)
}

/// Passes what UIKit wants on to the editor.
struct Area {
    window: WindowHandle<EditorView>,
    cx: AsyncApp,
}

impl TextArea for Area {
    fn is_text(&self, x: f32, y: f32) -> bool {
        let hit = self
            .window
            .update(&mut self.cx.clone(), |view, _, _| view.is_over_text(x, y));
        hit.unwrap_or(false)
    }

    fn will_touch(&self, x: f32, y: f32) {
        self.window
            .update(&mut self.cx.clone(), |view, window, cx| {
                view.take_keyboard(x, y, window, cx);
            })
            .ok();
    }

    fn row_beside(&self, offset: usize, before: bool) -> Option<Row> {
        let row = self.window.update(&mut self.cx.clone(), |view, _, _| {
            view.row_beside(offset, before)
        });
        row.ok().flatten()
    }

    fn handle_dragged(&self, finger: Option<(f32, f32)>) {
        self.window
            .update(&mut self.cx.clone(), |view, _, cx| {
                view.handle_dragged(finger, cx);
            })
            .ok();
    }

    fn later(&self, delay: Duration, run: Box<dyn FnOnce()>) {
        self.cx
            .spawn(async move |cx| {
                cx.background_executor().timer(delay).await;
                run();
            })
            .detach();
    }

    fn run(&self, command: EditCommand) {
        self.window
            .update(&mut self.cx.clone(), |view, window, cx| {
                view.edit_menu(command, window, cx);
            })
            .ok();
    }
}
