use gpui::{
    App, ClickEvent, Context, FocusHandle, Hsla, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Pixels, Role, SharedString, Size, StatefulInteractiveElement as _,
    Styled as _, Window, actions, div, px, rgb, size,
};
use pliny_core::Theirs;
use pliny_theme::{
    Color, Colors,
    tokens::{fonts, window},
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
    pub fn new(colors: Colors) -> Self {
        let Colors { greys, planet } = colors;
        let color = |Color(color)| rgb(color).into();
        let area = |(width, height)| size(px(width), px(height));
        Self {
            surface: color(greys.panel),
            control: color(greys.control),
            text: color(greys.text),
            quiet_text: color(greys.secondary_text),
            line: color(greys.faint_line),
            control_line: color(greys.strong_line),
            focus_line: color(planet.text),
            font: fonts::INTERFACE.into(),
            text_size: px(window::TEXT_SIZE),
            window_size: area(window::SIZE),
            smallest_window: area(window::SMALLEST_SIZE),
            bar_padding: px(window::BAR_PADDING),
            side_padding: px(window::SIDE_PADDING),
            gap: px(window::GAP),
            button_height: px(window::BUTTON_HEIGHT),
            button_padding: px(window::BUTTON_PADDING),
            corner: px(window::CORNER),
            line_width: px(window::LINE_WIDTH),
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

/// The focus of each answer to a conflict.
pub(crate) struct ConflictButtons {
    pub keep_mine: FocusHandle,
    keep_theirs: FocusHandle,
    save_as_another: FocusHandle,
}

impl ConflictButtons {
    pub fn new(cx: &App) -> Self {
        let button = || cx.focus_handle().tab_stop(true);
        Self {
            keep_mine: button(),
            keep_theirs: button(),
            save_as_another: button(),
        }
    }

    /// Whether the focus is on a button that isn't there with this conflict, or without one.
    pub fn have_lost_focus(&self, conflict: Option<&Theirs>, window: &Window) -> bool {
        let is_theirs_focused = self.keep_theirs.is_focused(window);
        match conflict {
            None => {
                is_theirs_focused
                    || self.keep_mine.is_focused(window)
                    || self.save_as_another.is_focused(window)
            }
            Some(theirs) => is_theirs_focused && !can_use(theirs),
        }
    }
}

fn can_use(theirs: &Theirs) -> bool {
    *theirs != Theirs::NotText
}

/// Asks which text to keep.
pub(crate) fn conflict_bar(
    theirs: &Theirs,
    focus: &ConflictButtons,
    tokens: &WindowTokens,
    cx: &mut Context<DraftWindow>,
) -> impl IntoElement {
    let message = "Another app changed this file too";
    let buttons: [(&'static str, OnClick, &FocusHandle, bool); 3] = [
        ("Keep mine", DraftWindow::keep_mine, &focus.keep_mine, true),
        (
            "Use theirs",
            DraftWindow::keep_theirs,
            &focus.keep_theirs,
            can_use(theirs),
        ),
        (
            "Save mine as another file",
            DraftWindow::save_as_another,
            &focus.save_as_another,
            true,
        ),
    ];
    let buttons = buttons
        .into_iter()
        .filter(|(_, _, _, is_shown)| *is_shown)
        .map(|(label, on_click, focus, _)| {
            let on_click = cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_editor(window, cx);
                on_click(this, window, cx);
            });
            div()
                .id(label)
                .track_focus(focus)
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
                .child(label)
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
