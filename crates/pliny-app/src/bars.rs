use gpui::{
    App, ClickEvent, Context, FocusHandle, Hsla, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Pixels, Role, SharedString, Size, StatefulInteractiveElement as _,
    Styled as _, Window, actions, div, px, rgb, size,
};

use crate::draft_window::DraftWindow;

const KEY_CONTEXT: &str = "ConflictBar";

actions!(conflict_bar, [NextButton, PreviousButton, LeaveBar]);

/// Every color, font and size around the page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowTokens {
    pub surface: Hsla,
    pub control: Hsla,
    pub text: Hsla,
    pub quiet_text: Hsla,
    pub line: Hsla,
    pub control_line: Hsla,
    pub focus_line: Hsla,

    pub font: SharedString,
    pub text_size: Pixels,

    pub window_size: Size<Pixels>,
    pub smallest_window: Size<Pixels>,
    pub bar_padding: Pixels,
    pub side_padding: Pixels,
    pub gap: Pixels,
    pub button_height: Pixels,
    pub button_padding: Pixels,
    pub corner: Pixels,
    pub line_width: Pixels,
}

impl WindowTokens {
    pub fn light() -> Self {
        Self {
            surface: rgb(0xf5f5f5).into(),
            control: rgb(0xffffff).into(),
            text: rgb(0x1a1a1a).into(),
            quiet_text: rgb(0x525252).into(),
            line: rgb(0xe4e4e4).into(),
            control_line: rgb(0x8a8a8a).into(),
            focus_line: rgb(0x992f66).into(),
            font: ".SystemUIFont".into(),
            text_size: px(13.),
            window_size: size(px(820.), px(900.)),
            smallest_window: size(px(420.), px(320.)),
            bar_padding: px(6.),
            side_padding: px(14.),
            gap: px(8.),
            button_height: px(26.),
            button_padding: px(12.),
            corner: px(5.),
            line_width: px(1.),
        }
    }
}

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NextButton, Some(KEY_CONTEXT)),
        KeyBinding::new("right", NextButton, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousButton, Some(KEY_CONTEXT)),
        KeyBinding::new("left", PreviousButton, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", LeaveBar, Some(KEY_CONTEXT)),
    ]);
}

/// The line at the bottom: whether the draft is saved, and the last problem.
pub(crate) fn status_line(
    state: &'static str,
    problem: Option<SharedString>,
    tokens: &WindowTokens,
) -> impl IntoElement {
    let words = |id: &'static str, words: SharedString| {
        div()
            .id(id)
            .role(Role::Status)
            .aria_label(words.clone())
            .child(words)
    };
    let problem = problem.map(|problem| {
        words("problem", problem)
            .flex_1()
            .min_w_0()
            .text_right()
            .text_color(tokens.text)
    });
    div()
        .flex()
        .flex_none()
        .gap(tokens.gap)
        .px(tokens.side_padding)
        .py(tokens.bar_padding)
        .bg(tokens.surface)
        .border_t(tokens.line_width)
        .border_color(tokens.line)
        .font_family(tokens.font.clone())
        .text_size(tokens.text_size)
        .child(
            words("saved state", state.into())
                .flex_none()
                .text_color(tokens.quiet_text),
        )
        .children(problem)
}

type OnClick = fn(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>);

/// Asks which text to keep. The first button has the given focus.
pub(crate) fn conflict_bar(
    can_use_theirs: bool,
    first: &FocusHandle,
    tokens: &WindowTokens,
    cx: &mut Context<DraftWindow>,
) -> impl IntoElement {
    let message = "Another app changed this file too";
    let buttons: [(&'static str, OnClick, bool); 3] = [
        ("Keep mine", DraftWindow::keep_mine, true),
        ("Use theirs", DraftWindow::keep_theirs, can_use_theirs),
        (
            "Save mine as another file",
            DraftWindow::save_as_another,
            true,
        ),
    ];
    let buttons = buttons
        .into_iter()
        .filter(|(_, _, is_shown)| *is_shown)
        .enumerate()
        .map(|(index, (label, on_click, _))| {
            let on_click = cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_editor(window, cx);
                on_click(this, window, cx);
            });
            let button = div()
                .id(label)
                .role(Role::Button)
                .aria_label(label)
                .flex()
                .flex_none()
                .items_center()
                .h(tokens.button_height)
                .px(tokens.button_padding)
                .rounded(tokens.corner)
                .bg(tokens.control)
                .border(tokens.line_width)
                .border_color(tokens.control_line)
                .focus(|style| style.border_color(tokens.focus_line))
                .on_click(on_click)
                .child(label);
            if index == 0 {
                button.track_focus(first)
            } else {
                button.tab_index(0)
            }
        })
        .collect::<Vec<_>>();
    div()
        .id("conflict")
        .role(Role::Group)
        .aria_label(message)
        .key_context(KEY_CONTEXT)
        .on_action(|_: &NextButton, window, cx| window.focus_next(cx))
        .on_action(|_: &PreviousButton, window, cx| window.focus_prev(cx))
        .on_action(cx.listener(|this, _: &LeaveBar, window, cx| this.focus_editor(window, cx)))
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(tokens.gap)
        .px(tokens.side_padding)
        .py(tokens.bar_padding)
        .bg(tokens.surface)
        .border_b(tokens.line_width)
        .border_color(tokens.line)
        .font_family(tokens.font.clone())
        .text_size(tokens.text_size)
        .text_color(tokens.text)
        .child(
            div()
                .id("conflict message")
                .role(Role::Alert)
                .aria_label(message)
                .child(message),
        )
        .children(buttons)
}
