use std::{cell::RefCell, fmt, ops::Range, rc::Rc, sync::Arc};

use gpui::{
    AccessibleAction, Action, App, Bounds, ClipboardItem, Context, CursorStyle, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyBinding, MouseButton,
    ParentElement as _, Pixels, Render, Role, ScrollEvent, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, accesskit::ActionData, actions, div, point, px,
};
use pliny_doc::{
    BlockFormat, Command, Document, EditError, Format, Insertion, Mark, Outcome, ParagraphStyle,
    Position, ScreenPosition, Search, Selection, Substitutions, View, ViewMode, Viewpoint,
};

use crate::{
    accessibility::TextRuns,
    editor_element::EditorElement,
    frame::{Anchor, Frame, Held, Place, RowStart},
    layout::TextLayout,
    moving::{DeleteTo, Direction, Dragging, Move, ScrollTo},
    piece::{Pictures, Unfinished, piece_around},
    tokens::Tokens,
};

/// The key context of the text.
pub const KEY_CONTEXT: &str = "Editor";

/// Runs a command on the draft.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = editor, no_json)]
pub struct RunCommand(pub Command);

actions!(
    editor,
    [
        /// Puts the selection on the clipboard as markdown.
        Copy,
        /// Copies the selection and deletes it.
        Cut,
        Paste,
        /// Pastes the plain text, without the formatting that another app copied.
        PasteAndMatchStyle,
        SelectAll,
        /// Hides the symbols, or shows them faded.
        SwitchView,
    ]
);

/// What the writer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The draft has other text. Unfinished text from an input method isn't part of it.
    TextChanged,
    /// The cursor or selection moved without a change to the text.
    CursorMoved,
    /// The symbols show or hide now, or the next letter gets other formatting. The text and the
    /// selection are the same.
    ViewpointChanged,
}

/// Something the writer needs to know.
#[derive(Debug)]
pub enum Problem {
    CannotFormat,
    CannotDelete,
    CannotPaste,
    NoLink,
    NoTask,
    CannotEdit(EditError),
    CannotDraw(anyhow::Error),
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CannotFormat => formatter.write_str("Markdown can't format this selection"),
            Self::CannotDelete => {
                formatter.write_str("Markdown can't write what this would leave behind")
            }
            Self::CannotPaste => formatter.write_str("Markdown can't write this text here"),
            Self::NoLink => formatter.write_str("There's no link here"),
            Self::NoTask => formatter.write_str("There's no task here"),
            Self::CannotEdit(error) => write!(formatter, "Nothing changed: {error}"),
            Self::CannotDraw(error) => write!(formatter, "Some of the page can't show: {error}"),
        }
    }
}

/// Text that something else points at, such as a finding or a comment. It follows edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passage {
    pub section: usize,
    /// Bytes in the section's source.
    pub range: Range<usize>,
    pub look: PassageLook,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassageLook {
    Tint,
    Underline,
    Wavy,
    Grey,
    /// The text's own color behind it, and the page's for its letters.
    Inverted,
}

/// Where the writer is in a draft.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorPlace {
    pub selection: Selection,
    /// The start of the first paragraph, or other piece, that can be seen.
    pub page: Position,
    /// How far that is below the top of the editor.
    pub page_top: Pixels,
}

/// How far text shows past the editor's own edges, where nothing else is in front of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reach {
    pub above: Pixels,
    pub below: Pixels,
}

/// Shows a document and lets the writer edit it.
pub struct Editor {
    document: Document,
    pub(crate) viewpoint: Viewpoint,
    /// What the writer selected. The viewpoint's selection can be larger, to take in a whole code
    /// block or table.
    pub(crate) chosen: Selection,
    sections: Vec<Section>,
    /// In order of where they start, for finding the ones in a piece quickly.
    pub(crate) passages: Vec<Passage>,
    /// How many bytes the longest passage covers.
    pub(crate) longest_passage: usize,
    pub(crate) tokens: Rc<Tokens>,
    pub(crate) pictures: Pictures,
    pub(crate) layout: TextLayout,
    pub(crate) focus: FocusHandle,
    pub(crate) anchor: Anchor,
    pub(crate) held: Option<Held>,
    pub(crate) frame: Option<Frame>,
    /// Whether the text is still what the frame shows.
    pub(crate) is_frame_current: bool,
    pub(crate) should_show_cursor: bool,
    /// Where the page scrolls to when it shows the cursor, if that's not the head of the selection.
    pub(crate) shown_place: Option<Position>,
    /// The task whose check box the mouse went down on. Letting go on the same box ticks it.
    pub(crate) pressed_task: Option<Position>,
    /// How far down from the top something floats over the text. The cursor is kept below it, and
    /// the start of the draft can be scrolled down to it.
    pub(crate) top_inset: Pixels,
    /// Where text wraps, one offset is both the end of a row and the start of the next. This says
    /// the cursor is at the end.
    pub(crate) is_at_row_end: bool,
    /// Where up and down try to stay, from the left of the window.
    pub(crate) column_x: Option<Pixels>,
    pub(crate) dragging: Option<Dragging>,
    /// Where the editor is in the window.
    pub(crate) bounds: Bounds<Pixels>,
    reach: Reach,
    pub(crate) composition: Option<Composition>,
    pub(crate) text_runs: Rc<RefCell<TextRuns>>,
}

struct Section {
    text: String,
    view: Option<Arc<View>>,
}

/// Text from an input method, such as Japanese that isn't converted yet.
pub(crate) struct Composition {
    pub text: String,
    /// The part the input method has selected, in bytes.
    pub selected: Range<usize>,
    pub replacing: Option<Replacing>,
}

/// The draft with the selected text that a composition is about to replace.
///
/// The editor shows a copy without that text until the composition ends.
pub(crate) struct Replacing {
    document: Document,
    viewpoint: Viewpoint,
    chosen: Selection,
    passages: Vec<Passage>,
    anchor: Anchor,
}

/// Replaces a range of the old text with a number of new bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replaced {
    range: Range<usize>,
    length: usize,
}

/// Adds the editor's keys. Call it once.
pub fn bind_keys(cx: &mut App) {
    fn bind(keys: &'static str, action: impl Action) -> KeyBinding {
        KeyBinding::new(keys, action, Some(KEY_CONTEXT))
    }
    let run = |keys, command| bind(keys, RunCommand(command));
    let block = |keys, format| run(keys, Command::Block(format));
    cx.bind_keys([
        run("enter", Command::NewLine),
        run("shift-enter", Command::LineBreak),
        run("alt-enter", Command::NewLine),
        run("alt-shift-enter", Command::NewLine),
        run("ctrl-enter", Command::LineBreak),
        run("ctrl-shift-enter", Command::LineBreak),
        run("tab", Command::Indent),
        run("shift-tab", Command::Outdent),
        run("cmd-z", Command::Undo),
        run("cmd-shift-z", Command::Redo),
        bind("cmd-x", Cut),
        bind("cmd-c", Copy),
        bind("cmd-v", Paste),
        bind("cmd-alt-shift-v", PasteAndMatchStyle),
        bind("cmd-a", SelectAll),
        run("cmd-b", Command::Format(Format::Bold)),
        run("cmd-i", Command::Format(Format::Italic)),
        run("cmd-shift-x", Command::Format(Format::Strikethrough)),
        run("cmd-e", Command::Format(Format::Code)),
        block("cmd-alt-0", BlockFormat::Paragraph),
        block("cmd-alt-1", BlockFormat::Heading(1)),
        block("cmd-alt-2", BlockFormat::Heading(2)),
        block("cmd-alt-3", BlockFormat::Heading(3)),
        block("cmd-alt-4", BlockFormat::Heading(4)),
        block("cmd-alt-5", BlockFormat::Heading(5)),
        block("cmd-alt-6", BlockFormat::Heading(6)),
        block("cmd-shift-l", BlockFormat::TaskList),
        run("cmd-shift-u", Command::ToggleDone),
        run("cmd-alt-c", Command::Insert(Insertion::CodeBlock)),
        bind("cmd-/", SwitchView),
        bind("home", ScrollTo::DraftStart),
        bind("end", ScrollTo::DraftEnd),
    ]);
    // Shift can still be down from the capital that was typed before.
    for (keys, with_shift, command) in [
        ("backspace", "shift-backspace", Command::Backspace),
        ("delete", "shift-delete", Command::Delete),
        (
            "alt-backspace",
            "alt-shift-backspace",
            Command::DeleteWordBefore,
        ),
        ("alt-delete", "alt-shift-delete", Command::DeleteWordAfter),
        ("ctrl-backspace", "ctrl-shift-backspace", Command::Backspace),
        ("ctrl-h", "ctrl-shift-h", Command::Backspace),
        ("ctrl-d", "ctrl-shift-d", Command::Delete),
    ] {
        cx.bind_keys([run(keys, command.clone()), run(with_shift, command)]);
    }
    cx.bind_keys([
        bind("cmd-backspace", DeleteTo::RowStart),
        bind("cmd-shift-backspace", DeleteTo::RowStart),
        bind("ctrl-k", DeleteTo::ParagraphEnd),
        bind("ctrl-shift-k", DeleteTo::ParagraphEnd),
    ]);
    // A Mac says which character Shift and a digit type, and not which digit it was. These are the
    // characters on a US keyboard. A menu shows the first of two bindings.
    cx.bind_keys([
        block("cmd-shift-7", BlockFormat::NumberedList),
        block("cmd-&", BlockFormat::NumberedList),
        block("cmd-shift-8", BlockFormat::BulletedList),
        block("cmd-*", BlockFormat::BulletedList),
        block("cmd-shift-9", BlockFormat::Quote),
        block("cmd-(", BlockFormat::Quote),
    ]);
    let moves = [
        ("left", "shift-left", Direction::Left),
        ("right", "shift-right", Direction::Right),
        ("up", "shift-up", Direction::Up),
        ("down", "shift-down", Direction::Down),
        ("cmd-left", "cmd-shift-left", Direction::RowStart),
        ("cmd-right", "cmd-shift-right", Direction::RowEnd),
        ("alt-left", "alt-shift-left", Direction::WordBefore),
        ("alt-right", "alt-shift-right", Direction::WordAfter),
        ("alt-up", "alt-shift-up", Direction::ParagraphAbove),
        ("alt-down", "alt-shift-down", Direction::ParagraphBelow),
        ("cmd-up", "cmd-shift-up", Direction::DraftStart),
        ("cmd-down", "cmd-shift-down", Direction::DraftEnd),
        ("pageup", "shift-pageup", Direction::PageUp),
        ("pagedown", "shift-pagedown", Direction::PageDown),
        ("ctrl-a", "ctrl-shift-a", Direction::ParagraphStart),
        ("ctrl-e", "ctrl-shift-e", Direction::ParagraphEnd),
        ("ctrl-f", "ctrl-shift-f", Direction::Right),
        ("ctrl-b", "ctrl-shift-b", Direction::Left),
        ("ctrl-n", "ctrl-shift-n", Direction::Down),
        ("ctrl-p", "ctrl-shift-p", Direction::Up),
    ];
    let step = |keys: &'static str, direction, selects| bind(keys, Move { direction, selects });
    for (keys, with_shift, direction) in moves {
        cx.bind_keys([
            step(keys, direction, false),
            step(with_shift, direction, true),
        ]);
    }
    cx.bind_keys([
        step("shift-home", Direction::DraftStart, true),
        step("shift-end", Direction::DraftEnd, true),
    ]);
}

impl Editor {
    pub fn new(
        document: Document,
        mode: ViewMode,
        tokens: Tokens,
        pictures: Pictures,
        cx: &mut Context<Self>,
    ) -> Self {
        let tokens = Rc::new(tokens);
        let anchor = Anchor::start(&tokens);
        let selection = Selection::cursor(anchor.position);
        let mut editor = Self {
            viewpoint: Viewpoint::new(&document, selection, mode),
            document,
            chosen: selection,
            sections: Vec::new(),
            passages: Vec::new(),
            longest_passage: 0,
            layout: TextLayout::new(tokens.clone()),
            tokens,
            pictures,
            focus: cx.focus_handle(),
            anchor,
            held: None,
            frame: None,
            is_frame_current: false,
            should_show_cursor: false,
            shown_place: None,
            pressed_task: None,
            top_inset: px(0.),
            is_at_row_end: false,
            column_x: None,
            dragging: None,
            bounds: Bounds::default(),
            reach: Reach::default(),
            composition: None,
            text_runs: Rc::default(),
        };
        editor.read_sections(cx);
        editor
    }

    /// The draft, without any text from an input method that isn't finished.
    pub fn document(&self) -> &Document {
        self.replacing()
            .map_or(&self.document, |replacing| &replacing.document)
    }

    pub fn viewpoint(&self) -> &Viewpoint {
        self.replacing()
            .map_or(&self.viewpoint, |replacing| &replacing.viewpoint)
    }

    /// Whether there's unfinished text from an input method.
    pub fn is_composing(&self) -> bool {
        self.composition.is_some()
    }

    /// Whether the writer is selecting with the mouse, and hasn't let go of the button yet.
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    /// Where the editor is in the window.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    /// Lets text show past the editor's edges, and take clicks there. It moves nothing, because
    /// the editor's own edges still decide where the text is. The caller draws the window again.
    pub fn set_reach(&mut self, reach: Reach) {
        self.reach = reach;
    }

    pub(crate) fn has_reach(&self) -> bool {
        self.reach != Reach::default()
    }

    /// Where text shows, in a part of the window that the editor could have to itself.
    pub(crate) fn reached(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let Reach { above, below } = self.reach;
        Bounds::from_corners(
            bounds.origin - point(px(0.), above),
            bounds.bottom_right() + point(px(0.), below),
        )
    }

    pub fn writer_place(&self) -> EditorPlace {
        let (selection, anchor) = self
            .replacing()
            .map_or((self.chosen, self.anchor), |it| (it.chosen, it.anchor));
        EditorPlace {
            selection,
            page: anchor.position,
            page_top: anchor.top,
        }
    }

    /// Goes back to a place from an earlier session. The text can be different since then, so this
    /// goes to the nearest place that the cursor can go to. It doesn't count as a move of the
    /// writer's, and emits no `EditorEvent`.
    pub fn go_back_to(&mut self, place: EditorPlace, cx: &mut Context<Self>) {
        let nearest = |editor: &mut Self| {
            Ok((
                Selection {
                    anchor: editor.nearest_place(place.selection.anchor)?,
                    head: editor.nearest_place(place.selection.head)?,
                },
                editor.nearest_place(place.page)?,
            ))
        };
        let (chosen, page) = match nearest(self) {
            Ok(places) => places,
            Err(error) => {
                cx.emit(Problem::CannotEdit(error));
                return;
            }
        };
        self.chosen = chosen;
        self.anchor = Anchor {
            position: page,
            top: place.page_top,
        };
        self.viewpoint.select(&self.document, self.chosen);
        self.is_frame_current = false;
        self.should_show_cursor = false;
        cx.notify();
    }

    /// The start of the character at a position, or a place beside what's hidden there.
    fn nearest_place(&mut self, position: Position) -> Result<Position, EditError> {
        let section = position.section.min(self.sections.len().saturating_sub(1));
        let text = self.section_text(section);
        let mut offset = position.offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let mut place = Position { section, offset };
        let start = self.document.previous_character(place)?;
        if self.document.next_character(start)? > place {
            place = start;
        }
        let before = self.document.previous_character(place)?;
        let after = self.document.next_character(place)?;
        let screen = self.screen_position(place);
        let is_beside_shown = [before, after]
            .into_iter()
            .any(|beside| beside == place || self.screen_position(beside) != screen);
        if is_beside_shown {
            return Ok(place);
        }
        let view = self.view(section);
        let shown = view.and_then(|view| view.source_offset(screen?));
        Ok(shown.map_or(place, |offset| Position { section, offset }))
    }

    pub fn passages(&self) -> &[Passage] {
        self.replacing()
            .map_or(&self.passages, |replacing| &replacing.passages)
    }

    pub fn set_top_inset(&mut self, inset: Pixels, cx: &mut Context<Self>) {
        if self.top_inset != inset {
            self.top_inset = inset;
            cx.notify();
        }
    }

    pub fn set_passages(&mut self, mut passages: Vec<Passage>, cx: &mut Context<Self>) {
        passages.sort_by_key(|passage| (passage.section, passage.range.start));
        self.passages = passages;
        let composition = self.composition.as_mut();
        if let Some(replacing) = composition.and_then(|it| it.replacing.as_mut()) {
            replacing.passages = self.passages.clone();
            let cursor = replacing.viewpoint.selection().start();
            for (index, section) in self.sections.iter().enumerate() {
                if let Some(text) = replacing.document.section_text(index) {
                    let cursor = offset_in(cursor, index);
                    let changes = changes(&text, &section.text, cursor);
                    move_passages(&mut self.passages, index, &changes);
                }
            }
        }
        self.measure_passages();
        cx.notify();
    }

    fn replacing(&self) -> Option<&Replacing> {
        self.composition.as_ref()?.replacing.as_ref()
    }

    /// What typing in prose puts in place of some keys from now on, such as curly quotes.
    pub fn set_substitutions(&mut self, substitutions: Arc<Substitutions>) {
        if let Some(replacing) = self
            .composition
            .as_mut()
            .and_then(|it| it.replacing.as_mut())
        {
            replacing.viewpoint.set_substitutions(substitutions.clone());
        }
        self.viewpoint.set_substitutions(substitutions);
    }

    /// What finding and replacing look for from now on.
    pub fn set_search(&mut self, search: Arc<Search>) {
        if let Some(replacing) = self
            .composition
            .as_mut()
            .and_then(|it| it.replacing.as_mut())
        {
            replacing.viewpoint.set_search(search.clone());
        }
        self.viewpoint.set_search(search);
    }

    /// Changes how the draft looks. The cursor, undo and unfinished text from an input method stay
    /// as they are. The row with the cursor stays in its place, or the first one if that can't be
    /// seen.
    pub fn set_tokens(&mut self, tokens: Tokens, cx: &mut Context<Self>) {
        self.hold_row();
        self.tokens = Rc::new(tokens);
        self.layout.set_tokens(self.tokens.clone());
        self.is_frame_current = false;
        cx.notify();
    }

    /// Hides the markdown symbols or fades them. What `set_tokens` keeps stays here too.
    pub fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if mode == self.viewpoint.mode() {
            return;
        }
        self.hold_row();
        let command = Command::View(mode);
        self.act(cx, |editor, cx| {
            let composition = editor.composition.as_mut();
            if let Some(replacing) = composition.and_then(|it| it.replacing.as_mut()) {
                let changed = command.run(&mut replacing.document, &mut replacing.viewpoint);
                if let Err(error) = changed {
                    cx.emit(Problem::CannotEdit(error));
                }
                replacing.chosen = replacing.viewpoint.selection();
            }
            editor.run_quietly(&command, cx)
        });
        self.should_show_cursor = self.held.is_none();
    }

    /// Keeps the row that the writer is looking at where it is, although the text is about to wrap
    /// at other words. The caller draws the window again.
    pub fn hold_row(&mut self) {
        let cursor = self.viewpoint.selection().head;
        let is_still_there = |held: &Held| {
            held.cursor == cursor && held.anchor.is_none_or(|anchor| anchor == self.anchor)
        };
        if let Some(held) = self.held.as_mut().filter(|held| is_still_there(held)) {
            held.anchor = None;
            return;
        }
        self.held = None;
        if !self.is_frame_current {
            return;
        }
        self.held = self.with_last_frame(|editor, frame| editor.row_to_hold(frame, cursor));
    }

    fn row_to_hold(&mut self, frame: &Frame, cursor: Position) -> Option<Held> {
        let bounds = self.bounds;
        let held = |row: Bounds<Pixels>, row_start| Held {
            row_start,
            cursor,
            top: row.top() - bounds.top(),
            anchor: None,
        };
        let with_cursor = self.cursor_place(cursor, frame);
        let with_cursor = with_cursor.and_then(|place| frame.row_bounds(&self.layout, place));
        let seen = self.reached(bounds);
        if let Some(row) = with_cursor.filter(|row| row.intersects(&seen)) {
            return Some(held(row, None));
        }
        let place = frame.first_row(&self.layout, bounds)?;
        let row = frame.row_bounds(&self.layout, place)?;
        let (section, screen, unfinished) = frame.screen_position(place, &self.layout)?;
        let offset = self.view(section)?.source_offset(screen)?;
        let row_start = RowStart {
            position: Position { section, offset },
            unfinished,
        };
        Some(held(row, Some(row_start)))
    }

    pub fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.move_selection(selection, false, cx);
        self.column_x = None;
    }

    /// Runs a command, and says so on screen if it can't.
    pub fn run(&mut self, command: &Command, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.run_now(command, cx);
    }

    /// Keeps a selection with its text through every change to the draft, as
    /// [`Document::mark`] does. `document().marked` gives where it is now.
    pub fn mark(&mut self, selection: Selection) -> Mark {
        self.draft_mut().mark(selection)
    }

    pub fn forget_mark(&mut self, mark: Mark) {
        self.draft_mut().forget_mark(mark);
    }

    /// The draft, without any text from an input method that isn't finished.
    fn draft_mut(&mut self) -> &mut Document {
        let composition = self.composition.as_mut();
        match composition.and_then(|composition| composition.replacing.as_mut()) {
            Some(replacing) => &mut replacing.document,
            None => &mut self.document,
        }
    }

    /// Pastes what another app copied with formatting: its plain text where that goes in as it is,
    /// such as in code, and elsewhere the markdown made of the formatting. Returns whether the
    /// plain text went in.
    pub fn paste_copy(
        &mut self,
        markdown: String,
        plain_text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        self.finish_composition(cx);
        let is_plain = markdown != plain_text
            && match pliny_doc::pastes_plain_text(&self.document, &self.viewpoint, &plain_text) {
                Ok(is_plain) => is_plain,
                Err(error) => {
                    cx.emit(Problem::CannotEdit(error));
                    return false;
                }
            };
        let text = if is_plain { plain_text } else { markdown };
        if !text.is_empty() {
            self.run_now(&Command::Paste(text), cx);
        }
        is_plain
    }

    /// Returns whether the text changed.
    pub(crate) fn run_now(&mut self, command: &Command, cx: &mut Context<Self>) -> bool {
        self.act(cx, |editor, cx| editor.run_quietly(command, cx))
    }

    /// Gives the paragraphs with the cursor or in the selection a style, or says on screen that it
    /// can't.
    pub fn choose_style(&mut self, style: ParagraphStyle, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.act(cx, |editor, cx| {
            editor.change(
                |document, viewpoint| pliny_doc::choose_style(document, viewpoint, style),
                false,
                cx,
            )
        });
    }

    /// Types a text over each of some ranges of a section as one undo step, or says on screen that
    /// it can't. The ranges have to be in order and apart.
    pub fn replace_parts(
        &mut self,
        section: usize,
        parts: &[(Range<usize>, String)],
        cx: &mut Context<Self>,
    ) {
        let (Some((first, _)), Some((last, _))) = (parts.first(), parts.last()) else {
            return;
        };
        let position = |offset| Position { section, offset };
        let selection = Selection {
            anchor: position(first.start),
            head: position(last.end),
        };
        self.select(selection, cx);
        self.act(cx, |editor, cx| {
            editor.change(
                |document, viewpoint| pliny_doc::replace_parts(document, viewpoint, section, parts),
                false,
                cx,
            )
        });
    }

    /// Does something that returns whether the text changed, and says what it did.
    pub(crate) fn act(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Context<Self>) -> bool,
    ) -> bool {
        let before = self.viewpoint.clone();
        let has_changed = act(self, cx);
        if has_changed {
            cx.emit(EditorEvent::TextChanged);
        } else if self.viewpoint.selection() != before.selection() {
            cx.emit(EditorEvent::CursorMoved);
        } else if self.viewpoint != before {
            cx.emit(EditorEvent::ViewpointChanged);
        }
        has_changed
    }

    /// Runs a command without saying what it did, unless it can't. Returns whether the text
    /// changed.
    fn run_quietly(&mut self, command: &Command, cx: &mut Context<Self>) -> bool {
        if let Command::View(_) = command {
            for section in &mut self.sections {
                section.forget_view(cx);
            }
        }
        let is_anywhere = matches!(command, Command::Undo | Command::Redo);
        self.change(
            |document, viewpoint| command.run(document, viewpoint),
            is_anywhere,
            cx,
        )
    }

    /// Changes the draft without saying what that did, unless it can't be done. `is_anywhere` is
    /// for changes that can be away from the selection. Returns whether the text changed.
    pub(crate) fn change(
        &mut self,
        change: impl FnOnce(&mut Document, &mut Viewpoint) -> Result<Outcome, EditError>,
        is_anywhere: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.viewpoint.selection();
        match change(&mut self.document, &mut self.viewpoint) {
            Ok(Outcome::Done) => {}
            Ok(Outcome::CannotFormat) => cx.emit(Problem::CannotFormat),
            Ok(Outcome::CannotDelete) => cx.emit(Problem::CannotDelete),
            Ok(Outcome::CannotPaste) => cx.emit(Problem::CannotPaste),
            Ok(Outcome::NoLink) => cx.emit(Problem::NoLink),
            Ok(Outcome::NoTask) => cx.emit(Problem::NoTask),
            Err(error) => cx.emit(Problem::CannotEdit(error)),
        }
        let after = self.viewpoint.selection();
        let start = before.start().min(after.start());
        let end = before.end().max(after.end());
        let sections = if is_anywhere {
            0..self.sections.len()
        } else {
            start.section..end.section + 1
        };
        let has_changed = self.read_changes(sections, start, cx);
        self.chosen = self.viewpoint.selection();
        self.is_at_row_end = false;
        self.column_x = None;
        self.changed(cx);
        has_changed
    }

    /// Puts what another app wrote to a section's file in the draft. The cursor, the passages and
    /// the page stay with the text around them, and so does unfinished text from an input method.
    pub fn reload(
        &mut self,
        section: usize,
        file_text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), EditError> {
        let composition = self.composition.as_ref();
        let selected = composition.map(|composition| composition.selected.clone());
        let text = self.end_composition(cx);
        let reloaded = self.document.reload(section, file_text, self.chosen);
        if let Ok(selection) = reloaded {
            self.viewpoint.select(&self.document, selection);
            self.chosen = selection;
            let end = Position {
                section,
                offset: usize::MAX,
            };
            self.read_changes(section..section + 1, end, cx);
        }
        if let Some((text, selected)) = text.zip(selected) {
            self.start_composition(cx);
            if let Some(composition) = &mut self.composition {
                composition.text = text;
                composition.selected = selected;
            }
        }
        self.is_at_row_end = false;
        self.column_x = None;
        self.is_frame_current = false;
        self.should_show_cursor = false;
        cx.notify();
        reloaded.map(|_| ())
    }

    /// Makes the next key press start a new undo step, because the writer paused.
    pub fn end_run(&mut self) {
        self.document.end_run();
        let composition = self.composition.as_mut();
        if let Some(replacing) = composition.and_then(|it| it.replacing.as_mut()) {
            replacing.document.end_run();
        }
    }

    fn copied(&mut self, cx: &mut Context<Self>) -> Option<String> {
        self.finish_composition(cx);
        match self.viewpoint.copy(&self.document) {
            Ok(copied) => copied.filter(|copied| !copied.is_empty()),
            Err(error) => {
                cx.emit(Problem::CannotEdit(error));
                None
            }
        }
    }

    fn on_copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(copied) = self.copied(cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
        }
    }

    fn on_cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        let copied = self.copied(cx);
        self.run_now(&Command::Cut, cx);
        // A selection that can't be deleted is still there, and so is what was copied before.
        if let Some(copied) = copied.filter(|_| self.viewpoint.selection().is_cursor()) {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
        }
    }

    fn on_paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        self.paste_plain_text(cx);
    }

    fn on_paste_and_match_style(
        &mut self,
        _: &PasteAndMatchStyle,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.paste_plain_text(cx);
    }

    fn paste_plain_text(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            self.run(&Command::Paste(text), cx);
        }
    }

    fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.select_all(cx);
    }

    fn on_switch_view(&mut self, _: &SwitchView, _: &mut Window, cx: &mut Context<Self>) {
        let mode = match self.viewpoint.mode() {
            ViewMode::Hidden => ViewMode::Faded,
            ViewMode::Faded => ViewMode::Hidden,
        };
        self.set_mode(mode, cx);
    }

    fn read_sections(&mut self, cx: &mut Context<Self>) {
        for mut section in self.sections.drain(..) {
            section.forget_view(cx);
        }
        self.sections = (0..self.document.section_count())
            .filter_map(|section| self.document.section_text(section))
            .map(|text| Section { text, view: None })
            .collect();
    }

    /// Finds what an edit changed in some of the sections, so that passages and the scroll
    /// position can follow it. The cursor or selection started at `cursor`, before the edit or
    /// after it. Returns whether anything changed.
    fn read_changes(
        &mut self,
        sections: Range<usize>,
        cursor: Position,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.document.section_count() != self.sections.len() {
            self.read_sections(cx);
            return true;
        }
        let mut has_changed = false;
        for index in sections {
            let Some(text) = self.document.section_text(index) else {
                continue;
            };
            let Some(section) = self.sections.get_mut(index) else {
                continue;
            };
            let changes = changes(&section.text, &text, offset_in(cursor, index));
            if changes.is_empty() {
                continue;
            }
            has_changed = true;
            self.held = None;
            section.text = text;
            section.forget_view(cx);
            if self.anchor.position.section == index {
                let offset = self.anchor.position.offset;
                self.anchor.position.offset = follow(&changes, offset, false);
            }
            move_passages(&mut self.passages, index, &changes);
        }
        self.measure_passages();
        has_changed
    }

    fn measure_passages(&mut self) {
        let lengths = self.passages.iter().map(|passage| passage.range.len());
        self.longest_passage = lengths.max().unwrap_or(0);
    }

    pub(crate) fn section_count(&self) -> usize {
        self.sections.len()
    }

    pub(crate) fn section_text(&self, section: usize) -> &str {
        self.sections
            .get(section)
            .map_or("", |section| section.text.as_str())
    }

    pub(crate) fn view(&mut self, section: usize) -> Option<Arc<View>> {
        let place = self.sections.get_mut(section)?;
        if place.view.is_none() {
            let view = View::new(&self.document, section, self.viewpoint.mode())?;
            place.view = Some(Arc::new(view));
        }
        place.view.clone()
    }

    pub(crate) fn screen_position(&mut self, position: Position) -> Option<ScreenPosition> {
        let view = self.view(position.section)?;
        Some(view.screen_position(position.offset))
    }

    pub(crate) fn unfinished(&mut self) -> Option<(usize, Unfinished)> {
        let text = self.composition.as_ref()?.text.clone();
        let head = self.viewpoint.selection().head;
        let position = self.screen_position(head)?;
        Some((head.section, Unfinished { position, text }))
    }

    /// Where the cursor would be in a frame.
    pub(crate) fn cursor_place(&mut self, position: Position, frame: &Frame) -> Option<Place> {
        let screen = self.screen_position(position)?;
        let composition = self.composition.as_ref();
        let into_unfinished = composition.map_or(0, |composition| composition.selected.end);
        frame.place(
            &self.layout,
            position.section,
            screen,
            into_unfinished,
            self.is_at_row_end,
        )
    }

    pub(crate) fn move_selection(
        &mut self,
        selection: Selection,
        is_at_row_end: bool,
        cx: &mut Context<Self>,
    ) {
        self.chosen = selection;
        self.viewpoint.select(&self.document, selection);
        self.document.end_run();
        self.is_at_row_end = is_at_row_end;
        self.should_show_cursor = true;
        self.shown_place = None;
        cx.emit(EditorEvent::CursorMoved);
        cx.notify();
    }

    pub(crate) fn move_head(
        &mut self,
        head: Position,
        selects: bool,
        is_at_row_end: bool,
        cx: &mut Context<Self>,
    ) {
        let anchor = if selects { self.chosen.anchor } else { head };
        self.move_selection(Selection { anchor, head }, is_at_row_end, cx);
    }

    /// Moves the head with a key. In a code block or table that's selected whole, a step to
    /// another place inside it would change nothing, so the head goes to its far side instead.
    pub(crate) fn step_head(
        &mut self,
        head: Position,
        selects: bool,
        is_at_row_end: bool,
        cx: &mut Context<Self>,
    ) {
        let before = self.viewpoint.selection();
        self.move_head(head, selects, is_at_row_end, cx);
        if selects
            && head != before.head
            && self.viewpoint.selection() == before
            && let Some(edge) = self.piece_edge(before.head, head > before.head)
        {
            self.move_head(edge, true, false, cx);
        }
    }

    /// The start or end of the text in the piece at a position.
    fn piece_edge(&mut self, position: Position, is_end: bool) -> Option<Position> {
        let view = self.view(position.section)?;
        let block = view.screen_position(position.offset).block;
        let blocks = piece_around(&view, block);
        let edge = if is_end {
            let block = blocks.end.checked_sub(1)?;
            let offset = view.blocks().get(block)?.text.len();
            ScreenPosition { block, offset }
        } else {
            ScreenPosition {
                block: blocks.start,
                offset: 0,
            }
        };
        Some(Position {
            offset: view.source_offset(edge)?,
            ..position
        })
    }

    /// The next place in reading order that looks different.
    fn beside(&mut self, from: Position, is_forward: bool) -> Result<Position, EditError> {
        let start = self.screen_position(from);
        let mut position = from;
        loop {
            let next = if is_forward {
                self.document.next_character(position)?
            } else {
                self.document.previous_character(position)?
            };
            if next == position {
                return Ok(self.beside_section(from, is_forward));
            }
            position = next;
            if self.screen_position(position) != start {
                return Ok(position);
            }
        }
    }

    pub(crate) fn beside_section(&self, from: Position, is_forward: bool) -> Position {
        let section = if is_forward {
            from.section.checked_add(1)
        } else {
            from.section.checked_sub(1)
        };
        let Some((section, text)) =
            section.and_then(|index| Some((index, &self.sections.get(index)?.text)))
        else {
            return from;
        };
        let offset = if is_forward { 0 } else { text.len() };
        Position { section, offset }
    }

    pub(crate) fn move_beside(&mut self, is_forward: bool, selects: bool, cx: &mut Context<Self>) {
        let selection = self.viewpoint.selection();
        self.column_x = None;
        if !selection.is_cursor() && !selects {
            let end = if is_forward {
                selection.end()
            } else {
                selection.start()
            };
            self.move_head(end, false, false, cx);
            return;
        }
        match self.beside(selection.head, is_forward) {
            Ok(head) => self.step_head(head, selects, false, cx),
            Err(error) => cx.emit(Problem::CannotEdit(error)),
        }
    }

    /// Moves by rows. The rows around the cursor have to be in the last frame.
    pub(crate) fn move_by_row(&mut self, movement: &Move, cx: &mut Context<Self>) {
        let Some(frame) = self.frame.take() else {
            return;
        };
        let head = self.viewpoint.selection().head;
        let target = self.cursor_place(head, &frame).and_then(|cursor| {
            let layout = &self.layout;
            let cursor_x = || Some(frame.cursor_bounds(layout, cursor, &self.tokens)?.left());
            let x = self.column_x.or_else(cursor_x)?;
            let is_vertical = matches!(movement.direction, Direction::Up | Direction::Down);
            self.column_x = is_vertical.then_some(x);
            match movement.direction {
                Direction::RowStart => frame.row_end(layout, cursor, false),
                Direction::RowEnd => frame.row_end(layout, cursor, true),
                Direction::Up => frame.row_beside(layout, cursor, x, false),
                _ => frame.row_beside(layout, cursor, x, true),
            }
        });
        if let Some((head, is_at_row_end)) = self.position_in(target, &frame) {
            self.step_head(head, movement.selects, is_at_row_end, cx);
        }
        self.frame = Some(frame);
    }

    /// The position in the document of a place in a frame, and whether the place is at the end of
    /// a row that wraps.
    pub(crate) fn position_in(
        &mut self,
        place: Option<Place>,
        frame: &Frame,
    ) -> Option<(Position, bool)> {
        let place = place?;
        let layout = &self.layout;
        let is_at_row_end = frame.is_at_wrap(layout, place);
        let (section, screen, _) = frame.screen_position(place, layout)?;
        let offset = self.view(section)?.source_offset(screen)?;
        Some((Position { section, offset }, is_at_row_end))
    }

    /// Does something that needs to know where text is on screen, after drawing it if it has
    /// changed.
    pub(crate) fn with_frame(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let editor = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            if needs_frame(&editor, cx) {
                window.draw(cx).clear(cx);
            }
            if let Some(editor) = editor.upgrade() {
                editor.update(cx, |editor, cx| act(editor, window, cx));
            }
        });
    }

    fn on_run(&mut self, action: &RunCommand, _: &mut Window, cx: &mut Context<Self>) {
        self.run(&action.0, cx);
    }

    /// Moving by rows needs the rows around the cursor, and the writer may have scrolled away.
    pub(crate) fn show_cursor_first(&mut self, cx: &mut Context<Self>) {
        let head = self.viewpoint.selection().head;
        if let Some(frame) = self.frame.take() {
            if self.cursor_place(head, &frame).is_none() {
                self.changed(cx);
            }
            self.frame = Some(frame);
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self.tokens.text_size * self.tokens.line_height;
        self.anchor.top += event.delta.pixel_delta(line_height).y;
        self.should_show_cursor = false;
        cx.notify();
    }

    pub(crate) fn on_accessible_selection(
        &mut self,
        data: Option<&ActionData>,
        cx: &mut Context<Self>,
    ) {
        let Some(ActionData::SetTextSelection(selection)) = data else {
            return;
        };
        // The screen reader's offsets count unfinished text, and so does the draft from here on.
        self.finish_composition(cx);
        let place = |editor: &mut Self, position| {
            let (section, screen) = editor.text_runs.borrow().screen_position(position)?;
            let offset = editor.view(section)?.source_offset(screen)?;
            Some(Position { section, offset })
        };
        let anchor = place(self, &selection.anchor);
        let head = place(self, &selection.focus);
        if let Some((anchor, head)) = anchor.zip(head) {
            self.select(Selection { anchor, head }, cx);
        }
    }

    /// Asks for a new frame that shows the cursor.
    pub(crate) fn changed(&mut self, cx: &mut Context<Self>) {
        self.is_frame_current = false;
        self.should_show_cursor = true;
        self.shown_place = None;
        cx.notify();
    }

    /// Scrolls the start of the selection into sight, as the next frame is drawn.
    pub fn show_selection_start(&mut self, cx: &mut Context<Self>) {
        self.is_frame_current = false;
        self.should_show_cursor = true;
        self.shown_place = Some(self.chosen.start());
        cx.notify();
    }

    /// Types unfinished text from an input method into the draft as it is, such as before the draft
    /// closes. Returns whether the draft changed.
    pub fn finish_composition(&mut self, cx: &mut Context<Self>) -> bool {
        self.end_composition(cx)
            .filter(|text| !text.is_empty())
            .is_some_and(|text| self.run_now(&Command::Type(text), cx))
    }

    /// Starts showing unfinished text at the cursor, or in place of the selection. If the selection
    /// can't be deleted, the unfinished text goes before it.
    pub(crate) fn start_composition(&mut self, cx: &mut Context<Self>) {
        let replacing = (!self.viewpoint.selection().is_cursor()).then(|| Replacing {
            document: self.document.clone(),
            viewpoint: self.viewpoint.clone(),
            chosen: self.chosen,
            passages: self.passages.clone(),
            anchor: self.anchor,
        });
        if replacing.is_some() {
            self.run_quietly(&Command::Delete, cx);
            self.chosen = Selection::cursor(self.viewpoint.selection().start());
            self.viewpoint.select(&self.document, self.chosen);
            self.document.end_run();
        }
        self.composition = Some(Composition {
            text: String::new(),
            selected: 0..0,
            replacing,
        });
    }

    /// Takes unfinished text away again, and returns it. The selection it was going to replace
    /// comes back.
    pub(crate) fn end_composition(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let composition = self.composition.take()?;
        if let Some(replacing) = composition.replacing {
            self.document = replacing.document;
            self.viewpoint = replacing.viewpoint;
            self.chosen = replacing.chosen;
            self.passages = replacing.passages;
            self.measure_passages();
            self.anchor = replacing.anchor;
            self.read_sections(cx);
        }
        self.changed(cx);
        Some(composition.text)
    }
}

/// Where a place is in one section, or zero if it's in another.
fn offset_in(position: Position, section: usize) -> usize {
    if position.section == section {
        position.offset
    } else {
        0
    }
}

fn move_passages(passages: &mut Vec<Passage>, section: usize, changes: &[Replaced]) {
    for passage in passages.iter_mut().filter(|it| it.section == section) {
        let start = follow(changes, passage.range.start, true);
        let end = follow(changes, passage.range.end, false);
        passage.range = start..end.max(start);
    }
    passages.retain(|passage| !passage.range.is_empty());
}

fn needs_frame(editor: &WeakEntity<Editor>, cx: &App) -> bool {
    editor
        .upgrade()
        .is_some_and(|editor| !editor.read(cx).is_frame_current)
}

impl Section {
    /// Freeing the view of a long section takes milliseconds, so that happens on another thread.
    fn forget_view(&mut self, cx: &App) {
        if let Some(view) = self.view.take() {
            cx.background_executor()
                .spawn(async move { drop(view) })
                .detach();
        }
    }
}

/// What to replace in the old text to get the new one.
///
/// Deleting `two ` from `two three` leaves the same text as deleting `wo t`. `cursor` tells them
/// apart, because an edit that starts after it is one the writer didn't make.
pub(crate) fn changes(old: &str, new: &str, cursor: usize) -> Vec<Replaced> {
    if old == new {
        return Vec::new();
    }
    let same = |(old, new): &(u8, u8)| old == new;
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take(cursor)
        .take_while(same)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let longest_end = old.len().min(new.len()) - start;
    let ends = old.bytes().rev().zip(new.bytes().rev());
    let mut end = ends.take(longest_end).take_while(same).count();
    while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
        end -= 1;
    }
    let old_middle = old.get(start..old.len() - end).unwrap_or_default();
    let new_middle = new.get(start..new.len() - end).unwrap_or_default();
    // Formatting only adds or only removes symbols, and the text between them hasn't changed.
    if let Some(added) = gaps(old_middle, new_middle) {
        let added = added.into_iter().map(|(at, range)| Replaced {
            range: start + at..start + at,
            length: range.len(),
        });
        added.collect()
    } else if let Some(removed) = gaps(new_middle, old_middle) {
        let removed = removed.into_iter().map(|(_, range)| Replaced {
            range: start + range.start..start + range.end,
            length: 0,
        });
        removed.collect()
    } else {
        vec![Replaced {
            range: start..old.len() - end,
            length: new_middle.len(),
        }]
    }
}

/// The parts of `long` that `short` doesn't have, and where in `short` they would go. Returns
/// `None` if there are other differences.
fn gaps(short: &str, long: &str) -> Option<Vec<(usize, Range<usize>)>> {
    let mut gaps: Vec<(usize, Range<usize>)> = Vec::new();
    let mut rest = short.chars();
    for (index, character) in long.char_indices() {
        let matched = short.len() - rest.as_str().len();
        let mut next = rest.clone();
        if next.next() == Some(character) {
            rest = next;
            continue;
        }
        let end = index + character.len_utf8();
        match gaps.last_mut() {
            Some((at, range)) if *at == matched => range.end = end,
            _ => gaps.push((matched, index..end)),
        }
    }
    rest.as_str().is_empty().then_some(gaps)
}

/// Where an offset in the old text is in the new one. `is_after` puts it after text that was added
/// right there, but not after text that replaced what followed it.
pub(crate) fn follow(changes: &[Replaced], offset: usize, is_after: bool) -> usize {
    let mut added = 0;
    let mut removed = 0;
    for change in changes {
        let Range { start, end } = change.range;
        if offset < start || (offset == start && (!is_after || start < end)) {
            break;
        }
        if offset < end {
            let end_of_new = if is_after { change.length } else { 0 };
            return start + added - removed + end_of_new;
        }
        added += change.length;
        removed += end - start;
    }
    offset + added - removed
}

impl EventEmitter<Problem> for Editor {}

impl EventEmitter<EditorEvent> for Editor {}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let runs = self.text_runs.clone();
        let editor = div()
            .id("editor")
            .role(Role::MultilineTextInput)
            .aria_label("Draft")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .absolute()
            .left_0()
            .right_0()
            .top(-self.reach.above)
            .bottom(-self.reach.below)
            .pt(self.reach.above)
            .pb(self.reach.below)
            .bg(self.tokens.page)
            .cursor(CursorStyle::IBeam)
            .a11y_synthetic_children(move |builder| runs.borrow_mut().describe(builder))
            .on_a11y_action(AccessibleAction::SetTextSelection, {
                let editor = cx.entity();
                move |data, _, cx| {
                    editor.update(cx, |editor, cx| editor.on_accessible_selection(data, cx));
                }
            })
            .on_action(cx.listener(Self::on_run))
            .on_action(cx.listener(Self::on_move))
            .on_action(cx.listener(Self::on_scroll_to))
            .on_action(cx.listener(Self::on_delete_to))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_paste_and_match_style))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_switch_view))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(EditorElement(cx.entity()));
        div().relative().size_full().child(editor)
    }
}
