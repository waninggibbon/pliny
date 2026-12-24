//! The editor itself: text, cursor, undo, comments, scrolling and saving. It knows nothing about
//! windows or events, so tests can drive it directly.

use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use pliny_proto_core::{Comments, DiskState, Document, Edit, Error, OffsetError};

use crate::layout::{Column, Position, Rect, Shaper};
use crate::markdown::{self, Parsed};
use crate::movement;
use crate::undo::{Change, History, Kind, Snapshot, Step};
use crate::utf16::Utf16Index;

pub const COLUMN_WIDTH: f32 = 680.0;
/// Space above the first line and below the last.
pub const PADDING_TOP: f32 = if cfg!(target_os = "ios") { 16.0 } else { 56.0 };
const PADDING_BOTTOM: f32 = 160.0;
const PADDING_SIDE: f32 = 24.0;
/// The cursor is kept at least this far from the top and bottom of the window. A phone's own text
/// views only scroll when the cursor's row is cut off.
const REVEAL_MARGIN: f32 = if cfg!(target_os = "ios") { 0.0 } else { 36.0 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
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
}

/// What a drag selects at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Character,
    Word,
    Paragraph,
}

struct Drag {
    unit: Unit,
    /// What the first click selected. A drag never shrinks below it.
    origin: Range<usize>,
}

/// Something the writer needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The file is no longer what we last read or wrote.
    DiskChanged(DiskState),
    Problem(String),
}

/// Reads a draft and its comments.
pub fn read(path: &Path) -> Result<(Document, Comments), Error> {
    let document = Document::open(path)?;
    let comments = Comments::load(&document)?;
    Ok((document, comments))
}

pub struct Editor {
    document: Document,
    comments: Comments,
    text: String,
    utf16: Utf16Index,
    parsed: Parsed,
    column: Column,
    history: History,
    anchor: usize,
    head: Position,
    /// The x that up and down try to keep.
    goal_x: Option<f32>,
    /// An input method's half-typed text.
    marked: Option<Range<usize>>,
    drag: Option<Drag>,
    scroll: f32,
    size: (f32, f32),
    /// Scroll to the cursor before the next frame.
    reveal: bool,
    unsaved: bool,
    notice: Option<Notice>,
    /// The disk state the writer chose to ignore.
    ignored: Option<DiskState>,
    /// Counts edits, so that the self-test can tell which frame shows which edit.
    revision: u64,
}

impl Editor {
    pub fn new(document: Document, comments: Comments, shaper: Box<dyn Shaper>) -> Self {
        let text = document.text().to_owned();
        let parsed = markdown::parse(&text);
        let mut column = Column::new(shaper, COLUMN_WIDTH);
        column.update(&text, &parsed);
        Self {
            document,
            comments,
            utf16: Utf16Index::new(&text),
            text,
            parsed,
            column,
            history: History::default(),
            anchor: 0,
            head: Position::default(),
            goal_x: None,
            marked: None,
            drag: None,
            scroll: 0.0,
            size: (0.0, 0.0),
            reveal: false,
            unsaved: false,
            notice: None,
            ignored: None,
            revision: 0,
        }
    }

    pub fn path(&self) -> &Path {
        self.document.path()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn parsed(&self) -> &Parsed {
        &self.parsed
    }

    pub fn column(&self) -> &Column {
        &self.column
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_unsaved(&self) -> bool {
        self.unsaved
    }

    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn head(&self) -> Position {
        self.head
    }

    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head.offset)..self.anchor.max(self.head.offset)
    }

    pub fn is_reversed(&self) -> bool {
        self.head.offset < self.anchor
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    // Selection

    /// Moves the cursor somewhere the writer chose. Ends the undo step.
    pub fn select(&mut self, anchor: usize, head: impl Into<Position>) {
        let mut head = head.into();
        head.offset = movement::snap(&self.text, head.offset);
        self.anchor = movement::snap(&self.text, anchor);
        self.head = head;
        self.goal_x = None;
        self.history.close_step();
        self.reveal = true;
    }

    /// Selects a range that something outside the editor chose, such as a dragged handle. The end
    /// that moved is the one to keep in view.
    pub fn select_moving_end(&mut self, range: Range<usize>) {
        let before = self.selection();
        if range.end == before.end && range.start != before.start {
            self.select(range.end, range.start);
        } else {
            self.select(range.start, range.end);
        }
    }

    /// Scrolls to the cursor before the next frame.
    #[cfg(target_os = "ios")]
    pub fn reveal_cursor(&mut self) {
        self.reveal = true;
    }

    /// The size of the area the text is shown in.
    #[cfg(target_os = "ios")]
    pub fn size(&self) -> (f32, f32) {
        self.size
    }

    #[cfg(target_os = "ios")]
    pub fn select_word(&mut self) {
        let word = movement::word_at(&self.text, self.head.offset);
        self.select(word.start, word.end);
    }

    pub fn select_all(&mut self) {
        self.select(0, self.text.len());
        self.reveal = false;
    }

    pub fn move_cursor(&mut self, motion: Motion, extend: bool) {
        let selection = self.selection();
        let collapse = !extend && !selection.is_empty();
        let from = match motion {
            Motion::Left | Motion::Up | Motion::PageUp if collapse => selection.start.into(),
            Motion::Right | Motion::Down | Motion::PageDown if collapse => selection.end.into(),
            _ => self.head,
        };
        let goal_x = self.goal_x;
        let to = match motion {
            // Left and right only drop the selection.
            Motion::Left | Motion::Right if collapse => from,
            _ => self.destination(motion, from),
        };
        let x = goal_x.unwrap_or_else(|| self.column.cursor_rect(from).x);
        let anchor = if extend { self.anchor } else { to.offset };
        self.select(anchor, to);
        if matches!(
            motion,
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown
        ) {
            self.goal_x = Some(x);
        }
    }

    fn destination(&mut self, motion: Motion, from: Position) -> Position {
        let (text, at) = (&self.text, from.offset);
        match motion {
            Motion::Left => movement::previous_character(text, at).into(),
            Motion::Right => movement::next_character(text, at).into(),
            Motion::WordLeft => movement::previous_word_start(text, at).into(),
            Motion::WordRight => movement::next_word_end(text, at).into(),
            Motion::RowStart => self.column.row_ends(from).0,
            Motion::RowEnd => self.column.row_ends(from).1,
            Motion::ParagraphStart => {
                let line = movement::line(text, at);
                if at == line.start && at > 0 {
                    movement::line(text, at - 1).start.into()
                } else {
                    line.start.into()
                }
            }
            Motion::ParagraphEnd => {
                let line = movement::line(text, at);
                if at == line.end && at < text.len() {
                    movement::line(text, at + 1).end.into()
                } else {
                    line.end.into()
                }
            }
            Motion::DocumentStart => 0.into(),
            Motion::DocumentEnd => text.len().into(),
            Motion::Up | Motion::Down => {
                let down = motion == Motion::Down;
                let x = self
                    .goal_x
                    .unwrap_or_else(|| self.column.cursor_rect(from).x);
                let end = if down { self.text.len() } else { 0 };
                self.column.vertical(from, down, x).unwrap_or(end.into())
            }
            Motion::PageUp | Motion::PageDown => {
                let cursor = self.column.cursor_rect(from);
                let x = self.goal_x.unwrap_or(cursor.x);
                let page = (self.size.1 - 2.0 * REVEAL_MARGIN).max(cursor.height);
                let page = if motion == Motion::PageUp {
                    -page
                } else {
                    page
                };
                let y = cursor.y + cursor.height / 2.0 + page;
                if y < 0.0 {
                    0.into()
                } else if y > self.column.height() {
                    self.text.len().into()
                } else {
                    self.column.position_at(x, y)
                }
            }
        }
    }

    // Mouse. Points are in the window.

    pub fn click(&mut self, x: f32, y: f32, clicks: usize, extend: bool) {
        let position = self.position_at(x, y);
        let at = position.offset;
        let (unit, origin) = match clicks {
            0 | 1 => (Unit::Character, at..at),
            2 => (Unit::Word, movement::word_at(&self.text, at)),
            _ => (Unit::Paragraph, movement::paragraph_at(&self.text, at)),
        };
        if extend && unit == Unit::Character {
            let origin = self.anchor..self.anchor;
            self.select(self.anchor, position);
            self.drag = Some(Drag { unit, origin });
        } else {
            let head = if unit == Unit::Character {
                position
            } else {
                origin.end.into()
            };
            self.select(origin.start, head);
            self.drag = Some(Drag { unit, origin });
        }
        // What was clicked is on screen already.
        self.reveal = false;
    }

    /// Extends the selection to a point. Past the top or bottom, it scrolls too.
    pub fn drag_to(&mut self, x: f32, y: f32) {
        let Some(Drag { unit, origin }) = &self.drag else {
            return;
        };
        let (unit, origin) = (*unit, origin.clone());
        if y < 0.0 {
            self.scroll_by(y.max(-60.0));
        } else if y > self.size.1 {
            self.scroll_by((y - self.size.1).min(60.0));
        }
        let position = self.position_at(x, y.clamp(0.0, self.size.1));
        let at = position.offset;
        let reach = match unit {
            Unit::Character => at..at,
            Unit::Word => movement::word_at(&self.text, at),
            Unit::Paragraph => movement::paragraph_at(&self.text, at),
        };
        if unit == Unit::Character {
            self.select(origin.start, position);
        } else if at < origin.start {
            self.select(origin.end, reach.start);
        } else {
            self.select(origin.start, reach.end.max(origin.end));
        }
        self.reveal = false;
    }

    /// The end of the selection that is farther from a point.
    #[cfg(target_os = "ios")]
    pub fn far_end(&mut self, x: f32, y: f32) -> usize {
        let Range { start, end } = self.selection();
        let mut distance = |at: usize| {
            let rect = self.first_rect(at..at);
            (rect.x - x).hypot(rect.y + rect.height / 2.0 - y)
        };
        if distance(start) > distance(end) {
            start
        } else {
            end
        }
    }

    /// Makes the next drag extend the selection from `anchor`.
    #[cfg(target_os = "ios")]
    pub fn drag_from(&mut self, anchor: usize) {
        self.drag = Some(Drag {
            unit: Unit::Character,
            origin: anchor..anchor,
        });
    }

    pub fn end_drag(&mut self) {
        self.drag = None;
    }

    // Geometry

    /// The left edge of the text column in the window.
    pub fn column_x(&self) -> f32 {
        // Text and notes together sit in the middle.
        let group = COLUMN_WIDTH + 40.0 + 240.0;
        ((self.size.0 - group) / 2.0).max(PADDING_SIDE)
    }

    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    pub fn max_scroll(&self) -> f32 {
        let height = PADDING_TOP + self.column.height() + PADDING_BOTTOM;
        (height - self.size.1).max(0.0)
    }

    pub fn scroll_by(&mut self, delta: f32) {
        self.scroll = (self.scroll + delta).clamp(0.0, self.max_scroll());
    }

    /// Moves a box from the column to the window.
    pub fn to_window(&self, rect: Rect) -> Rect {
        Rect {
            x: rect.x + self.column_x(),
            y: rect.y + PADDING_TOP - self.scroll,
            ..rect
        }
    }

    pub fn position_at(&mut self, x: f32, y: f32) -> Position {
        let y = y - PADDING_TOP + self.scroll;
        self.column.position_at(x - self.column_x(), y)
    }

    pub fn cursor_rect(&mut self) -> Rect {
        let rect = self.column.cursor_rect(self.head);
        self.to_window(rect)
    }

    /// The ends of the row that shows `offset`.
    pub fn row_ends(&mut self, offset: usize) -> (usize, usize) {
        let (start, end) = self.column.row_ends(offset.into());
        (start.offset, end.offset)
    }

    /// The row on one side of `offset`, up to where the next row starts, and where its text ends.
    /// The space that a row wraps at isn't part of its text.
    #[cfg(target_os = "ios")]
    pub fn row_beside(&mut self, offset: usize, before: bool) -> Option<(Range<usize>, usize)> {
        let at = if before {
            self.text[..offset].char_indices().next_back()?.0
        } else {
            offset
        };
        let first = self.text[at..].chars().next()?;
        let (start, end) = self.row_ends(at);
        if first == '\n' || self.text[end..].starts_with('\n') {
            return Some((start..end + 1, end));
        }
        let wraps_at_space = end < self.text.len() && self.text[start..end].ends_with(' ');
        Some((start..end, end - usize::from(wraps_at_space)))
    }

    pub fn range_rects(&mut self, range: Range<usize>, show_breaks: bool) -> Vec<Rect> {
        let rects = self.column.range_rects(range, show_breaks);
        rects.into_iter().map(|rect| self.to_window(rect)).collect()
    }

    /// The box around the first row of a range, or a cursor's box if it is empty. Input methods put
    /// their candidate window next to it.
    pub fn first_rect(&mut self, range: Range<usize>) -> Rect {
        match self.range_rects(range.clone(), false).first() {
            Some(rect) => *rect,
            None => {
                let rect = self.column.cursor_rect(range.start.into());
                self.to_window(rect)
            }
        }
    }

    /// The lines that are at least partly on screen. All of them have been laid out.
    pub fn visible_lines(&self) -> Range<usize> {
        let top = self.scroll - PADDING_TOP;
        let first = self.column.line_at_y(top);
        first..self.column.line_at_y(top + self.size.1) + 1
    }

    /// Runs `change`, then scrolls so that the first visible line hasn't moved.
    fn hold_place<T>(&mut self, change: impl FnOnce(&mut Column) -> T) -> T {
        let line = self.column.line_at_y(self.scroll - PADDING_TOP);
        let past_top = self.scroll - self.column.line_top(line);
        let result = change(&mut self.column);
        self.scroll = self.column.line_top(line) + past_top;
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        result
    }

    /// Lays out what the next frame will show, and scrolls to the cursor if it moved.
    pub fn prepare(&mut self, width: f32, height: f32) {
        self.size = (width, height);
        let column_width = COLUMN_WIDTH.min(width - 2.0 * PADDING_SIDE).max(80.0);
        if column_width != self.column.width() {
            self.hold_place(|column| column.set_width(column_width));
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        // Each pass can show that lines are taller or shorter than guessed, which brings other
        // lines into view. It settles in two or three passes.
        for _ in 0..20 {
            if self.reveal {
                self.scroll_to_cursor();
            }
            let lines = self.visible_lines();
            if !self.hold_place(|column| column.lay_out(lines)) {
                break;
            }
        }
        self.reveal = false;
    }

    fn scroll_to_cursor(&mut self) {
        let cursor = self.column.cursor_rect(self.head);
        let top = cursor.y + PADDING_TOP - REVEAL_MARGIN;
        let bottom = cursor.bottom() + PADDING_TOP + REVEAL_MARGIN - self.size.1;
        if self.scroll > top {
            self.scroll = top;
        } else if self.scroll < bottom {
            self.scroll = bottom;
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
    }

    /// Lays out lines that haven't been on screen yet, for up to `budget`, so that scrolling and
    /// screen readers get real positions. Returns whether everything is done.
    pub fn lay_out_more(&mut self, budget: Duration) -> bool {
        let start = Instant::now();
        self.hold_place(|column| {
            for line in 0..column.len() {
                if !column.is_laid_out(line) {
                    if start.elapsed() > budget {
                        return false;
                    }
                    column.lay_out(line..line + 1);
                }
            }
            true
        })
    }

    // Editing

    fn snapshot(&self) -> Snapshot {
        let comments = self.comments.iter();
        Snapshot {
            anchor: self.anchor,
            head: self.head.offset,
            comments: comments.map(|c| (c.id().to_owned(), c.range())).collect(),
        }
    }

    /// Makes one replacement, without touching the selection or the undo history.
    fn splice(&mut self, range: Range<usize>, insert: &str) -> Result<Change, OffsetError> {
        let edit = Edit::new(range, insert);
        self.comments.apply_edit(&self.text, &edit)?;
        let removed = self.text[edit.range.clone()].to_owned();
        edit.apply_to(&mut self.text)?;
        self.utf16 = Utf16Index::new(&self.text);
        self.parsed = markdown::parse(&self.text);
        self.column.update(&self.text, &self.parsed);
        self.unsaved = self.text != self.document.text();
        self.goal_x = None;
        self.drag = None;
        self.reveal = true;
        self.revision += 1;
        Ok(Change {
            start: edit.range.start,
            removed,
            inserted: edit.insert,
        })
    }

    /// Replaces a range and puts the cursor after it.
    fn replace(&mut self, range: Range<usize>, insert: &str, kind: Kind) {
        let composing = self.marked.is_some();
        let before = self.snapshot();
        let change = match self.splice(range, insert) {
            Ok(change) => change,
            Err(error) => {
                self.notice = Some(Notice::Problem(error.to_string()));
                return;
            }
        };
        self.anchor = change.start + change.inserted.len();
        self.head = self.anchor.into();
        let after = self.snapshot();
        let now = Instant::now();
        self.history
            .record(change, kind, composing, before, after, now);
    }

    /// Types text over the selection.
    pub fn insert(&mut self, text: &str) {
        self.commit_marked();
        self.replace(self.selection(), text, Kind::Typing);
    }

    pub fn paste(&mut self, text: &str) {
        self.commit_marked();
        self.replace(self.selection(), text, Kind::Single);
    }

    /// Removes the selection and returns it.
    pub fn cut(&mut self) -> Option<String> {
        let cut = self.selected_text().to_owned();
        if cut.is_empty() {
            return None;
        }
        self.commit_marked();
        self.replace(self.selection(), "", Kind::Single);
        Some(cut)
    }

    /// Deletes the selection, or from the cursor to where `motion` leads.
    pub fn delete(&mut self, motion: Motion) {
        self.commit_marked();
        let mut range = self.selection();
        if range.is_empty() {
            let to = self.destination(motion, self.head).offset;
            range = range.start.min(to)..range.end.max(to);
        }
        if !range.is_empty() {
            self.replace(range, "", Kind::Deleting);
        }
    }

    pub fn undo(&mut self) -> bool {
        self.commit_marked();
        let Some(Step { change, before, .. }) = self.history.undo().cloned() else {
            return false;
        };
        let end = change.start + change.inserted.len();
        self.revert(change.start..end, &change.removed, &before);
        true
    }

    pub fn redo(&mut self) -> bool {
        self.commit_marked();
        let Some(Step { change, after, .. }) = self.history.redo().cloned() else {
            return false;
        };
        let end = change.start + change.removed.len();
        self.revert(change.start..end, &change.inserted, &after);
        true
    }

    fn revert(&mut self, range: Range<usize>, text: &str, to: &Snapshot) {
        let mut result = self.splice(range, text).map(|_| ()).map_err(Error::from);
        self.anchor = to.anchor;
        self.head = to.head.into();
        // The core recognises most passages that come back. Setting the range makes it certain. (It
        // suggests cloning `Comments` into the history instead, but a clone from before a save
        // still expects the old comments file, and its next save would report a conflict.)
        for (id, range) in &to.comments {
            let now = self.comments.get(id).and_then(|c| c.range());
            if let Some(range) = range
                && now.as_ref() != Some(range)
            {
                let set = self.comments.set_range(id, &self.text, range.clone());
                result = result.and(set);
            }
        }
        if let Err(error) = result {
            self.notice = Some(Notice::Problem(error.to_string()));
        }
    }

    // Input methods. Their ranges are in UTF-16.

    /// Converts a UTF-16 range, moving ends that aren't valid to the nearest place that is.
    pub fn utf16_to_bytes(&self, range: &Range<usize>) -> Range<usize> {
        let start = self.utf16.to_byte(&self.text, range.start);
        start..self.utf16.to_byte(&self.text, range.end).max(start)
    }

    pub fn bytes_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let start = self.utf16.to_utf16(&self.text, range.start);
        start..self.utf16.to_utf16(&self.text, range.end)
    }

    pub fn utf16_len(&self) -> usize {
        self.utf16.len()
    }

    /// Final text from an input method, dictation or the keyboard.
    pub fn commit_text(&mut self, range: Option<Range<usize>>, text: &str) {
        let range = self.input_target(range);
        self.replace(range, text, Kind::Typing);
        self.marked = None;
    }

    /// Half-typed text, shown underlined. `selected` is relative to `text`.
    pub fn set_marked_text(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = self.input_target(range);
        let start = range.start;
        self.replace(range, text, Kind::Typing);
        self.marked = (!text.is_empty()).then_some(start..self.anchor);
        if let Some(selected) = selected {
            let base = self.bytes_to_utf16(&(start..start)).start;
            let selected = self.utf16_to_bytes(&(base + selected.start..base + selected.end));
            let end = self.marked.as_ref().map_or(start, |marked| marked.end);
            self.anchor = selected.start.min(end);
            self.head = selected.end.min(end).into();
        }
    }

    fn input_target(&self, range: Option<Range<usize>>) -> Range<usize> {
        match range {
            Some(range) => self.utf16_to_bytes(&range),
            None => self.marked.clone().unwrap_or_else(|| self.selection()),
        }
    }

    /// Accepts half-typed text as it is.
    pub fn commit_marked(&mut self) {
        self.marked = None;
    }

    // Comments

    /// Each attached comment's id, words and passage.
    pub fn attached_comments(&self) -> impl Iterator<Item = (&str, &str, Range<usize>)> {
        let comments = self.comments.iter();
        comments.filter_map(|c| c.range().map(|range| (c.id(), c.body(), range)))
    }

    /// The words and last known passage of each comment that has lost its place.
    pub fn detached_comments(&self) -> impl Iterator<Item = (&str, &str)> {
        let detached = self.comments.iter().filter(|c| c.range().is_none());
        detached.map(|c| (c.body(), c.quote()))
    }

    // Files

    pub fn save(&mut self) {
        self.commit_marked();
        self.history.close_step();
        let saved = self
            .document
            .save(&self.text)
            .and_then(|_| self.comments.save(&self.text));
        self.unsaved = self.text != self.document.text();
        self.notice = match saved {
            Ok(_) => None,
            // `Document` conflicts name the document. The comments file can conflict too.
            Err(Error::Conflict { path, state }) if path == self.document.path() => {
                Some(Notice::DiskChanged(state))
            }
            Err(error) => Some(Notice::Problem(error.to_string())),
        };
        if self.notice.is_none() {
            self.ignored = None;
        }
    }

    /// Looks for changes made outside the editor. Returns whether there is news.
    pub fn check_disk(&mut self) -> bool {
        let Ok(state) = self.document.disk_state() else {
            return false;
        };
        let notice = match state {
            DiskState::Unchanged => None,
            state if self.ignored == Some(state) => None,
            state => Some(Notice::DiskChanged(state)),
        };
        let had_disk_notice = matches!(self.notice, Some(Notice::DiskChanged(_)));
        if self.notice == notice || (notice.is_none() && !had_disk_notice) {
            return false;
        }
        self.notice = notice;
        true
    }

    /// Takes the file's current contents and drops unsaved changes.
    pub fn reload(&mut self) {
        match read(self.document.path()) {
            Ok((document, comments)) => {
                self.document = document;
                self.comments = comments;
                self.text = self.document.text().to_owned();
                self.utf16 = Utf16Index::new(&self.text);
                self.parsed = markdown::parse(&self.text);
                self.column.update(&self.text, &self.parsed);
                self.history = History::default();
                self.marked = None;
                self.unsaved = false;
                self.notice = None;
                self.ignored = None;
                self.revision += 1;
                self.select(self.head.offset, self.head.offset);
                self.reveal = false;
            }
            Err(error) => self.notice = Some(Notice::Problem(error.to_string())),
        }
    }

    /// Keeps the editor's version. The next save replaces what is on disk.
    pub fn keep_mine(&mut self) {
        match Document::open(self.document.path()) {
            Ok(document) => {
                self.document = document;
                self.unsaved = self.text != self.document.text();
                self.notice = None;
            }
            // A deleted file can't be opened. The writer can still copy their text out.
            Err(_) => {
                self.ignored = match self.notice {
                    Some(Notice::DiskChanged(state)) => Some(state),
                    _ => None,
                };
                self.notice = None;
            }
        }
    }

    #[cfg(feature = "capture")]
    pub fn show(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }

    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// Whether the cursor sits at the end of a wrapped row.
    #[cfg(test)]
    fn is_upstream(&self) -> bool {
        self.head.affinity == crate::layout::Affinity::Upstream
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::layout::tests::FakeShaper;

    struct Fixture {
        _folder: tempfile::TempDir,
        path: PathBuf,
        editor: Editor,
    }

    fn fixture(name: &str) -> Fixture {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures");
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(name);
        fs::copy(source.join(name), &path).unwrap();
        let comments = format!(".pliny/{name}.comments.json");
        if source.join(&comments).exists() {
            fs::create_dir(folder.path().join(".pliny")).unwrap();
            fs::copy(source.join(&comments), folder.path().join(&comments)).unwrap();
        }
        open(folder, path)
    }

    fn with_text(text: &str) -> Fixture {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft.md");
        fs::write(&path, text).unwrap();
        open(folder, path)
    }

    fn open(folder: tempfile::TempDir, path: PathBuf) -> Fixture {
        let (document, comments) = read(&path).unwrap();
        let mut editor = Editor::new(document, comments, Box::new(FakeShaper));
        editor.prepare(1200.0, 850.0);
        Fixture {
            _folder: folder,
            path,
            editor,
        }
    }

    const DRAFT: &str = "draft-10k.md";

    #[test]
    fn saving_without_edits_changes_no_bytes() {
        let names = [
            DRAFT,
            "bom.md",
            "crlf.md",
            "empty.md",
            "mixed-endings.md",
            "no-final-newline.md",
            "trailing-spaces.md",
        ];
        for name in names {
            let mut f = fixture(name);
            let before = fs::read(&f.path).unwrap();
            f.editor.save();
            assert_eq!(f.editor.notice(), None);
            assert_eq!(fs::read(&f.path).unwrap(), before, "{name}");
        }
    }

    #[test]
    fn undoing_everything_gives_back_the_original_bytes() {
        for name in [DRAFT, "crlf.md", "mixed-endings.md", "bom.md"] {
            let mut f = fixture(name);
            let before = fs::read(&f.path).unwrap();
            let middle = f.editor.text().len() / 2;
            f.editor.select(middle, middle + 9);
            f.editor.insert("new\nwords");
            f.editor.select_all();
            f.editor.paste("all gone");
            // Saving here would lose the CRLFs: the core copies line endings from the last saved
            // text, and by then it has none.
            if name == DRAFT {
                f.editor.save();
                assert_ne!(fs::read(&f.path).unwrap(), before);
            }
            while f.editor.undo() {}
            f.editor.save();
            assert_eq!(fs::read(&f.path).unwrap(), before, "{name}");
        }
    }

    #[test]
    fn undo_restores_text_selection_and_comment_even_across_a_save() {
        let mut f = fixture(DRAFT);
        let text = f.editor.text().to_owned();
        let passage = f.editor.attached_comments().next().unwrap().2;
        // Trim the passage, save, then remove the rest of it.
        f.editor.select(passage.start - 4, passage.start + 9);
        f.editor.delete(Motion::Left);
        f.editor.save();
        let trimmed = f.editor.attached_comments().next().unwrap().2;
        f.editor.select(trimmed.start - 1, trimmed.end + 1);
        f.editor.delete(Motion::Left);
        assert_eq!(f.editor.detached_comments().count(), 1);
        assert!(f.editor.undo());
        assert_eq!(f.editor.attached_comments().next().unwrap().2, trimmed);
        assert!(f.editor.undo());
        assert_eq!(f.editor.text(), text);
        assert_eq!(f.editor.attached_comments().next().unwrap().2, passage);
        assert_eq!(f.editor.selection(), passage.start - 4..passage.start + 9);
        f.editor.save();
        assert_eq!(f.editor.notice(), None);
        assert!(f.editor.redo() && f.editor.redo());
        assert_eq!(f.editor.detached_comments().count(), 1);
    }

    #[test]
    fn composition_replaces_itself_and_is_one_undo_step() {
        let mut f = with_text("👍 text here");
        f.editor.select(5, 9);
        f.editor.set_marked_text(None, "に", Some(1..1));
        f.editor.set_marked_text(None, "にほ", Some(2..2));
        assert_eq!(f.editor.text(), "👍 にほ here");
        assert_eq!(f.editor.marked(), Some(5..11));
        assert_eq!(f.editor.bytes_to_utf16(&(5..11)), 3..5);
        f.editor.set_marked_text(None, "日本", Some(0..2));
        assert_eq!(f.editor.selection(), 5..11);
        f.editor.commit_text(None, "日本");
        assert_eq!((f.editor.text(), f.editor.marked()), ("👍 日本 here", None));
        assert_eq!(f.editor.selection(), 11..11);
        assert!(f.editor.undo());
        assert_eq!(f.editor.text(), "👍 text here");
        assert_eq!(f.editor.selection(), 5..9);
        assert!(!f.editor.undo());
        // Press-and-hold replaces the letter before the cursor by its document range.
        f.editor.select(6, 6);
        f.editor.commit_text(Some(3..4), "þ");
        assert_eq!(f.editor.text(), "👍 þext here");
        // Offsets inside a surrogate pair move out of it.
        assert_eq!(f.editor.utf16_to_bytes(&(1..99)), 0..f.editor.text().len());
    }

    #[test]
    fn row_end_stays_on_its_row() {
        let mut f = with_text(&"word ".repeat(40));
        f.editor.move_cursor(Motion::RowEnd, false);
        assert!(f.editor.is_upstream());
        let y = f.editor.cursor_rect().y;
        assert_eq!(y, PADDING_TOP);
        f.editor.move_cursor(Motion::RowEnd, false);
        assert_eq!(f.editor.cursor_rect().y, y);
        f.editor.move_cursor(Motion::Down, false);
        assert_eq!(f.editor.cursor_rect().y, y + 28.800001);
        f.editor.move_cursor(Motion::RowStart, true);
        assert_eq!(f.editor.selection().len(), 75);
    }

    #[test]
    fn dragging_by_word_and_paragraph_never_loses_the_first() {
        let mut f = with_text("one two three\nfour five");
        let x = f.editor.column_x();
        let y = PADDING_TOP + 5.0;
        f.editor.click(x + 5.0 * 9.0, y, 2, false);
        assert_eq!(f.editor.selected_text(), "two");
        f.editor.drag_to(x + 9.0, y);
        assert_eq!(f.editor.selected_text(), "one two");
        f.editor.drag_to(x + 10.0 * 9.0, y);
        assert_eq!(f.editor.selected_text(), "two three");
        f.editor.end_drag();
        f.editor.click(x + 9.0, y, 1, true);
        assert_eq!(f.editor.selected_text(), "ne ");
        f.editor.click(x, y, 3, false);
        assert_eq!(f.editor.selected_text(), "one two three\n");
    }

    #[test]
    fn measuring_offscreen_lines_does_not_move_what_is_on_screen() {
        let mut f = fixture(DRAFT);
        f.editor.scroll_by(9000.0);
        f.editor.prepare(1200.0, 850.0);
        let line = f.editor.visible_lines().start + 1;
        let y = |editor: &Editor| PADDING_TOP + editor.column().line_top(line) - editor.scroll();
        let before = y(&f.editor);
        while !f.editor.lay_out_more(Duration::from_micros(200)) {
            assert!((y(&f.editor) - before).abs() < 0.1);
        }
        assert!((y(&f.editor) - before).abs() < 0.1);
        // The same holds when the window gets narrower, which wraps every line again.
        let first = f.editor.visible_lines().start;
        f.editor.prepare(500.0, 850.0);
        assert_eq!(f.editor.visible_lines().start, first);
    }

    #[test]
    fn the_end_of_the_document_is_in_view_after_jumping_there() {
        let mut f = fixture(DRAFT);
        f.editor.move_cursor(Motion::DocumentEnd, false);
        f.editor.prepare(1200.0, 850.0);
        let cursor = f.editor.cursor_rect();
        assert!(cursor.y > 0.0 && cursor.bottom() < 850.0, "{cursor:?}");
        f.editor.move_cursor(Motion::DocumentStart, false);
        f.editor.prepare(1200.0, 850.0);
        assert_eq!(f.editor.scroll(), PADDING_TOP - REVEAL_MARGIN);
    }

    #[test]
    fn a_changed_file_is_never_overwritten() {
        let mut f = with_text("mine");
        f.editor.insert("still ");
        fs::write(&f.path, "theirs").unwrap();
        assert!(f.editor.check_disk());
        f.editor.save();
        let changed = Some(Notice::DiskChanged(DiskState::Changed));
        assert_eq!(f.editor.notice(), changed.as_ref());
        assert_eq!(fs::read_to_string(&f.path).unwrap(), "theirs");
        assert!(f.editor.is_unsaved());
        f.editor.keep_mine();
        assert!(!f.editor.check_disk());
        f.editor.save();
        assert_eq!(fs::read_to_string(&f.path).unwrap(), "still mine");
        fs::write(&f.path, "again").unwrap();
        f.editor.reload();
        assert_eq!(f.editor.text(), "again");
        assert_eq!(f.editor.notice(), None);
    }

    /// Why undo doesn't keep copies of `Comments`.
    #[test]
    fn a_copy_of_comments_from_before_a_save_cannot_be_saved() {
        let mut f = fixture(DRAFT);
        let copy = f.editor.comments.clone();
        let text = f.editor.text().to_owned();
        f.editor.insert("x");
        f.editor.save();
        assert_eq!(f.editor.notice(), None);
        let saved = copy.clone().save(&text);
        assert!(matches!(saved, Err(Error::Conflict { .. })), "{saved:?}");
    }

    /// Random edits against a plain string, with undo all the way back and forward.
    #[test]
    fn random_edits_match_a_plain_string() {
        let mut f = fixture(DRAFT);
        let original = f.editor.text().to_owned();
        let mut state = 7_u64;
        let mut random = |below: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize % below
        };
        let pieces = ["x", "é", "\n", "**", "👩🏽‍🔧", "`", "# ", "\n```\n", "word "];
        for _ in 0..300 {
            let len = f.editor.text().len();
            let from = random(len);
            f.editor.select(from, from + random(40));
            let (range, mut expected) = (f.editor.selection(), f.editor.text().to_owned());
            let piece = pieces[random(pieces.len())];
            expected.replace_range(range, piece);
            f.editor.insert(piece);
            assert_eq!(f.editor.text(), expected);
            f.editor.prepare(1200.0, 850.0);
            let cursor = f.editor.cursor_rect();
            assert!(cursor.y >= 0.0 && cursor.bottom() <= 850.0);
        }
        let edited = f.editor.text().to_owned();
        while f.editor.undo() {}
        assert_eq!(f.editor.text(), original);
        while f.editor.redo() {}
        assert_eq!(f.editor.text(), edited);
    }
}
