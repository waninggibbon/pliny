//! Connects the [`Editor`] to GPUI: drawing, keys, mouse, input methods, menus and VoiceOver.
//!
//! The parts that follow GPUI's `input.rs` example (Apache 2.0) are the shape of the custom element
//! and its `EntityInputHandler`.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AccessibleAction, AnyElement, App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle,
    DecorationRun, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    FocusHandle, Focusable, GlobalElementId, Hsla, InspectorElementId, IntoElement, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    PromptLevel, Render, Role, ScrollEvent, Style, TextAlign, UTF16Selection, UnderlineStyle,
    Window, accesskit::ActionData, actions, div, fill, point, prelude::*, px, relative, rgb, size,
};
use pliny_proto_core::DiskState;

use crate::a11y;
use crate::editor::{Editor, Motion, Notice};
use crate::layout::{Affinity, Rect};
use crate::markdown::{Symbol, style};

#[cfg(target_os = "ios")]
mod phone;

const PAGE: u32 = 0xFBFAF7;
const TEXT: u32 = 0x22211F;
const COMMENTED: u32 = 0xF6E3B4;
const SELECTED: u32 = 0xC4DAF5;
const CURSOR: u32 = 0x2F6FDB;
const FADED: f32 = 0.35;
const NOTE_WIDTH: f32 = 240.0;
const NOTE_LINE: f32 = 20.0;
const BLINK: Duration = Duration::from_millis(530);
const DISK_CHECK: Duration = Duration::from_secs(2);

actions!(
    pliny,
    [
        Left,
        Right,
        WordLeft,
        WordRight,
        RowStart,
        RowEnd,
        ParagraphStart,
        ParagraphEnd,
        Up,
        Down,
        PageUp,
        PageDown,
        DocumentStart,
        DocumentEnd,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectRowStart,
        SelectRowEnd,
        SelectParagraphStart,
        SelectParagraphEnd,
        SelectUp,
        SelectDown,
        SelectPageUp,
        SelectPageDown,
        SelectDocumentStart,
        SelectDocumentEnd,
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        DeleteToRowStart,
        DeleteToRowEnd,
        Newline,
        Tab,
        SelectAll,
        Cut,
        Copy,
        Paste,
        Undo,
        Redo,
        Save,
        CloseWindow,
        Quit,
    ]
);

#[cfg_attr(all(target_os = "ios", not(test)), expect(dead_code))]
pub fn key_bindings() -> Vec<KeyBinding> {
    let context = Some("Editor");
    macro_rules! keys {
        ($($key:literal => $action:expr),* $(,)?) => {
            vec![$(KeyBinding::new($key, $action, context)),*]
        };
    }
    keys! {
        "left" => Left, "right" => Right, "up" => Up, "down" => Down,
        "alt-left" => WordLeft, "alt-right" => WordRight,
        "alt-up" => ParagraphStart, "alt-down" => ParagraphEnd,
        "cmd-left" => RowStart, "cmd-right" => RowEnd,
        "cmd-up" => DocumentStart, "cmd-down" => DocumentEnd,
        "home" => DocumentStart, "end" => DocumentEnd,
        "pageup" => PageUp, "pagedown" => PageDown,
        "shift-left" => SelectLeft, "shift-right" => SelectRight,
        "shift-up" => SelectUp, "shift-down" => SelectDown,
        "alt-shift-left" => SelectWordLeft, "alt-shift-right" => SelectWordRight,
        "alt-shift-up" => SelectParagraphStart, "alt-shift-down" => SelectParagraphEnd,
        "cmd-shift-left" => SelectRowStart, "cmd-shift-right" => SelectRowEnd,
        "cmd-shift-up" => SelectDocumentStart, "cmd-shift-down" => SelectDocumentEnd,
        "shift-home" => SelectDocumentStart, "shift-end" => SelectDocumentEnd,
        "shift-pageup" => SelectPageUp, "shift-pagedown" => SelectPageDown,
        "ctrl-b" => Left, "ctrl-f" => Right, "ctrl-p" => Up, "ctrl-n" => Down,
        "ctrl-a" => ParagraphStart, "ctrl-e" => ParagraphEnd,
        "backspace" => Backspace, "shift-backspace" => Backspace, "ctrl-h" => Backspace,
        "delete" => Delete, "ctrl-d" => Delete,
        "alt-backspace" => DeleteWordLeft, "alt-delete" => DeleteWordRight,
        "cmd-backspace" => DeleteToRowStart, "ctrl-k" => DeleteToRowEnd,
        "enter" => Newline, "shift-enter" => Newline, "tab" => Tab,
        "cmd-a" => SelectAll, "cmd-x" => Cut, "cmd-c" => Copy, "cmd-v" => Paste,
        "cmd-z" => Undo, "cmd-shift-z" => Redo, "cmd-s" => Save, "cmd-w" => CloseWindow,
    }
}

pub struct EditorView {
    /// Shared because GPUI builds accessibility nodes in a callback that can't reach the view.
    pub editor: Rc<RefCell<Editor>>,
    focus: FocusHandle,
    /// Where the editor is in the window.
    origin: Rc<Cell<Point<Pixels>>>,
    cursor_shown: bool,
    /// Changes whenever the cursor should stay solid for a while.
    blink: usize,
    laying_out: bool,
    /// The writer chose to close without saving.
    discard: bool,
    title: String,
    runs: Rc<RefCell<a11y::Runs>>,
    /// The edit each frame shows and when it was drawn, while the self-test is timing.
    pub drawn: Option<Vec<(u64, Instant)>>,
    /// How often the left button went down, so that the self-test can tell whether its clicks
    /// arrived.
    pub mouse_downs: usize,
    /// Apple's cursor, handles, magnifier and edit menu, which replace our own on a phone.
    #[cfg(target_os = "ios")]
    pub system_text: Option<Rc<crate::phone::native::SystemText>>,
    /// Where the text was when the last frame was drawn.
    #[cfg(target_os = "ios")]
    placed: phone::Placed,
    /// The selection handle being dragged.
    #[cfg(target_os = "ios")]
    handle: Option<phone::Handle>,
}

impl EditorView {
    pub fn new(editor: Editor, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // On a phone, focus brings up the keyboard, so it waits for a tap.
        #[cfg(not(target_os = "ios"))]
        window.focus(&focus, cx);
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                this.check_disk(cx);
            }
            this.keep_cursor_solid(cx);
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DISK_CHECK).await;
                if this.update(cx, |this, cx| this.check_disk(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut this = Self {
            editor: Rc::new(RefCell::new(editor)),
            focus,
            origin: Rc::default(),
            cursor_shown: true,
            blink: 0,
            laying_out: false,
            discard: false,
            title: String::new(),
            runs: Rc::default(),
            drawn: None,
            mouse_downs: 0,
            #[cfg(target_os = "ios")]
            system_text: None,
            #[cfg(target_os = "ios")]
            placed: phone::Placed::default(),
            #[cfg(target_os = "ios")]
            handle: None,
        };
        this.keep_cursor_solid(cx);
        this.update_title(window);
        this
    }

    /// Call after anything that may have changed the text or the cursor.
    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_title(window);
        self.keep_cursor_solid(cx);
        window.invalidate_character_coordinates();
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn update_title(&mut self, window: &mut Window) {
        let editor = self.editor.borrow();
        let name = editor.path().file_name().unwrap_or_default();
        let mut title = name.to_string_lossy().into_owned();
        if editor.is_unsaved() {
            title.push_str(" \u{2014} Edited");
        }
        if title != self.title {
            window.set_window_title(&title);
            window.set_window_edited(editor.is_unsaved());
            self.title = title;
        }
    }

    #[cfg_attr(target_os = "ios", expect(dead_code))]
    pub fn title(&self) -> &str {
        &self.title
    }

    fn keep_cursor_solid(&mut self, cx: &mut Context<Self>) {
        // UIKit draws the cursor on a phone.
        if cfg!(target_os = "ios") {
            return;
        }
        self.cursor_shown = true;
        self.blink += 1;
        let blink = self.blink;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let more = this.update(cx, |this, cx| {
                    if this.blink == blink {
                        this.cursor_shown = !this.cursor_shown;
                        cx.notify();
                    }
                    this.blink == blink
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn check_disk(&mut self, cx: &mut Context<Self>) {
        if self.editor.borrow_mut().check_disk() {
            cx.notify();
        }
    }

    /// Lays out the rest of the document in short bursts between frames.
    fn lay_out_rest(&mut self, cx: &mut Context<Self>) {
        let done = {
            let editor = self.editor.borrow();
            let column = editor.column();
            (0..column.len()).all(|line| column.is_laid_out(line))
        };
        if self.laying_out || done {
            return;
        }
        self.laying_out = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(2))
                    .await;
                let done = this.update(cx, |this, cx| {
                    let done = this
                        .editor
                        .borrow_mut()
                        .lay_out_more(Duration::from_millis(3));
                    if done {
                        this.laying_out = false;
                        cx.notify();
                    }
                    done
                });
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
    }

    // Closing

    /// Whether the window may close now. If not, asks what to do about unsaved changes.
    pub fn may_close(&mut self, quit: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.discard || !self.editor.borrow().is_unsaved() {
            return true;
        }
        let editor = self.editor.borrow();
        let name = editor.path().file_name().unwrap_or_default();
        let question = format!(
            "Do you want to save your changes to {}?",
            name.to_string_lossy()
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            Some("If you don't save, they will be lost."),
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Ok(answer) = answer.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if answer == 0 {
                    this.editor.borrow_mut().save();
                    this.changed(window, cx);
                }
                let saved = answer == 0 && !this.editor.borrow_mut().is_unsaved();
                if saved || answer == 1 {
                    this.discard = answer == 1;
                    if quit {
                        cx.quit();
                    } else {
                        window.remove_window();
                    }
                }
            })
            .ok();
        })
        .detach();
        false
    }

    // Mouse

    fn local(&self, position: Point<Pixels>) -> (f32, f32) {
        let local = position - self.origin.get();
        (local.x.into(), local.y.into())
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.mouse_downs += 1;
        // UIKit places the cursor on a phone. GPUI only sees taps that UIKit turned down.
        if cfg!(target_os = "ios") {
            return;
        }
        window.focus(&self.focus, cx);
        let (x, y) = self.local(event.position);
        self.editor
            .borrow_mut()
            .click(x, y, event.click_count, event.modifiers.shift);
        self.changed(window, cx);
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button == Some(MouseButton::Left) {
            let (x, y) = self.local(event.position);
            // GPUI repeats this event while the button is down, so holding the mouse past an edge
            // keeps scrolling.
            self.editor.borrow_mut().drag_to(x, y);
            self.changed(window, cx);
        }
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.editor.borrow_mut().end_drag();
    }

    fn wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(28.0)).y;
        self.editor.borrow_mut().scroll_by(-f32::from(delta));
        cx.notify();
    }

    // Commands

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.borrow();
        let text = editor.selected_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        let cut = self.editor.borrow_mut().cut();
        if let Some(text) = cut {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.changed(window, cx);
        }
    }

    fn paste_text(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.editor.borrow_mut().paste(&text);
            self.changed(window, cx);
        }
    }

    fn assistive_selection(
        &mut self,
        data: Option<&ActionData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActionData::SetTextSelection(selection)) = data else {
            return;
        };
        let runs = self.runs.borrow().clone();
        let mut editor = self.editor.borrow_mut();
        let offset = |position| runs.offset(editor.text(), position);
        if let (Some(anchor), Some(head)) = (offset(&selection.anchor), offset(&selection.focus)) {
            editor.select(anchor, head);
            drop(editor);
            self.changed(window, cx);
        }
    }

    fn assistive_text(
        &mut self,
        data: Option<&ActionData>,
        whole: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ActionData::Value(text)) = data {
            if whole {
                self.editor.borrow_mut().select_all();
            }
            self.editor.borrow_mut().paste(text);
            self.changed(window, cx);
        }
    }

    fn notice_bar(&self, notice: &Notice, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (message, buttons) = match notice {
            Notice::DiskChanged(DiskState::Missing) => (
                "This file was moved or deleted. Your text is only in this window.".to_owned(),
                vec![("OK", false)],
            ),
            Notice::DiskChanged(_) => (
                "This file was changed by another app. Nothing has been overwritten.".to_owned(),
                vec![("Use the file's version", true), ("Keep mine", false)],
            ),
            Notice::Problem(problem) => (problem.clone(), vec![("OK", false)]),
        };
        let is_problem = matches!(notice, Notice::Problem(_));
        let buttons = buttons.into_iter().map(|(label, reload)| {
            div()
                .id(label)
                .role(Role::Button)
                .aria_label(label)
                .px_3()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(rgb(0xCFC8B8))
                .bg(gpui::white())
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    match (reload, is_problem) {
                        (true, _) => this.editor.borrow_mut().reload(),
                        (false, true) => this.editor.borrow_mut().dismiss_notice(),
                        (false, false) => this.editor.borrow_mut().keep_mine(),
                    }
                    this.changed(window, cx);
                }))
        });
        div()
            .id("notice")
            .role(Role::Alert)
            .aria_label(message.clone())
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .bg(rgb(0xF3EBDC))
            .border_b_1()
            .border_color(rgb(0xDDD3BF))
            .child(div().flex_1().child(message))
            .children(buttons)
    }

    fn detached_list(&self) -> Option<impl IntoElement + use<>> {
        let notes: Vec<_> = self
            .editor
            .borrow()
            .detached_comments()
            .map(|(body, quote)| (body.to_owned(), quote.to_owned()))
            .collect();
        if notes.is_empty() {
            return None;
        }
        let notes = notes.into_iter().enumerate().map(|(i, (body, quote))| {
            div()
                .id(("detached", i))
                .role(Role::Comment)
                .aria_label(a11y::comment_label(&body, &quote))
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .opacity(0.6)
                        .child(format!("\u{201c}{quote}\u{201d}")),
                )
                .child(body)
        });
        Some(
            div()
                .id("detached")
                .occlude()
                .absolute()
                .right_4()
                .bottom_4()
                .w(px(NOTE_WIDTH + 24.0))
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .bg(gpui::white())
                .border_1()
                .border_color(rgb(0xDDD3BF))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Lost their place"),
                )
                .children(notes),
        )
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.lay_out_rest(cx);
        let describe = {
            let editor = self.editor.clone();
            let origin = self.origin.clone();
            let runs = self.runs.clone();
            let scale = window.scale_factor();
            move |builder: &mut gpui::A11ySubtreeBuilder| {
                let origin = (origin.get().x.into(), origin.get().y.into());
                *runs.borrow_mut() = a11y::describe(&editor.borrow(), origin, scale, builder);
            }
        };
        let assistive = |this: Entity<Self>, whole: bool| {
            move |data: Option<&ActionData>, window: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| this.assistive_text(data, whole, window, cx));
            }
        };
        let view = cx.entity();
        let text = div()
            .id("text")
            .role(Role::MultilineTextInput)
            .aria_label("Draft")
            .key_context("Editor")
            .track_focus(&self.focus)
            .size_full()
            .cursor(CursorStyle::IBeam)
            .a11y_synthetic_children(describe)
            .on_a11y_action(AccessibleAction::SetTextSelection, {
                let view = view.clone();
                move |data, window, cx| {
                    view.update(cx, |this, cx| this.assistive_selection(data, window, cx));
                }
            })
            .on_a11y_action(AccessibleAction::SetValue, assistive(view.clone(), true))
            .on_a11y_action(
                AccessibleAction::ReplaceSelectedText,
                assistive(view.clone(), false),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::wheel))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste_text))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                if this.may_close(false, window, cx) {
                    window.remove_window();
                }
            }))
            .child(TextElement(view.clone()));
        let text = on_commands(text, cx);

        let notice = self.editor.borrow().notice().cloned();
        #[cfg(target_os = "ios")]
        let page = self.phone_page(text, notice, window, cx);
        #[cfg(not(target_os = "ios"))]
        let page = div()
            .relative()
            .size_full()
            .bg(rgb(PAGE))
            .text_color(rgb(TEXT))
            .text_size(px(14.0))
            .line_height(px(NOTE_LINE))
            .child(text)
            .child(MarginNotes(view))
            .children(self.detached_list())
            .children(notice.map(|notice| self.notice_bar(&notice, cx)));
        page
    }
}

type TextDiv = gpui::Stateful<gpui::Div>;

/// Connects each command that only changes the editor.
fn on_commands(element: TextDiv, cx: &mut Context<EditorView>) -> TextDiv {
    fn on<A: gpui::Action>(
        element: TextDiv,
        cx: &mut Context<EditorView>,
        run: impl Fn(&mut Editor) + 'static,
    ) -> TextDiv {
        element.on_action(cx.listener(move |this, _: &A, window, cx| {
            run(&mut this.editor.borrow_mut());
            this.changed(window, cx);
        }))
    }
    macro_rules! moves {
        ($element:ident, $($motion:ident $select:ident),* $(,)?) => {$(
            let $element = on::<$motion>($element, cx, |e| e.move_cursor(Motion::$motion, false));
            let $element = on::<$select>($element, cx, |e| e.move_cursor(Motion::$motion, true));
        )*};
    }
    moves!(element,
        Left SelectLeft, Right SelectRight, WordLeft SelectWordLeft, WordRight SelectWordRight,
        RowStart SelectRowStart, RowEnd SelectRowEnd, ParagraphStart SelectParagraphStart,
        ParagraphEnd SelectParagraphEnd, Up SelectUp, Down SelectDown, PageUp SelectPageUp,
        PageDown SelectPageDown, DocumentStart SelectDocumentStart, DocumentEnd SelectDocumentEnd,
    );
    macro_rules! deletes {
        ($element:ident, $($action:ident $motion:ident),* $(,)?) => {$(
            let $element = on::<$action>($element, cx, |e| e.delete(Motion::$motion));
        )*};
    }
    deletes!(element,
        Backspace Left, Delete Right, DeleteWordLeft WordLeft, DeleteWordRight WordRight,
        DeleteToRowStart RowStart, DeleteToRowEnd RowEnd,
    );
    let element = on::<Newline>(element, cx, |e| e.insert("\n"));
    let element = on::<Tab>(element, cx, |e| e.insert("\t"));
    let element = on::<SelectAll>(element, cx, Editor::select_all);
    let element = on::<Save>(element, cx, Editor::save);
    let element = on::<Undo>(element, cx, |e| {
        e.undo();
    });
    on::<Redo>(element, cx, |e| {
        e.redo();
    })
}

/// Input methods, dictation and the character palette arrive here. Ranges are in UTF-16.
impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let editor = self.editor.borrow();
        let bytes = editor.utf16_to_bytes(&range);
        *adjusted = Some(editor.bytes_to_utf16(&bytes));
        Some(editor.text()[bytes].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let editor = self.editor.borrow();
        Some(UTF16Selection {
            range: editor.bytes_to_utf16(&editor.selection()),
            reversed: editor.is_reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bytes = self.editor.borrow().utf16_to_bytes(&range);
        self.editor.borrow_mut().select_moving_end(bytes);
        self.changed(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.editor.borrow().utf16_len())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let editor = self.editor.borrow();
        editor.marked().map(|marked| editor.bytes_to_utf16(&marked))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.borrow_mut().commit_marked();
        self.changed(window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.borrow_mut().commit_text(range, text);
        self.changed(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .borrow_mut()
            .set_marked_text(range, text, selected);
        self.changed(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let mut editor = self.editor.borrow_mut();
        let bytes = editor.utf16_to_bytes(&range);
        Some(to_bounds(editor.first_rect(bytes), self.origin.get()))
    }

    fn selection_bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        let mut editor = self.editor.borrow_mut();
        let bytes = editor.utf16_to_bytes(&range);
        let rects = editor.range_rects(bytes, false).into_iter();
        rects.map(|r| to_bounds(r, self.origin.get())).collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (x, y) = self.local(point);
        let mut editor = self.editor.borrow_mut();
        let position = editor.position_at(x, y);
        let mut offset = position.offset;
        // GPUI's positions can't say which side of a wrap they mean, so UIKit would show the cursor
        // on the next row. Its own text views show it after the space. This stops before it.
        if cfg!(target_os = "ios") && position.affinity == Affinity::Upstream {
            offset -= usize::from(editor.text()[..offset].ends_with(' '));
        }
        Some(editor.bytes_to_utf16(&(offset..offset)).start)
    }

    fn text_input_configuration(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> gpui::TextInputConfiguration {
        // Only phones use this so far.
        gpui::TextInputConfiguration {
            autocorrect: true,
            autocapitalize: gpui::Autocapitalize::Sentences,
            suggestions: true,
            input_action: gpui::TextInputAction::Enter,
        }
    }
}

fn to_bounds(rect: Rect, origin: Point<Pixels>) -> Bounds<Pixels> {
    let corner = origin + point(px(rect.x), px(rect.y));
    Bounds::new(corner, size(px(rect.width), px(rect.height)))
}

/// Paints the visible text. Fills its parent.
struct TextElement(Entity<EditorView>);

fn fill_parent(window: &mut Window, cx: &mut App) -> LayoutId {
    let mut style = Style::default();
    style.size.width = relative(1.0).into();
    style.size.height = relative(1.0).into();
    window.request_layout(style, [], cx)
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (fill_parent(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        _: &mut Window,
        cx: &mut App,
    ) {
        let this = self.0.read(cx);
        this.origin.set(bounds.origin);
        let (width, height) = (bounds.size.width.into(), bounds.size.height.into());
        #[cfg(target_os = "ios")]
        this.make_room_for_keyboard(height);
        this.editor.borrow_mut().prepare(width, height);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = self.0.read(cx);
        let (focus, editor) = (this.focus.clone(), this.editor.clone());
        let cursor_shown = this.cursor_shown || editor.borrow().marked().is_some();
        let handler = ElementInputHandler::new(bounds, self.0.clone());
        window.handle_input(&focus, handler, cx);

        // Screenshots show the cursor even if another app is in front.
        let is_active = window.is_window_active() || cfg!(feature = "capture");
        let cursor_shown = cursor_shown && focus.is_focused(window) && is_active;
        let mut editor = editor.borrow_mut();
        paint_editor(&mut editor, bounds, cursor_shown, window, cx);
        let revision = editor.revision();
        drop(editor);
        self.0.update(cx, |this, cx| {
            if let Some(drawn) = &mut this.drawn {
                drawn.push((revision, Instant::now()));
            }
            #[cfg(target_os = "ios")]
            this.keep_system_text_in_place(window, cx);
            #[cfg(not(target_os = "ios"))]
            let _ = cx;
        });
    }
}

fn paint_editor(
    editor: &mut Editor,
    bounds: Bounds<Pixels>,
    cursor_shown: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let lines = editor.visible_lines();
    let column = editor.column();
    let last = lines.end - 1;
    let visible = column.line_start(lines.start)
        ..(column.line_start(last) + column.line_text(last).len() + 1).min(editor.text().len());
    let clip = |range: Range<usize>| {
        let start = range.start.max(visible.start);
        start..range.end.min(visible.end).max(start)
    };

    let commented: Vec<_> = editor.attached_comments().map(|(_, _, r)| r).collect();
    for passage in commented {
        for rect in editor.range_rects(clip(passage), false) {
            // A little shorter than the row, so that it reads as a highlighter.
            let inset = rect.height * 0.08;
            let rect = Rect {
                y: rect.y + inset,
                height: rect.height - 2.0 * inset,
                ..rect
            };
            window.paint_quad(fill(snapped(rect, bounds.origin, window), rgb(COMMENTED)));
        }
    }
    let selection = editor.selection();
    // UIKit draws both the selection and the cursor on a phone.
    let is_ours = cfg!(not(target_os = "ios"));
    let highlighted = if is_ours { selection.clone() } else { 0..0 };
    for rect in editor.range_rects(clip(highlighted), true) {
        let color = Hsla::from(rgb(SELECTED)).opacity(0.85);
        window.paint_quad(fill(snapped(rect, bounds.origin, window), color));
    }

    for line in lines {
        paint_line(editor, line, bounds.origin, window, cx);
    }

    if is_ours && cursor_shown && selection.is_empty() {
        let row = editor.cursor_rect();
        let line = editor.column().line_at(editor.head().offset);
        let (ascent, descent) = editor
            .column()
            .line_box(line)
            .map_or((0.0, 0.0), |l| l.metrics);
        let height = (ascent + descent) * 1.08;
        let rect = Rect {
            x: row.x - 1.0,
            y: row.y + (row.height - height) / 2.0,
            width: 2.0,
            height,
        };
        window.paint_quad(fill(snapped(rect, bounds.origin, window), rgb(CURSOR)));
    }

    if editor.max_scroll() > 0.0 {
        let height: f32 = bounds.size.height.into();
        let bar = (height * height / (height + editor.max_scroll())).max(36.0);
        let rect = Rect {
            x: f32::from(bounds.size.width) - 9.0,
            y: (height - bar) * editor.scroll() / editor.max_scroll(),
            width: 5.0,
            height: bar,
        };
        let color = Hsla::from(rgb(TEXT)).opacity(0.18);
        window.paint_quad(fill(to_bounds(rect, bounds.origin), color).corner_radii(px(2.5)));
    }
}

/// Moves a box's edges to whole pixels, so that boxes on neighboring rows meet without a seam.
fn snapped(rect: Rect, origin: Point<Pixels>, window: &Window) -> Bounds<Pixels> {
    let scale = window.scale_factor();
    let snap = |at: f32| px((at * scale).round() / scale);
    let (x, y): (f32, f32) = (origin.x.into(), origin.y.into());
    Bounds::from_corners(
        point(snap(x + rect.x), snap(y + rect.y)),
        point(snap(x + rect.x + rect.width), snap(y + rect.bottom())),
    )
}

/// The colors and underlines of a line, as lengths in bytes. These never affect the layout.
pub fn decorations(editor: &Editor, line: usize) -> Vec<DecorationRun> {
    let column = editor.column();
    let start = column.line_start(line);
    let end = start + column.line_text(line).len();
    let (_, spans) = column.line_style(line);
    let symbols = editor.parsed().symbols_in(&(start..end));
    let marked = editor.marked().unwrap_or(0..0);

    let mut edges = vec![start, end, marked.start, marked.end];
    let mut flags_at = Vec::with_capacity(spans.len());
    let mut at = start;
    for (len, flags) in spans {
        flags_at.push((at, *flags));
        at += len;
        edges.push(at);
    }
    edges.extend(symbols.iter().flat_map(|s| [s.range.start, s.range.end]));
    edges.retain(|edge| (start..=end).contains(edge));
    edges.sort_unstable();
    edges.dedup();

    let text = Hsla::from(rgb(TEXT));
    let cursor = editor.head().offset;
    let is_faded = |symbol: &Symbol| !symbol.is_active(cursor);
    let runs = edges.windows(2).map(|edge| {
        let (from, to) = (edge[0], edge[1]);
        let i = flags_at.partition_point(|(at, _)| *at <= from);
        let flags = i.checked_sub(1).map_or(0, |i| flags_at[i].1);
        let symbol = symbols.iter().find(|s| s.range.contains(&from));
        let faded = symbol.is_some_and(is_faded);
        let color = if faded { text.opacity(FADED) } else { text };
        let is_marked = marked.contains(&from);
        let underline = is_marked || flags & style::LINK != 0;
        DecorationRun {
            len: (to - from) as u32,
            color,
            background_color: None,
            underline: underline.then(|| UnderlineStyle {
                thickness: px(if is_marked { 1.5 } else { 1.0 }),
                color: Some(text.opacity(if is_marked { 1.0 } else { 0.5 })),
                wavy: false,
            }),
            strikethrough: (flags & style::STRIKE != 0).then(|| gpui::StrikethroughStyle {
                thickness: px(1.0),
                color: Some(color),
            }),
        }
    });
    runs.collect()
}

/// The part of `runs` that covers `range`.
fn slice_runs(runs: &[DecorationRun], range: Range<usize>) -> Vec<DecorationRun> {
    let mut at = 0;
    let mut out = Vec::new();
    for run in runs {
        let end = at + run.len as usize;
        let (from, to) = (at.max(range.start), end.min(range.end));
        if from < to {
            let mut run = run.clone();
            run.len = (to - from) as u32;
            out.push(run);
        }
        at = end;
    }
    out
}

fn paint_line(
    editor: &Editor,
    line: usize,
    origin: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(laid_out) = editor.column().line_box(line) else {
        return;
    };
    let runs = decorations(editor, line);
    let height: f32 = window.viewport_size().height.into();
    for (i, row) in laid_out.rows.iter().enumerate() {
        let rect = editor.to_window(Rect {
            x: 0.0,
            y: editor.column().line_top(line) + laid_out.row_height * i as f32,
            width: 0.0,
            height: laid_out.row_height,
        });
        if rect.bottom() < 0.0 || rect.y > height {
            continue;
        }
        for fragment in &row.fragments {
            let range = fragment.start..fragment.start + fragment.layout.len;
            let corner = origin + point(px(rect.x + fragment.x), px(rect.y));
            let painted = fragment.layout.paint(
                corner,
                px(laid_out.row_height),
                TextAlign::Left,
                None,
                &slice_runs(&runs, range),
                window,
                cx,
            );
            debug_assert!(painted.is_ok(), "{painted:?}");
        }
    }
}

/// Draws attached comments beside their passages. It comes after the text in the element tree
/// because it needs the scroll position and layout that preparing the text settles.
#[cfg_attr(target_os = "ios", expect(dead_code))]
struct MarginNotes(Entity<EditorView>);

impl Element for MarginNotes {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: gpui::Position::Absolute,
            size: size(px(0.0).into(), px(0.0).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let this = self.0.read(cx);
        let origin = this.origin.get();
        let mut notes = Vec::new();
        {
            let mut editor = this.editor.borrow_mut();
            let comments: Vec<_> = editor
                .attached_comments()
                .map(|(id, body, range)| (id.to_owned(), body.to_owned(), range))
                .collect();
            for (id, body, range) in comments {
                let label = a11y::comment_label(&body, &editor.text()[range.clone()]);
                let line = editor.column().line_at(range.start);
                // Laying out far-off lines just to place their notes would slow the first frame.
                if editor.column().is_laid_out(line) {
                    let row = editor.first_rect(range.start..range.start);
                    let y = row.y + (row.height - NOTE_LINE) / 2.0;
                    notes.push((y, id, body, label));
                }
            }
            notes.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let left = {
            let editor = this.editor.borrow();
            editor.column_x() + editor.column().width() + 40.0
        };
        let width = f32::from(window.viewport_size().width) - left - 16.0;
        if width < 80.0 {
            return Vec::new();
        }
        let mut next_free = f32::NEG_INFINITY;
        let notes = notes.into_iter().map(|(y, id, body, label)| {
            let mut note = div()
                .id(ElementId::Name(id.into()))
                .role(Role::Comment)
                .aria_label(label)
                .w(px(width.min(NOTE_WIDTH)))
                .pl_3()
                .border_l_2()
                .border_color(rgb(COMMENTED))
                .child(body)
                .into_any_element();
            let space = size(AvailableSpace::MinContent, AvailableSpace::MinContent);
            let height = f32::from(note.layout_as_root(space, window, cx).height);
            // Notes that would overlap move down.
            let y = y.max(next_free);
            next_free = y + height + 12.0;
            note.prepaint_at(origin + point(px(left), px(y)), window, cx);
            note
        });
        notes.collect()
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        notes: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for note in notes {
            note.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    use super::*;
    use crate::editor;
    use crate::layout::tests::FakeShaper;

    fn open<'a>(
        path: &Path,
        cx: &'a mut TestAppContext,
    ) -> (Entity<EditorView>, &'a mut VisualTestContext) {
        cx.update(|cx| cx.bind_keys(key_bindings()));
        let (document, comments) = editor::read(path).unwrap();
        cx.add_window_view(|window, cx| {
            let editor = Editor::new(document, comments, Box::new(FakeShaper));
            EditorView::new(editor, window, cx)
        })
    }

    fn draft(text: &str) -> (tempfile::TempDir, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft.md");
        std::fs::write(&path, text).unwrap();
        (folder, path)
    }

    fn text(view: &Entity<EditorView>, cx: &mut VisualTestContext) -> String {
        view.update(cx, |view, _| view.editor.borrow().text().to_owned())
    }

    /// The tests' clipboard is not the real one.
    #[gpui::test]
    fn cut_copy_and_paste(cx: &mut TestAppContext) {
        let (_folder, path) = draft("one two\nthree");
        let (view, cx) = open(&path, cx);
        cx.simulate_keystrokes("alt-shift-right cmd-c cmd-down cmd-v");
        assert_eq!(text(&view, cx), "one two\nthreeone");
        cx.simulate_keystrokes("cmd-a cmd-x");
        assert_eq!(text(&view, cx), "");
        cx.simulate_keystrokes("cmd-v enter tab");
        assert_eq!(text(&view, cx), "one two\nthreeone\n\t");
        // Copying nothing keeps what was there.
        cx.simulate_keystrokes("cmd-c cmd-a cmd-v");
        assert_eq!(text(&view, cx), "one two\nthreeone");
        // Line breaks from Windows become ours.
        cx.write_to_clipboard(ClipboardItem::new_string("a\r\nb".to_owned()));
        cx.simulate_keystrokes("cmd-a cmd-v");
        assert_eq!(text(&view, cx), "a\nb");
    }

    #[gpui::test]
    fn closing_with_unsaved_changes_asks(cx: &mut TestAppContext) {
        let (_folder, path) = draft("text");
        let (view, cx) = open(&path, cx);
        assert_eq!(cx.window_title().as_deref(), Some("draft.md"));
        assert!(view.update_in(cx, |view, window, cx| view.may_close(false, window, cx)));
        cx.simulate_input("my ");
        assert_eq!(
            cx.window_title().as_deref(),
            Some("draft.md \u{2014} Edited")
        );

        cx.simulate_keystrokes("cmd-w");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(text(&view, cx), "my text");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "text");

        cx.simulate_keystrokes("cmd-w");
        cx.simulate_prompt_answer("Save");
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "my text");
        assert!(cx.windows().is_empty());
    }

    #[gpui::test]
    fn the_notice_buttons_choose_a_version(cx: &mut TestAppContext) {
        let (_folder, path) = draft("text");
        let (view, cx) = open(&path, cx);
        cx.simulate_input("my ");
        std::fs::write(&path, "theirs").unwrap();
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs");
        let width = cx.update(|window, _| window.viewport_size().width);
        // The last button is "Keep mine".
        cx.simulate_click(point(width - px(40.0), px(22.0)), Modifiers::default());
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "my text");
        assert_eq!(text(&view, cx), "my text");
    }
}
