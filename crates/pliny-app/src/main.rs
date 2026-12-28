#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let folders = pliny_app::Folders::of_this_account()?;
    gpui_platform::application().run(|cx| pliny_app::launch(folders, cx));
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    empty_window::run();
}

#[cfg(not(target_os = "macos"))]
mod empty_window {
    use gpui::{App, AppContext as _, EmptyView, Task, WindowHandle, WindowOptions};
    use pliny_core as _;
    use pliny_editor as _;

    fn open_window(cx: &mut App) -> Task<anyhow::Result<WindowHandle<EmptyView>>> {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView))
    }

    pub fn run() {
        gpui_platform::application().run(|cx| {
            let opening = open_window(cx);
            cx.spawn(async move |cx| match opening.await {
                Ok(_) => cx.update(|cx| cx.activate(true)),
                Err(error) => {
                    eprintln!("Pliny couldn't open its window: {error:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use gpui::TestAppContext;

        #[gpui::test]
        async fn opens_an_empty_window(cx: &mut TestAppContext) {
            let window = cx.update(open_window).await.unwrap();

            assert_eq!(cx.windows(), [window.into()]);
        }
    }
}
