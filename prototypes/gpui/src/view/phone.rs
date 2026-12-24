//! The phone's layout, and what changes when UIKit looks after the cursor and selection.

use gpui::Task;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};

use super::*;
use crate::phone::native::{EditCommand, Row};

const BAR: f32 = 44.0;
/// Holding a selection handle this close to the top or bottom of the text scrolls it.
const EDGE: f32 = 16.0;
/// How far that scrolls each time.
const EDGE_STEP: f32 = 10.0;
const EDGE_PAUSE: Duration = Duration::from_millis(16);

/// A selection handle under a finger.
pub struct Handle {
    /// The end of the selection that stays.
    fixed: usize,
    /// In the text area.
    finger: (f32, f32),
    /// Scrolls until dropped, while the finger is close to an edge.
    scrolling: Option<Task<()>>,
}

/// Where the text was in a frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Placed {
    scroll: f32,
    revision: u64,
    area: Bounds<Pixels>,
    has_keyboard: bool,
}

impl EditorView {
    /// Whether a point in the window is over the text and not over a button or a note.
    pub fn is_over_text(&self, x: f32, y: f32) -> bool {
        let (x, y) = self.local(point(px(x), px(y)));
        let (width, height) = self.editor.borrow().size();
        (0.0..width).contains(&x) && (0.0..height).contains(&y)
    }

    pub fn row_beside(&self, offset: usize, before: bool) -> Option<Row> {
        let mut editor = self.editor.borrow_mut();
        let at = editor.utf16_to_bytes(&(offset..offset)).start;
        let (row, text_end) = editor.row_beside(at, before)?;
        Some(Row {
            range: editor.bytes_to_utf16(&row),
            text_end: editor.bytes_to_utf16(&(text_end..text_end)).start,
        })
    }

    /// Gives the text the keyboard, as the first touch on it should.
    pub fn take_keyboard(&mut self, x: f32, y: f32, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
            let (x, y) = self.local(point(px(x), px(y)));
            self.editor.borrow_mut().click(x, y, 1, false);
            self.editor.borrow_mut().end_drag();
            self.changed(window, cx);
        }
        // Dragging down hides the keyboard, and GPUI then keeps it hidden until asked.
        window.request_virtual_keyboard();
    }

    /// Keeps the cursor in view when the keyboard takes part of the screen.
    pub(super) fn make_room_for_keyboard(&self, height: f32) {
        let mut editor = self.editor.borrow_mut();
        if height < editor.size().1 {
            editor.reveal_cursor();
        }
    }

    /// UIKit draws the cursor and selection over the text, and can't tell when GPUI scrolls.
    pub(super) fn keep_system_text_in_place(&mut self, window: &Window, cx: &Context<Self>) {
        let Some(system_text) = self.system_text.clone() else {
            return;
        };
        let editor = self.editor.borrow();
        let (width, height) = editor.size();
        let placed = Placed {
            scroll: editor.scroll(),
            revision: editor.revision(),
            area: Bounds::new(self.origin.get(), size(px(width), px(height))),
            has_keyboard: system_text.has_keyboard(),
        };
        if placed == self.placed {
            return;
        }
        let scrolled = placed.scroll - self.placed.scroll;
        // UIKit read the selection before the text had the keyboard, and found none.
        let got_keyboard = placed.has_keyboard && !self.placed.has_keyboard;
        self.placed = placed;

        let focus = self.focus.clone();
        cx.spawn_in(window, async move |_, cx| {
            if got_keyboard {
                cx.update(|window, _| window.notify_text_input_changed(&focus))
                    .ok();
            }
            let Bounds { origin, size } = placed.area;
            let area = CGRect::new(
                CGPoint::new(f64::from(origin.x), f64::from(origin.y)),
                CGSize::new(f64::from(size.width), f64::from(size.height)),
            );
            system_text.text_moved(area, f64::from(scrolled));
        })
        .detach();
    }

    /// UIKit moves the selection with the handle but leaves scrolling to a scroll view, which GPUI
    /// doesn't have.
    pub fn handle_dragged(&mut self, finger: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let Some((x, y)) = finger else {
            self.handle = None;
            return;
        };
        let (x, y) = self.local(point(px(x), px(y)));
        let mut editor = self.editor.borrow_mut();
        let height = editor.size().1;
        let (fixed, scrolling) = match self.handle.take() {
            Some(handle) => (handle.fixed, handle.scrolling),
            None => (editor.far_end(x, y), None),
        };
        let at_edge = y < EDGE || y > height - EDGE;
        let scrolling = at_edge.then(|| {
            scrolling.unwrap_or_else(|| {
                cx.spawn(async move |this, cx| {
                    while this.update(cx, Self::scroll_at_edge).is_ok() {
                        cx.background_executor().timer(EDGE_PAUSE).await;
                    }
                })
            })
        });
        self.handle = Some(Handle {
            fixed,
            finger: (x, y),
            scrolling,
        });
    }

    fn scroll_at_edge(&mut self, cx: &mut Context<Self>) {
        let Some(Handle {
            fixed,
            finger: (x, y),
            ..
        }) = self.handle
        else {
            return;
        };
        let mut editor = self.editor.borrow_mut();
        let height = editor.size().1;
        let past = if y < EDGE {
            -EDGE_STEP
        } else {
            height + EDGE_STEP
        };
        editor.drag_from(fixed);
        editor.drag_to(x, past);
        editor.end_drag();
        cx.notify();
    }

    pub fn edit_menu(&mut self, command: EditCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            EditCommand::Cut => self.cut(&Cut, window, cx),
            EditCommand::Copy => self.copy(&Copy, window, cx),
            EditCommand::Paste => self.paste_text(&Paste, window, cx),
            EditCommand::Select => {
                self.editor.borrow_mut().select_word();
                self.changed(window, cx);
            }
            EditCommand::SelectAll => {
                self.editor.borrow_mut().select_all();
                self.changed(window, cx);
            }
        }
    }

    /// The text between a bar at the top and the keyboard.
    pub(super) fn phone_page(
        &mut self,
        text: TextDiv,
        notice: Option<Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let insets = window.insets().effective();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(PAGE))
            .text_color(rgb(TEXT))
            .text_size(px(15.0))
            .line_height(px(NOTE_LINE))
            .pt(insets.top + px(BAR))
            .pb(insets.bottom)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(text)
                    .children(self.detached_list()),
            )
            .children(self.note_at_cursor())
            // Drawn last, to cover text that scrolls under it.
            .child(self.bar(insets.top, cx))
            .children(notice.map(|notice| {
                let bar = self.notice_bar(&notice, cx);
                let top = insets.top + px(BAR);
                div().absolute().top(top).left_0().right_0().child(bar)
            }))
    }

    fn bar(&self, inset: Pixels, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        fn button<F>(
            label: &'static str,
            cx: &mut Context<EditorView>,
            run: F,
        ) -> impl IntoElement + use<F>
        where
            F: Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) + 'static,
        {
            div()
                .id(label)
                .role(Role::Button)
                .aria_label(label)
                .h_full()
                .px_2()
                .flex()
                .items_center()
                .text_color(rgb(CURSOR))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
        }
        fn change(
            run: fn(&mut Editor),
        ) -> impl Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) {
            move |this, window, cx| {
                run(&mut this.editor.borrow_mut());
                this.changed(window, cx);
            }
        }
        let undo = |editor: &mut Editor| {
            editor.undo();
        };
        let redo = |editor: &mut Editor| {
            editor.redo();
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .pt(inset)
            .h(inset + px(BAR))
            .px_2()
            .flex()
            .items_center()
            .bg(rgb(PAGE))
            .border_b_1()
            .border_color(rgb(0xE6E0D2))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl_2()
                    .truncate()
                    .child(self.title.clone()),
            )
            .child(button("Undo", cx, change(undo)))
            .child(button("Redo", cx, change(redo)))
            .child(button("Save", cx, change(Editor::save)))
            .child(button("Hide", cx, |_, window, _| {
                window.dismiss_virtual_keyboard();
            }))
    }

    /// The comment on the passage that the cursor is in. There is no margin to show it in.
    fn note_at_cursor(&self) -> Option<impl IntoElement + use<>> {
        let editor = self.editor.borrow();
        let at = editor.head().offset;
        let mut comments = editor.attached_comments();
        let (_, body, range) = comments.find(|(_, _, range)| range.contains(&at))?;
        let label = a11y::comment_label(body, &editor.text()[range]);
        let note = div()
            .id("note")
            .role(Role::Comment)
            .aria_label(label)
            .mx_3()
            .my_2()
            .p_3()
            .rounded_lg()
            .bg(gpui::white())
            .border_1()
            .border_color(rgb(0xDDD3BF))
            .child(
                div()
                    .pl_3()
                    .border_l_2()
                    .border_color(rgb(0xE3C36F))
                    .child(body.to_owned()),
            );
        Some(note)
    }
}
