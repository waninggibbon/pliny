use gpui::{
    Action, AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    Focusable as _, InteractiveElement, IntoElement, KeyBinding, ParentElement as _, Pixels, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, div,
    prelude::FluentBuilder as _, px,
};
use pliny_doc::{Command, View};
use pliny_editor::RunCommand;

use crate::{
    bars::{WindowTokens, with_separators},
    controls::{Icon, IconButton, floating, shortcut, with_focus, with_pointer},
    draft_window::DraftWindow,
    open_draft::{FoundCount, OpenDraft},
    text_field::{Changed, TextField},
};

const KEY_CONTEXT: &str = "FindBar";

/// The longest selection that the find bar takes as what to look for, in bytes.
const LONGEST_SEARCH: usize = 200;

actions!(
    find_bar,
    [
        /// Opens the find bar, with the selection as what to look for if it's short.
        ShowFind,
        /// Opens the find bar with a field for what goes in place of each match.
        ShowFindAndReplace,
        FindNext,
        FindPrevious,
        /// Closes the find bar and leaves the match that was found selected.
        CloseFind,
        NextControl,
        PreviousControl,
        ReplaceFound,
        ReplaceAllFound,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let in_field = Some("FindBar > TextField");
    let in_bar = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("cmd-f", ShowFind, None),
        KeyBinding::new("cmd-alt-f", ShowFindAndReplace, None),
        KeyBinding::new("cmd-g", FindNext, None),
        KeyBinding::new("cmd-shift-g", FindPrevious, None),
        KeyBinding::new("enter", FindNext, in_field),
        KeyBinding::new("shift-enter", FindPrevious, in_field),
        KeyBinding::new("escape", CloseFind, in_bar),
        KeyBinding::new("tab", NextControl, in_bar),
        KeyBinding::new("shift-tab", PreviousControl, in_bar),
        KeyBinding::new("cmd-z", RunCommand(Command::Undo), in_bar),
        KeyBinding::new("cmd-shift-z", RunCommand(Command::Redo), in_bar),
    ]);
}

/// The bar that finds text in the draft that shows, and replaces it.
pub(crate) struct FindBar {
    pub is_open: bool,
    pub has_replace: bool,
    pub find_field: Entity<TextField>,
    pub replace_field: Entity<TextField>,
    previous: FocusHandle,
    next: FocusHandle,
    close: FocusHandle,
    replace: FocusHandle,
    replace_all: FocusHandle,
    _events: Subscription,
}

impl FindBar {
    pub fn new(tokens: &WindowTokens, window: &mut Window, cx: &mut Context<DraftWindow>) -> Self {
        let field = |label, cx: &mut Context<DraftWindow>| {
            cx.new(|cx| TextField::new(label, tokens.clone(), cx))
        };
        let find_field = field("Find", cx);
        let replace_field = field("Replace with", cx);
        let button = || cx.focus_handle().tab_stop(true);
        Self {
            is_open: false,
            has_replace: false,
            previous: button(),
            next: button(),
            close: button(),
            replace: button(),
            replace_all: button(),
            _events: cx.subscribe_in(&find_field, window, |this, _, _: &Changed, _, cx| {
                this.search_changed(cx);
            }),
            find_field,
            replace_field,
        }
    }

    pub fn set_tokens(&self, tokens: &WindowTokens, cx: &mut App) {
        for field in [&self.find_field, &self.replace_field] {
            field.update(cx, |field, cx| field.set_tokens(tokens.clone(), cx));
        }
    }

    /// What the keyboard goes through, in order. Previous and Next take part only if there's a
    /// match to go to.
    fn focuses(&self, has_matches: bool, cx: &App) -> Vec<FocusHandle> {
        let mut focuses = vec![self.find_field.focus_handle(cx)];
        if has_matches {
            focuses.extend([self.previous.clone(), self.next.clone()]);
        }
        focuses.push(self.close.clone());
        if self.has_replace {
            focuses.extend([
                self.replace_field.focus_handle(cx),
                self.replace.clone(),
                self.replace_all.clone(),
            ]);
        }
        focuses
    }
}

impl DraftWindow {
    fn show_find(&mut self, _: &ShowFind, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(false, window, cx);
    }

    fn show_find_and_replace(
        &mut self,
        _: &ShowFindAndReplace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_find(true, window, cx);
    }

    /// Opens the find bar with the focus in it, and looks for the selection if it's a short part
    /// of one paragraph.
    pub fn open_find(&mut self, has_replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let draft = self.draft.clone();
        let is_from_text = self.is_in_editor(window, cx);
        let selected = selected_text(&draft, cx).filter(|_| is_from_text);
        let field = self.find.find_field.clone();
        let is_new = selected
            .as_ref()
            .is_some_and(|text| text != field.read(cx).text());
        if let Some(text) = selected.filter(|_| is_new) {
            field.update(cx, |field, cx| field.set_text(&text, cx));
        }
        let text = field.read(cx).text().to_string();
        let start = draft
            .read(cx)
            .editor()
            .read(cx)
            .viewpoint()
            .selection()
            .start();
        let selects_from = (is_new || !self.find.is_open).then_some(start);
        draft.update(cx, |draft, cx| draft.find(&text, selects_from, cx));
        self.find.is_open = true;
        self.find.has_replace = has_replace;
        self.keep_text_below_find_bar(&self.draft.clone(), cx);
        field.update(cx, |field, cx| field.select_all_text(cx));
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    fn search_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.find.find_field.read(cx).text().to_string();
        let draft = self.draft.clone();
        let start = draft
            .read(cx)
            .editor()
            .read(cx)
            .viewpoint()
            .selection()
            .start();
        draft.update(cx, |draft, cx| draft.find(&text, Some(start), cx));
        cx.notify();
    }

    /// Looks for what the find bar has in the draft that shows now, after another tab showed.
    pub fn find_in_shown_draft(
        &mut self,
        shown_before: &Entity<OpenDraft>,
        cx: &mut Context<Self>,
    ) {
        if !self.find.is_open || *shown_before == self.draft {
            return;
        }
        shown_before.update(cx, OpenDraft::hide_found);
        set_top_inset(shown_before, px(0.), cx);
        self.keep_text_below_find_bar(&self.draft.clone(), cx);
        let text = self.find.find_field.read(cx).text().to_string();
        self.draft
            .update(cx, |draft, cx| draft.find(&text, None, cx));
    }

    fn find_next(&mut self, _: &FindNext, _: &mut Window, cx: &mut Context<Self>) {
        self.run_in_draft(&Command::FindNext, cx);
    }

    fn find_previous(&mut self, _: &FindPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.run_in_draft(&Command::FindPrevious, cx);
    }

    fn replace_found(&mut self, _: &ReplaceFound, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.find.replace_field.read(cx).text().to_string();
        self.run_in_draft(&Command::Replace(text), cx);
    }

    fn replace_all_found(&mut self, _: &ReplaceAllFound, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.find.replace_field.read(cx).text().to_string();
        self.run_in_draft(&Command::ReplaceAll(text), cx);
    }

    fn run_in_draft(&mut self, command: &Command, cx: &mut Context<Self>) {
        let editor = self.editor(cx);
        editor.update(cx, |editor, cx| editor.run(command, cx));
    }

    pub fn close_find(&mut self, _: &CloseFind, window: &mut Window, cx: &mut Context<Self>) {
        self.find.is_open = false;
        self.draft.update(cx, OpenDraft::hide_found);
        set_top_inset(&self.draft, px(0.), cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    /// Keeps the match that's found from scrolling under the bar. It only scrolls the text, so the
    /// text never moves when the bar opens.
    fn keep_text_below_find_bar(&self, draft: &Entity<OpenDraft>, cx: &mut Context<Self>) {
        let tokens = &self.tokens;
        let rows: f32 = if self.find.has_replace { 2. } else { 1. };
        let bar = tokens.button_height * rows
            + tokens.gap * (rows - 1.)
            + tokens.menu_padding * 2.
            + tokens.line_width * 2.;
        set_top_inset(draft, tokens.floating_margin * 2. + bar, cx);
    }

    /// Runs undo and redo in the draft, as they do in the find bar of TextEdit.
    fn undo_in_draft(&mut self, action: &RunCommand, _: &mut Window, cx: &mut Context<Self>) {
        match &action.0 {
            Command::Undo | Command::Redo => self.run_in_draft(&action.0, cx),
            _ => cx.propagate(),
        }
    }

    fn step_find_control(&mut self, is_next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.draft.read(cx).found_count(cx);
        let has_matches = count.is_some_and(|count| count.all > 0);
        let focuses = self.find.focuses(has_matches, cx);
        let count = focuses.len();
        let current = focuses.iter().position(|focus| focus.is_focused(window));
        let next = match current {
            Some(index) if is_next => (index + 1) % count,
            Some(index) => (index + count - 1) % count,
            None => 0,
        };
        if let Some(focus) = focuses.get(next) {
            window.focus(focus, cx);
        }
    }

    /// Floats over the top right of the text, so that the text never moves for it.
    pub fn find_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.find.is_open {
            return None;
        }
        let tokens = &self.tokens;
        let find = &self.find;
        let count = self.draft.read(cx).found_count(cx);
        let has_matches = count.is_some_and(|count| count.all > 0);
        let icon_button = |id: &'static str,
                           icon,
                           name: &'static str,
                           action: &dyn Action,
                           focus: &FocusHandle| {
            let button = IconButton {
                id: id.into(),
                icon,
                name,
                shortcut: shortcut(action, window, cx),
                is_on: None,
                is_dimmed: !has_matches,
            }
            .draw(tokens);
            let button = button.debug_selector(move || id.to_string());
            if has_matches {
                with_focus(button, focus, tokens)
            } else {
                button
            }
        };
        let previous = icon_button(
            "find previous",
            Icon::ChevronUp,
            "Previous",
            &FindPrevious,
            &find.previous,
        )
        .when(has_matches, |button| {
            button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.find_previous(&FindPrevious, window, cx);
            }))
        });
        let next = icon_button(
            "find next",
            Icon::ChevronDown,
            "Next",
            &FindNext,
            &find.next,
        )
        .when(has_matches, |button| {
            button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.find_next(&FindNext, window, cx);
            }))
        });
        let close = IconButton {
            id: "close find".into(),
            icon: Icon::Close,
            name: "Close",
            shortcut: None,
            is_on: None,
            is_dimmed: false,
        }
        .draw(tokens);
        let close = with_focus(close, &find.close, tokens).on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(&CloseFind, window, cx)),
        );
        let field = |field: &Entity<TextField>| {
            div()
                .flex_none()
                .w(tokens.find_field_width)
                .child(field.clone())
        };
        let count = found_words(count);
        let find_row = div()
            .flex()
            .items_center()
            .gap(tokens.tool_gap)
            .child(field(&find.find_field))
            .child(
                div()
                    .id("found count")
                    .debug_selector(|| "found count".into())
                    .role(Role::Status)
                    .aria_label(count.clone())
                    .flex_none()
                    .w(tokens.found_count_width)
                    .px(tokens.gap)
                    .text_size(tokens.small_text_size)
                    .text_color(tokens.quiet_text)
                    .child(count),
            )
            .child(previous)
            .child(next)
            .child(close);
        let replace_row = find.has_replace.then(|| {
            let replace = text_button("Replace", &find.replace, tokens).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.replace_found(&ReplaceFound, window, cx),
            ));
            let replace_all = text_button("Replace All", &find.replace_all, tokens).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.replace_all_found(&ReplaceAllFound, window, cx);
                }),
            );
            div()
                .flex()
                .items_center()
                .gap(tokens.gap)
                .child(field(&find.replace_field))
                .child(replace)
                .child(replace_all)
        });
        let bar = floating("find bar", tokens)
            .debug_selector(|| "find bar".into())
            .role(Role::Search)
            .aria_label("Find")
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::close_find))
            .on_action(cx.listener(Self::undo_in_draft))
            .on_action(cx.listener(|this, _: &NextControl, window, cx| {
                this.step_find_control(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousControl, window, cx| {
                this.step_find_control(false, window, cx);
            }))
            .absolute()
            .top(tokens.floating_margin)
            .right(tokens.side_padding)
            .occlude()
            .flex()
            .flex_col()
            .gap(tokens.gap)
            .p(tokens.menu_padding)
            .child(find_row)
            .children(replace_row);
        Some(bar.into_any_element())
    }

    /// Adds what the find bar's keys do anywhere in the window.
    pub fn with_find_keys<E: InteractiveElement>(&self, element: E, cx: &mut Context<Self>) -> E {
        element
            .on_action(cx.listener(Self::show_find))
            .on_action(cx.listener(Self::show_find_and_replace))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_previous))
            .on_action(cx.listener(Self::replace_found))
            .on_action(cx.listener(Self::replace_all_found))
    }
}

fn text_button(
    label: &'static str,
    focus: &FocusHandle,
    tokens: &WindowTokens,
) -> gpui::Stateful<gpui::Div> {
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
        .debug_selector(move || label.into())
        .child(label);
    with_focus(with_pointer(button, tokens), focus, tokens)
}

fn set_top_inset(draft: &Entity<OpenDraft>, inset: Pixels, cx: &mut App) {
    let editor = draft.read(cx).editor().clone();
    editor.update(cx, |editor, cx| editor.set_top_inset(inset, cx));
}

/// Says how many matches there are, and which is selected.
pub(crate) fn found_words(count: Option<FoundCount>) -> SharedString {
    match count {
        None => "".into(),
        Some(FoundCount { all: 0, .. }) => "No matches".into(),
        Some(FoundCount {
            selected: Some(index),
            all,
        }) => format!("{} of {}", with_separators(index + 1), with_separators(all)).into(),
        Some(FoundCount { all: 1, .. }) => "1 match".into(),
        Some(FoundCount { all, .. }) => format!("{} matches", with_separators(all)).into(),
    }
}

/// The text of the selection as it shows, if it's a short part of one paragraph.
fn selected_text(draft: &Entity<OpenDraft>, cx: &App) -> Option<String> {
    let editor = draft.read(cx).editor().read(cx);
    let viewpoint = editor.viewpoint();
    let selection = viewpoint.selection();
    let (start, end) = (selection.start(), selection.end());
    if start == end || start.section != end.section {
        return None;
    }
    let view = View::new(editor.document(), start.section, viewpoint.mode())?;
    let (from, to) = (
        view.screen_position(start.offset),
        view.screen_position(end.offset),
    );
    if from.block != to.block {
        return None;
    }
    let block = view.blocks().get(from.block)?;
    let text = block.text.get(from.offset..to.offset)?;
    let is_short = !text.is_empty() && text.len() <= LONGEST_SEARCH && !text.contains('\n');
    is_short.then(|| text.to_string())
}
