use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId,
    InspectorElementId, InteractiveElement as _, IntoElement, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, Role,
    ShapedLine, SharedString, StatefulInteractiveElement as _, Style, Styled as _, TextAlign,
    TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill, font, point,
    prelude::FluentBuilder as _, px, relative, size,
};
use pliny_editor::{Copy, Cut, Paste, PasteAndMatchStyle, SelectAll};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::bars::WindowTokens;

const KEY_CONTEXT: &str = "TextField";

actions!(
    text_field,
    [
        Backspace,
        Delete,
        DeleteWordBefore,
        DeleteToStart,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectToHome,
        SelectToEnd,
        ShowCharacterPalette,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("shift-backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("alt-backspace", DeleteWordBefore, context),
        KeyBinding::new("cmd-backspace", DeleteToStart, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("alt-left", WordLeft, context),
        KeyBinding::new("alt-right", WordRight, context),
        KeyBinding::new("alt-shift-left", SelectWordLeft, context),
        KeyBinding::new("alt-shift-right", SelectWordRight, context),
        KeyBinding::new("cmd-left", Home, context),
        KeyBinding::new("cmd-right", End, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("up", Home, context),
        KeyBinding::new("down", End, context),
        KeyBinding::new("cmd-shift-left", SelectToHome, context),
        KeyBinding::new("cmd-shift-right", SelectToEnd, context),
        KeyBinding::new("cmd-a", SelectAll, context),
        KeyBinding::new("cmd-c", Copy, context),
        KeyBinding::new("cmd-x", Cut, context),
        KeyBinding::new("cmd-v", Paste, context),
        KeyBinding::new("cmd-alt-shift-v", PasteAndMatchStyle, context),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, context),
    ]);
}

/// A line of plain text that the writer types in, such as what to find.
pub(crate) struct TextField {
    focus: FocusHandle,
    text: String,
    /// In bytes. Both ends are on character boundaries.
    selected: Range<usize>,
    /// Whether the cursor is at the start of the selection.
    is_reversed: bool,
    /// Text from an input method that isn't finished.
    marked: Option<Range<usize>>,
    label: SharedString,
    /// Whether it takes the place of a name in a row of the sidebar, and is as high as one line
    /// of it.
    is_in_row: bool,
    tokens: WindowTokens,
    last_line: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// How far the text is moved left so that the cursor shows.
    scrolled: Pixels,
    is_selecting: bool,
}

/// The writer changed the finished text.
pub(crate) struct Changed;

impl EventEmitter<Changed> for TextField {}

impl TextField {
    pub fn new(label: &'static str, tokens: WindowTokens, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            text: String::new(),
            selected: 0..0,
            is_reversed: false,
            marked: None,
            label: label.into(),
            is_in_row: false,
            tokens,
            last_line: None,
            last_bounds: None,
            scrolled: px(0.),
            is_selecting: false,
        }
    }

    /// A field that takes the place of a name in a row of the sidebar.
    pub fn in_row(label: &'static str, tokens: WindowTokens, cx: &mut Context<Self>) -> Self {
        Self {
            is_in_row: true,
            ..Self::new(label, tokens, cx)
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text without what an input method hasn't finished.
    pub fn finished_text(&self) -> String {
        let unfinished = self.marked.clone().unwrap_or(0..0);
        let before = self.text.get(..unfinished.start).unwrap_or("");
        let after = self.text.get(unfinished.end..).unwrap_or("");
        [before, after].concat()
    }

    pub fn set_tokens(&mut self, tokens: WindowTokens, cx: &mut Context<Self>) {
        self.tokens = tokens;
        cx.notify();
    }

    /// Puts in other text, all of it selected. This isn't a change of the writer's.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.text = single_line(text);
        self.marked = None;
        self.select_all_text(cx);
    }

    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected = 0..self.text.len();
        self.is_reversed = false;
        cx.notify();
    }

    /// Selects the word at an offset, or the space or punctuation there, as a double-click does.
    fn select_word_at(&mut self, offset: usize, cx: &mut Context<Self>) {
        let mut pieces = self.text.split_word_bound_indices();
        let piece = pieces.find(|(start, piece)| offset < start + piece.len());
        let last = self.text.split_word_bound_indices().next_back();
        if let Some((start, piece)) = piece.or(last) {
            self.selected = start..start + piece.len();
            self.is_reversed = false;
            cx.notify();
        }
    }

    fn cursor(&self) -> usize {
        if self.is_reversed {
            self.selected.start
        } else {
            self.selected.end
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected = offset..offset;
        self.is_reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.is_reversed {
            self.selected.start = offset;
        } else {
            self.selected.end = offset;
        }
        if self.selected.end < self.selected.start {
            self.is_reversed = !self.is_reversed;
            self.selected = self.selected.end..self.selected.start;
        }
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        let mut graphemes = self.text.grapheme_indices(true).rev();
        let before = graphemes.find(|(index, _)| *index < offset);
        before.map_or(0, |(index, _)| index)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        let mut graphemes = self.text.grapheme_indices(true);
        let after = graphemes.find(|(index, _)| *index > offset);
        after.map_or(self.text.len(), |(index, _)| index)
    }

    fn words(&self) -> impl DoubleEndedIterator<Item = Range<usize>> + '_ {
        let pieces = self.text.split_word_bound_indices();
        let words = pieces.filter(|(_, piece)| piece.chars().any(char::is_alphanumeric));
        words.map(|(start, word)| start..start + word.len())
    }

    fn word_start_before(&self, offset: usize) -> usize {
        let mut words = self.words().rev();
        words
            .find(|word| word.start < offset)
            .map_or(0, |word| word.start)
    }

    fn word_end_after(&self, offset: usize) -> usize {
        let mut words = self.words();
        let word = words.find(|word| word.end > offset);
        word.map_or(self.text.len(), |word| word.end)
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.move_to(self.previous_boundary(self.cursor()), cx);
        } else {
            self.move_to(self.selected.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.move_to(self.next_boundary(self.cursor()), cx);
        } else {
            self.move_to(self.selected.end, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor()), cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.word_start_before(self.cursor()), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.word_end_after(self.cursor()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.word_start_before(self.cursor()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.word_end_after(self.cursor()), cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.text.len(), cx);
    }

    fn select_to_home(&mut self, _: &SelectToHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_to_end(&mut self, _: &SelectToEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.text.len(), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.select_all_text(cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.select_to(self.previous_boundary(self.cursor()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.select_to(self.next_boundary(self.cursor()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_word_before(
        &mut self,
        _: &DeleteWordBefore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.is_empty() {
            self.select_to(self.word_start_before(self.cursor()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.select_to(0, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        let text = self.text.get(self.selected.clone())?;
        (!text.is_empty()).then(|| text.to_string())
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_plain_text(window, cx);
    }

    fn paste_and_match_style(
        &mut self,
        _: &PasteAndMatchStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.paste_plain_text(window, cx);
    }

    fn paste_plain_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &single_line(&text), window, cx);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.is_selecting = true;
        let offset = self.offset_at(event.position);
        if event.modifiers.shift {
            self.select_to(offset, cx);
        } else if event.click_count >= 3 {
            self.select_all_text(cx);
        } else if event.click_count == 2 {
            self.select_word_at(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.offset_at(event.position), cx);
        }
    }

    fn offset_at(&self, place: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_line.as_ref()) else {
            return 0;
        };
        let offset = line.closest_index_for_x(place.x - bounds.left() + self.scrolled);
        offset.min(self.text.len())
    }

    fn to_offset(&self, utf16: usize) -> usize {
        let mut offset = 0;
        let mut counted = 0;
        for character in self.text.chars() {
            if counted >= utf16 {
                break;
            }
            counted += character.len_utf16();
            offset += character.len_utf8();
        }
        offset
    }

    fn to_utf16(&self, offset: usize) -> usize {
        let before = self.text.get(..offset).unwrap_or(&self.text);
        before.encode_utf16().count()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_offset(range.start)..self.to_offset(range.end)
    }

    /// Puts text in place of a range, which is always on character boundaries.
    fn put(&mut self, range: &Range<usize>, text: &str) -> Option<usize> {
        let before = self.text.get(..range.start)?;
        let after = self.text.get(range.end..)?;
        self.text = [before, text, after].concat();
        Some(range.start)
    }
}

/// A field holds one line, so line breaks become spaces.
fn single_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range);
        actual.replace(self.range_to_utf16(&range));
        self.text.get(range).map(String::from)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected),
            reversed: self.is_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = self.range_from_utf16(&range);
        self.is_reversed = false;
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.emit(Changed);
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.range_from_utf16(&range))
            .or(self.marked.clone())
            .unwrap_or(self.selected.clone());
        let text = single_line(text);
        if let Some(start) = self.put(&range, &text) {
            let end = start + text.len();
            self.selected = end..end;
            self.is_reversed = false;
            self.marked = None;
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.range_from_utf16(&range))
            .or(self.marked.clone())
            .unwrap_or(self.selected.clone());
        let text = single_line(text);
        let finished = self.finished_text();
        let Some(start) = self.put(&range, &text) else {
            return;
        };
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        if self.finished_text() != finished {
            cx.emit(Changed);
        }
        let start_utf16 = self.to_utf16(start);
        let length_utf16 = text.encode_utf16().count();
        self.selected = match selected {
            Some(selected) => self.range_from_utf16(
                &(start_utf16 + selected.start.min(length_utf16)
                    ..start_utf16 + selected.end.min(length_utf16)),
            ),
            None => start + text.len()..start + text.len(),
        };
        self.is_reversed = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_line.as_ref()?;
        let range = self.range_from_utf16(&range);
        let left = bounds.left() - self.scrolled;
        Some(Bounds::from_corners(
            point(left + line.x_for_index(range.start), bounds.top()),
            point(left + line.x_for_index(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        place: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let offset = self.offset_at(place);
        Some(self.to_utf16(offset))
    }
}

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        let is_focused = self.focus.is_focused(window);
        div()
            .id(self.label.clone())
            .debug_selector({
                let label = self.label.clone();
                move || format!("field {label}")
            })
            .role(Role::TextInput)
            .aria_label(self.label.clone())
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_before))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_to_home))
            .on_action(cx.listener(Self::select_to_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::paste_and_match_style))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .flex()
            .items_center()
            .w_full()
            .map(|field| {
                if self.is_in_row {
                    field.h(tokens.sidebar_line_height).px(tokens.sidebar_gap)
                } else {
                    field.h(tokens.button_height).px(tokens.field_padding)
                }
            })
            .rounded(tokens.corner)
            .bg(tokens.page)
            .border(tokens.line_width)
            .border_color(if is_focused {
                tokens.focus_line
            } else {
                tokens.control_line
            })
            .overflow_hidden()
            .child(FieldText(cx.entity()))
    }
}

/// Draws the text of a field, with its selection and cursor, and takes input from the keyboard.
struct FieldText(Entity<TextField>);

struct Drawn {
    line: ShapedLine,
    scrolled: Pixels,
}

impl Element for FieldText {
    type RequestLayoutState = ();
    type PrepaintState = Option<Drawn>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let field = self.0.read(cx);
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = (field.tokens.text_size * field.tokens.field_line_height).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let field = self.0.read(cx);
        let tokens = &field.tokens;
        let run = TextRun {
            len: field.text.len(),
            font: font(tokens.font.clone()),
            color: tokens.text,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match &field.marked {
            Some(marked) => {
                let underline = UnderlineStyle {
                    color: Some(tokens.text),
                    thickness: tokens.line_width,
                    wavy: false,
                };
                let lengths = [
                    (marked.start, None),
                    (marked.len(), Some(underline)),
                    (field.text.len().saturating_sub(marked.end), None),
                ];
                let runs = lengths.into_iter().filter(|(length, _)| *length > 0);
                let runs = runs.map(|(len, underline)| TextRun {
                    len,
                    underline,
                    ..run.clone()
                });
                runs.collect()
            }
            None => vec![run],
        };
        let text: SharedString = field.text.clone().into();
        let line = window
            .text_system()
            .shape_line(text, tokens.text_size, &runs, None);
        let cursor = line.x_for_index(field.cursor());
        let room = bounds.size.width - tokens.cursor_width;
        let mut scrolled = field.scrolled.min((line.width() - room).max(px(0.)));
        if cursor - scrolled > room {
            scrolled = cursor - room;
        } else if cursor < scrolled {
            scrolled = cursor;
        }
        Some(Drawn { line, scrolled })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        drawn: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(Drawn { line, scrolled }) = drawn.take() else {
            return;
        };
        let field = self.0.read(cx);
        let focus = field.focus.clone();
        let tokens = field.tokens.clone();
        let (selected, cursor) = (field.selected.clone(), field.cursor());
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        let left = bounds.left() - scrolled;
        if !selected.is_empty() {
            let from = point(left + line.x_for_index(selected.start), bounds.top());
            let to = point(left + line.x_for_index(selected.end), bounds.bottom());
            window.paint_quad(fill(Bounds::from_corners(from, to), tokens.selection));
        }
        let height = bounds.size.height;
        let origin = point(left, bounds.top());
        if let Err(error) = line.paint(origin, height, TextAlign::Left, None, window, cx) {
            eprintln!("A text field can't show its text: {error:#}");
        }
        if focus.is_focused(window) && selected.is_empty() {
            let place = point(left + line.x_for_index(cursor), bounds.top());
            let cursor = Bounds::new(place, size(tokens.cursor_width, height));
            window.paint_quad(fill(cursor, tokens.writer));
        }
        self.0.update(cx, |field, _| {
            field.last_line = Some(line);
            field.last_bounds = Some(bounds);
            field.scrolled = scrolled;
        });
    }
}
