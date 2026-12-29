use gpui::{
    App, AppContext as _, ClickEvent, Context, Deferred, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement as _, KeyBinding, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, Window, actions, div,
    prelude::FluentBuilder as _,
};
use pliny_doc::Command;

use crate::{
    bars::WindowTokens,
    controls::{self, floating, with_focus, with_pointer},
    draft_window::DraftWindow,
    text_field::TextField,
    toolbar::always_beside_selection,
};

const KEY_CONTEXT: &str = "LinkField";
const REMOVE_LINK: &str = "Remove Link";

actions!(
    link_field,
    [
        /// Opens the field for the address of the link at the cursor or in the selection.
        ShowLink,
        /// Gives the selection the address in the field, and closes it.
        ApplyLink,
        /// Takes the link off the selection, or off the link at the cursor.
        RemoveLink,
        CloseLink,
        NextLinkControl,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let in_field = Some("LinkField > TextField");
    let in_bar = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("cmd-k", ShowLink, None),
        KeyBinding::new("enter", ApplyLink, in_field),
        KeyBinding::new("escape", CloseLink, in_bar),
        KeyBinding::new("tab", NextLinkControl, in_bar),
        KeyBinding::new("shift-tab", NextLinkControl, in_bar),
    ]);
}

/// The field for a link's address, beside the text it's for.
pub(crate) struct LinkField {
    pub is_open: bool,
    /// Whether the text already has a link, which the field can then take off.
    has_link: bool,
    pub field: Entity<TextField>,
    remove: FocusHandle,
}

impl LinkField {
    pub fn new(tokens: &WindowTokens, cx: &mut Context<DraftWindow>) -> Self {
        Self {
            is_open: false,
            has_link: false,
            field: cx.new(|cx| TextField::new("Link address", tokens.clone(), cx)),
            remove: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn set_tokens(&self, tokens: &WindowTokens, cx: &mut App) {
        self.field
            .update(cx, |field, cx| field.set_tokens(tokens.clone(), cx));
    }
}

impl DraftWindow {
    /// Opens the field with the address of the link that's there, if there is one.
    pub fn show_link(&mut self, _: &ShowLink, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let editor = self.editor(cx).read(cx);
        let link = editor.viewpoint().link(editor.document());
        let address = match link {
            Ok(link) => link.map(|link| link.address),
            Err(error) => {
                eprintln!("Pliny couldn't read the link at the cursor: {error}");
                None
            }
        };
        self.link.has_link = address.is_some();
        let field = self.link.field.clone();
        field.update(cx, |field, cx| {
            field.set_text(address.as_deref().unwrap_or_default(), cx);
        });
        self.link.is_open = true;
        self.editor(cx)
            .update(cx, |editor, cx| editor.show_selection_start(cx));
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    fn apply_link(&mut self, _: &ApplyLink, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.link.field.read(cx).text().trim().to_string();
        let command = match (address.is_empty(), self.link.has_link) {
            (false, _) => Some(Command::Link(address)),
            (true, true) => Some(Command::Unlink),
            (true, false) => None,
        };
        self.close_link(&CloseLink, window, cx);
        if let Some(command) = command {
            self.editor(cx)
                .update(cx, |editor, cx| editor.run(&command, cx));
        }
    }

    pub fn remove_link(&mut self, _: &RemoveLink, window: &mut Window, cx: &mut Context<Self>) {
        self.close_link(&CloseLink, window, cx);
        self.editor(cx)
            .update(cx, |editor, cx| editor.run(&Command::Unlink, cx));
    }

    pub fn close_link(&mut self, _: &CloseLink, window: &mut Window, cx: &mut Context<Self>) {
        if !self.link.is_open {
            return;
        }
        self.link.is_open = false;
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn next_link_control(
        &mut self,
        _: &NextLinkControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = self.link.field.focus_handle(cx);
        let next = if self.link.has_link && field.is_focused(window) {
            self.link.remove.clone()
        } else {
            field
        };
        window.focus(&next, cx);
    }

    /// The field, beside the selection, and what closes it on a click anywhere else.
    pub fn link_field(&self, cx: &mut Context<Self>) -> Option<[Deferred; 2]> {
        if !self.link.is_open {
            return None;
        }
        let tokens = &self.tokens;
        let remove = self.link.has_link.then(|| {
            let button = div()
                .id("remove link")
                .debug_selector(|| "remove link".into())
                .role(Role::Button)
                .aria_label(REMOVE_LINK)
                .flex()
                .flex_none()
                .items_center()
                .h(tokens.button_height)
                .px(tokens.button_padding)
                .rounded(tokens.corner)
                .bg(tokens.control)
                .border(tokens.line_width)
                .border_color(tokens.control_line)
                .child(REMOVE_LINK)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.remove_link(&RemoveLink, window, cx);
                }));
            with_focus(with_pointer(button, tokens), &self.link.remove, tokens)
        });
        let bar = floating("link field", tokens)
            .debug_selector(|| "link field".into())
            .role(Role::Dialog)
            .aria_label("Link")
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::apply_link))
            .on_action(cx.listener(Self::close_link))
            .on_action(cx.listener(Self::next_link_control))
            .shadow(tokens.near_shadows.clone())
            .flex()
            .items_center()
            .gap(tokens.gap)
            .p(tokens.menu_padding)
            .child(
                div()
                    .flex_none()
                    .w(tokens.link_field_width)
                    .child(self.link.field.clone()),
            )
            .when_some(remove, |bar, remove| bar.child(remove));
        let close = controls::backdrop(
            controls::MENU_PRIORITY - 1,
            cx.listener(|this, _, window, cx| this.close_link(&CloseLink, window, cx)),
        );
        let field = always_beside_selection(bar.into_any_element(), self.editor(cx), tokens)
            .with_priority(controls::MENU_PRIORITY);
        Some([close, field])
    }

    /// Adds what the link field's keys do anywhere in the window.
    pub fn with_link_keys<E: gpui::InteractiveElement>(
        &self,
        element: E,
        cx: &mut Context<Self>,
    ) -> E {
        element
            .on_action(cx.listener(Self::show_link))
            .on_action(cx.listener(Self::remove_link))
    }
}
