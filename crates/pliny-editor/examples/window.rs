#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

//! Opens the sample draft, or one for trying things out with `practice` as an argument.
//! `faded` shows the markdown symbols, which are hidden without it. Nothing is saved.

use anyhow::anyhow;
use gpui::{
    App, AppContext as _, Focusable as _, KeyBinding, QuitMode, Task, WindowHandle, WindowOptions,
};
use pliny_doc::{Command, Document, ViewMode};
use pliny_editor::{Editor, Problem, RunCommand, Tokens};
use pliny_theme::{Reading, Shade, Theme};

#[path = "../sample/sample.rs"]
mod sample;

const PRACTICE: &str = include_str!("../sample/practice.md");

#[derive(Clone, Copy)]
struct Choices {
    draft: &'static str,
    mode: ViewMode,
}

fn open_window(choices: Choices, cx: &mut App) -> Task<anyhow::Result<WindowHandle<Editor>>> {
    let Choices { draft, mode } = choices;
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
        let editor = cx.new(|cx| {
            let document = Document::new([draft]);
            let mut editor = Editor::new(
                document,
                mode,
                Tokens::new(Theme::default().colors(Shade::Light), Reading::default()),
                pictures,
                cx,
            );
            if draft == sample::DRAFT {
                editor.set_passages(sample::passages(), cx);
            }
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

fn choices(arguments: impl Iterator<Item = String>) -> anyhow::Result<Choices> {
    let mut choices = Choices {
        draft: sample::DRAFT,
        mode: ViewMode::Hidden,
    };
    for argument in arguments {
        match argument.as_str() {
            "practice" => choices.draft = PRACTICE,
            "faded" => choices.mode = ViewMode::Faded,
            _ => return Err(anyhow!("{argument} isn't practice or faded")),
        }
    }
    Ok(choices)
}

fn main() -> anyhow::Result<()> {
    let choices = choices(std::env::args().skip(1))?;
    #[cfg(target_os = "macos")]
    sample::register_fonts()?;
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let opening = open_window(choices, cx);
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
        for (arguments, mode, draft) in [
            ("", ViewMode::Hidden, sample::DRAFT),
            ("practice", ViewMode::Hidden, PRACTICE),
            ("practice faded", ViewMode::Faded, PRACTICE),
        ] {
            let choices = choices(arguments.split_whitespace().map(str::to_owned)).unwrap();
            let window = cx.update(|cx| open_window(choices, cx)).await.unwrap();
            window
                .update(cx, |editor, _, _| {
                    assert_eq!(editor.document().section_text(0).unwrap(), draft);
                    assert_eq!(editor.viewpoint().mode(), mode);
                })
                .unwrap();
        }
        assert!(choices(["other".to_owned()].into_iter()).is_err());
    }
}
