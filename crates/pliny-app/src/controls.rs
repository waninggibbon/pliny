use gpui::{
    Action, AnyElement, AnyView, App, AppContext as _, Context, Deferred, Div, ElementId,
    FocusHandle, InteractiveElement as _, IntoElement, KeyContext, MouseButton, MouseDownEvent,
    ParentElement as _, Render, Role, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Svg, Window, accesskit::Toggled, anchored, deferred, div,
    prelude::FluentBuilder as _, svg,
};

use crate::bars::WindowTokens;

/// What's in front of the selection bar.
pub(crate) const MENU_PRIORITY: usize = 2;
/// In front of a sidebar that lies over the text, because one of these belongs to its planet.
pub(crate) const OPTIONS_PRIORITY: usize = MENU_PRIORITY + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Icon {
    Bold,
    Italic,
    Strikethrough,
    BulletedList,
    NumberedList,
    Undo,
    Redo,
    ChevronDown,
    ChevronUp,
    Check,
    Close,
    Warning,
    ChevronRight,
    Sidebar,
    Plus,
    Focus,
    View,
    Link,
    TaskList,
}

impl Icon {
    fn source(self) -> &'static [u8] {
        match self {
            Self::Bold => include_bytes!("../icons/bold.svg"),
            Self::Italic => include_bytes!("../icons/italic.svg"),
            Self::Strikethrough => include_bytes!("../icons/strikethrough.svg"),
            Self::BulletedList => include_bytes!("../icons/bulleted_list.svg"),
            Self::NumberedList => include_bytes!("../icons/numbered_list.svg"),
            Self::Undo => include_bytes!("../icons/undo.svg"),
            Self::Redo => include_bytes!("../icons/redo.svg"),
            Self::ChevronDown => include_bytes!("../icons/chevron_down.svg"),
            Self::ChevronUp => include_bytes!("../icons/chevron_up.svg"),
            Self::Check => include_bytes!("../icons/check.svg"),
            Self::Close => include_bytes!("../icons/close.svg"),
            Self::Warning => include_bytes!("../icons/warning.svg"),
            Self::ChevronRight => include_bytes!("../icons/chevron_right.svg"),
            Self::Sidebar => include_bytes!("../icons/sidebar.svg"),
            Self::Focus => include_bytes!("../icons/focus.svg"),
            Self::View => include_bytes!("../icons/view.svg"),
            Self::Plus => include_bytes!("../icons/plus.svg"),
            Self::Link => include_bytes!("../icons/link.svg"),
            Self::TaskList => include_bytes!("../icons/task_list.svg"),
        }
    }

    /// The icon in the color of quiet text, unless it gets another one.
    pub fn draw(self, tokens: &WindowTokens) -> Svg {
        svg()
            .data(self.source())
            .flex_none()
            .size(tokens.icon_size)
            .text_color(tokens.quiet_text)
    }
}

/// Lets a click reach a control without taking the focus from the text, and without moving the
/// window or the cursor.
pub(crate) fn keep_focus(_: &MouseDownEvent, window: &mut Window, cx: &mut App) {
    window.prevent_default();
    cx.stop_propagation();
}

/// The shortcut that does something while the text has the focus, as the Mac's menus write it.
pub(crate) fn shortcut(action: &dyn Action, window: &Window, cx: &App) -> Option<SharedString> {
    shortcut_in(pliny_editor::KEY_CONTEXT, action, window, cx)
}

/// The shortcut that does something while a control with this key context has the focus.
pub(crate) fn shortcut_in(
    context: &str,
    action: &dyn Action,
    window: &Window,
    cx: &App,
) -> Option<SharedString> {
    let context = KeyContext::parse(context).ok()?;
    let bindings = window.bindings_for_action_in_context(action, context);
    let keystroke = bindings.first()?.keystrokes().first()?;
    Some(keystroke.display(cx.platform_info().os).to_string().into())
}

/// A square button with an icon.
pub(crate) struct IconButton {
    pub id: ElementId,
    pub icon: Icon,
    pub name: &'static str,
    pub shortcut: Option<SharedString>,
    /// Only for a button that turns something on and off.
    pub is_on: Option<bool>,
    /// Whether there's nothing it can do now.
    pub is_dimmed: bool,
}

impl IconButton {
    /// The caller adds what a click does, unless the button is dimmed.
    pub fn draw(self, tokens: &WindowTokens) -> Stateful<Div> {
        let is_on = self.is_on == Some(true);
        let color = if is_on {
            tokens.text
        } else {
            tokens.quiet_text
        };
        control(self.id, tokens)
            .role(Role::Button)
            .aria_label(self.name)
            .when_some(self.is_on, |button, is_on| {
                button.aria_toggled(if is_on { Toggled::True } else { Toggled::False })
            })
            .when_some(self.shortcut.clone(), |button, shortcut| {
                button.aria_keyshortcuts(shortcut)
            })
            .justify_center()
            .size(tokens.tool_size)
            .when(is_on, |button| button.bg(tokens.on))
            .map(|button| {
                if self.is_dimmed {
                    button
                        .aria_description("Unavailable")
                        .opacity(tokens.dimmed_opacity)
                } else {
                    with_pointer(button, tokens)
                }
            })
            .tooltip(tooltip(self.name.into(), self.shortcut, tokens))
            .child(self.icon.draw(tokens).text_color(color))
    }
}

/// What every button in a row of tools has.
pub(crate) fn control(id: impl Into<ElementId>, tokens: &WindowTokens) -> Stateful<Div> {
    div()
        .id(id)
        .on_mouse_down(MouseButton::Left, keep_focus)
        .flex()
        .flex_none()
        .items_center()
        .rounded(tokens.tool_corner)
        .border(tokens.line_width)
        .border_color(tokens.clear)
}

/// Shows where the mouse is.
pub(crate) fn with_pointer(control: Stateful<Div>, tokens: &WindowTokens) -> Stateful<Div> {
    control
        .hover(|style| style.bg(tokens.hovered))
        .active(|style| style.bg(tokens.pressed))
}

pub(crate) fn with_focus(
    control: Stateful<Div>,
    focus: &FocusHandle,
    tokens: &WindowTokens,
) -> Stateful<Div> {
    control
        .track_focus(focus)
        .focus(|style| style.border_color(tokens.focus_line))
}

pub(crate) fn separator(tokens: &WindowTokens) -> Div {
    div()
        .flex_none()
        .w(tokens.line_width)
        .h(tokens.separator_height)
        .mx(tokens.separator_margin)
        .bg(tokens.separator_line)
}

/// The surface of a menu, or of anything else that floats over the window.
pub(crate) fn floating(id: impl Into<ElementId>, tokens: &WindowTokens) -> Stateful<Div> {
    div()
        .id(id)
        .on_mouse_down(MouseButton::Left, keep_focus)
        .cursor_default()
        .rounded(tokens.floating_corner)
        .border(tokens.line_width)
        .border_color(tokens.separator_line)
        .bg(tokens.control)
        .shadow(tokens.shadows.clone())
        .font_family(tokens.font.clone())
        .text_size(tokens.text_size)
        .text_color(tokens.text)
}

/// Puts a menu under the control it belongs to, as a child of an element around only that. A click
/// anywhere else goes to `backdrop` alone.
pub(crate) fn below(menu: Stateful<Div>, tokens: &WindowTokens) -> Div {
    let menu = anchored()
        .snap_to_window_with_margin(tokens.floating_margin)
        .child(menu.occlude());
    div()
        .absolute()
        .top_full()
        .left_0()
        .child(deferred(menu).with_priority(MENU_PRIORITY))
}

/// Covers the window behind something that's open.
pub(crate) fn backdrop(
    priority: usize,
    close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Deferred {
    let backdrop = div()
        .id("backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            keep_focus(event, window, cx);
            close(event, window, cx);
        });
    deferred(backdrop).with_priority(priority)
}

/// One choice in a menu.
pub(crate) struct MenuRow {
    pub label: SharedString,
    /// Whether it's the one chosen, in a menu that has a chosen one.
    pub is_chosen: Option<bool>,
    /// Whether Enter would choose it.
    pub is_highlighted: bool,
    pub shortcut: Option<SharedString>,
    pub content: AnyElement,
}

impl MenuRow {
    pub fn draw(self, id: impl Into<ElementId>, tokens: &WindowTokens) -> Stateful<Div> {
        let is_chosen = self.is_chosen;
        div()
            .id(id)
            .aria_label(self.label)
            .map(|row| match is_chosen {
                Some(is_chosen) => row.role(Role::MenuItemRadio).aria_toggled(if is_chosen {
                    Toggled::True
                } else {
                    Toggled::False
                }),
                None => row.role(Role::MenuItem),
            })
            .when(self.is_highlighted, |row| {
                row.aria_active_descendant().bg(tokens.hovered)
            })
            .when_some(self.shortcut.clone(), |row, shortcut| {
                row.aria_keyshortcuts(shortcut)
            })
            .active(|style| style.bg(tokens.pressed))
            .flex()
            .items_center()
            .gap(tokens.gap)
            .h(tokens.menu_row_height)
            .px(tokens.menu_row_padding)
            .rounded(tokens.tool_corner)
            .when_some(is_chosen, |row, is_chosen| {
                row.child(
                    div()
                        .flex_none()
                        .size(tokens.icon_size)
                        .when(is_chosen, |place| {
                            place.child(Icon::Check.draw(tokens).text_color(tokens.accent_text))
                        }),
                )
            })
            .child(div().flex_1().min_w_0().child(self.content))
            .children(self.shortcut.map(|shortcut| {
                div()
                    .text_size(tokens.small_text_size)
                    .text_color(tokens.quietest_text)
                    .child(shortcut)
            }))
    }
}

struct Tooltip {
    name: SharedString,
    shortcut: Option<SharedString>,
    tokens: WindowTokens,
}

pub(crate) fn tooltip(
    name: SharedString,
    shortcut: Option<SharedString>,
    tokens: &WindowTokens,
) -> impl Fn(&mut Window, &mut App) -> AnyView + use<> {
    let tokens = tokens.clone();
    move |_, cx| {
        let (name, shortcut, tokens) = (name.clone(), shortcut.clone(), tokens.clone());
        cx.new(|_| Tooltip {
            name,
            shortcut,
            tokens,
        })
        .into()
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        div()
            .id("tooltip")
            .debug_selector(|| "tooltip".into())
            .role(Role::Tooltip)
            .flex()
            .gap(tokens.gap)
            .px(tokens.tooltip_padding.width)
            .py(tokens.tooltip_padding.height)
            .rounded(tokens.corner)
            .bg(tokens.text)
            .font_family(tokens.font.clone())
            .text_size(tokens.small_text_size)
            .text_color(tokens.page)
            .child(self.name.clone())
            .children(self.shortcut.clone())
    }
}
