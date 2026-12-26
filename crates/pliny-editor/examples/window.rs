#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

//! Opens the sample draft. `editor-host` as an argument lays it out with GPUI Kit's `editor_host`,
//! and `faded` shows the markdown symbols. Without them, it uses Pliny's own layout and hides the
//! symbols.

use anyhow::anyhow;
use gpui::{
    App, AppContext as _, Focusable as _, KeyBinding, QuitMode, Task, WindowHandle, WindowOptions,
};
use pliny_doc::{Command, Document, ViewMode};
use pliny_editor::{Editor, LayoutKind, Problem, RunCommand, Tokens};

#[path = "../sample/sample.rs"]
mod sample;

fn open_window(
    layout: LayoutKind,
    mode: ViewMode,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Editor>>> {
    let pictures = match sample::pictures(cx) {
        Ok(pictures) => pictures,
        Err(error) => return Task::ready(Err(error)),
    };
    pliny_editor::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("cmd-1", RunCommand(Command::View(ViewMode::Hidden)), None),
        KeyBinding::new("cmd-2", RunCommand(Command::View(ViewMode::Faded)), None),
    ]);
    cx.open_window(WindowOptions::default(), move |window, cx| {
        window.set_window_title(&format!("{layout:?}"));
        let editor = cx.new(|cx| {
            let document = Document::new([sample::DRAFT]);
            let mut editor = Editor::new(document, mode, layout, Tokens::light(), pictures, cx);
            editor.set_passages(sample::passages(), cx);
            editor
        });
        window
            .subscribe(&editor, cx, |_, problem: &Problem, window, _| {
                window.set_window_title(&problem.to_string());
            })
            .detach();
        window.focus(&editor.focus_handle(cx), cx);
        editor
    })
}

fn choices() -> anyhow::Result<(LayoutKind, ViewMode)> {
    let mut layout = LayoutKind::Own;
    let mut mode = ViewMode::Hidden;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "editor-host" => layout = LayoutKind::EditorHost,
            "faded" => mode = ViewMode::Faded,
            _ => return Err(anyhow!("{argument} isn't editor-host or faded")),
        }
    }
    Ok((layout, mode))
}

fn main() -> anyhow::Result<()> {
    let (layout, mode) = choices()?;
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let opening = open_window(layout, mode, cx);
            cx.spawn(async move |cx| match opening.await {
                Ok(_) => cx.update(|cx| cx.activate(true)),
                Err(error) => {
                    eprintln!("The example couldn't open its window: {error:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    async fn opens_the_example_window(cx: &mut TestAppContext) {
        for layout in LayoutKind::ALL {
            let window = cx
                .update(|cx| open_window(layout, ViewMode::Hidden, cx))
                .await
                .unwrap();

            assert!(cx.windows().contains(&window.into()));
        }
    }
}
