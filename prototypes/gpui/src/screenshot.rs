//! `--screenshots`: saves pictures of the window in several states, for checking by eye. It uses
//! GPUI's own renderer, so it needs no screen recording permission and works with the screen locked.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use gpui::{AppContext as _, AsyncApp, WindowHandle};

use crate::desktop::{self, OpenError};
use crate::editor::{Editor, Notice};
use crate::view::EditorView;

pub fn run(source: &Path, folder: PathBuf) -> ExitCode {
    let source = source.to_owned();
    desktop::launch(async move |cx| {
        std::fs::create_dir_all(&folder)?;
        let window = desktop::open_window(&source, false, cx).await?;
        for (name, set_up) in SHOTS {
            window.update(cx, |view, _, cx| {
                let editor = &mut view.editor.borrow_mut();
                editor.lay_out_more(Duration::from_secs(5));
                set_up(editor);
                cx.notify();
            })?;
            shoot(window, &folder.join(format!("{name}.png")), cx)?;
        }
        cx.update(|cx| cx.quit());
        Ok(())
    });
    ExitCode::SUCCESS
}

type Shot = (&'static str, fn(&mut Editor));

const SHOTS: &[Shot] = &[
    ("1-top", |_| {}),
    ("2-cursor-in-heading", |e| {
        place(e, "How I came to be there", 5, 0)
    }),
    ("3-cursor-in-bold", |e| {
        place(e, "BROKEN THINGS WANTED", 5, 0)
    }),
    ("4-selection", |e| {
        place(e, "How I came to be there", 4, 700)
    }),
    ("5-comment", |e| {
        let range = e.attached_comments().next().map(|(_, _, range)| range);
        if let Some(range) = range {
            e.select(range.start, range.start);
            e.prepare(1200.0, 850.0);
            e.scroll_by(300.0);
        }
    }),
    ("6-composition", |e| {
        e.set_marked_text(None, "にほんご", Some(4..4))
    }),
    ("7-end", |e| {
        e.undo();
        e.select(e.text().len(), e.text().len());
    }),
    ("8-detached", |e| {
        let range = e.attached_comments().next().map(|(_, _, range)| range);
        if let Some(range) = range {
            e.select(range.start, range.end);
            e.insert("gone");
        }
        e.show(Notice::DiskChanged(pliny_proto_core::DiskState::Changed));
    }),
];

fn place(editor: &mut Editor, words: &str, from: usize, len: usize) {
    if let Some(at) = editor.text().find(words) {
        editor.select(at + from, at + from + len);
    }
    editor.prepare(1200.0, 850.0);
    let words = editor.first_rect(editor.selection());
    editor.scroll_by(words.y - 200.0);
}

fn shoot(
    window: WindowHandle<EditorView>,
    path: &Path,
    cx: &mut AsyncApp,
) -> Result<(), OpenError> {
    let image = cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.render_to_image()
    })??;
    image.save(path)?;
    Ok(())
}
