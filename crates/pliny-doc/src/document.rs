use std::{error::Error, fmt, ops::Range, sync::Arc};

use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation as _};

use crate::parsed::{Latest, Parsed};

const BYTE_ORDER_MARK: char = '\u{feff}';

/// A place between two characters of a draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    /// Counts from zero, in the order the document shows its sections.
    pub section: usize,
    /// Counts bytes of UTF-8 from the start of the section, after any byte order mark.
    pub offset: usize,
}

/// The selected text, or the cursor when both ends are the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: Position,
    /// The end that moves when the writer extends the selection. It can come before the anchor.
    pub head: Position,
}

impl Selection {
    pub fn cursor(position: Position) -> Self {
        Self {
            anchor: position,
            head: position,
        }
    }

    pub fn start(&self) -> Position {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> Position {
        self.anchor.max(self.head)
    }

    pub fn is_cursor(&self) -> bool {
        self.anchor == self.head
    }
}

/// Puts `text` in place of a range of bytes in one section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub section: usize,
    pub range: Range<usize>,
    pub text: String,
}

impl Edit {
    fn does_nothing(&self) -> bool {
        self.range.is_empty() && self.text.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    /// A key that inserts text. Runs of these undo together, and so do runs of deleting.
    Typing,
    /// A key that deletes text. The change can still add symbols, to keep other text formatted.
    Deleting,
    Paste,
    Command,
    Substitution,
    InputMethod,
    /// Undo or redo.
    Undo,
    Outside,
}

/// A set of edits that apply together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// In document order, without overlaps. Every range refers to the text before the change.
    pub edits: Vec<Edit>,
    pub origin: Origin,
    pub selection_before: Selection,
    pub selection_after: Selection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    /// The section doesn't exist, or the offset is past its end or inside a character.
    NoSuchPosition(Position),
    /// The edits overlap or aren't in document order, or a range ends before it starts.
    EditsOutOfOrder,
}

impl fmt::Display for EditError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchPosition(position) => write!(
                formatter,
                "the document has no position at byte {} of section {}",
                position.offset, position.section
            ),
            Self::EditsOutOfOrder => {
                write!(formatter, "the edits overlap or are out of order")
            }
        }
    }
}

impl Error for EditError {}

#[derive(Clone, Debug)]
struct Section {
    has_byte_order_mark: bool,
    text: Rope,
    parsed: Latest,
}

impl PartialEq for Section {
    fn eq(&self, other: &Self) -> bool {
        self.has_byte_order_mark == other.has_byte_order_mark && self.text == other.text
    }
}

impl Section {
    fn new(file_text: &str) -> Self {
        let text = file_text.strip_prefix(BYTE_ORDER_MARK);
        Self {
            has_byte_order_mark: text.is_some(),
            text: Rope::from_str(text.unwrap_or(file_text)),
            parsed: Latest::default(),
        }
    }

    fn slice(&self, range: Range<usize>) -> Option<String> {
        self.text
            .get_byte_slice(range)
            .map(|slice| slice.to_string())
    }

    fn character_index(&self, offset: usize) -> Option<usize> {
        let index = self.text.try_byte_to_char(offset).ok()?;
        let start = self.text.try_char_to_byte(index).ok()?;
        (start == offset).then_some(index)
    }

    fn line_start(&self, offset: usize) -> Option<usize> {
        let line = self.text.try_byte_to_line(offset).ok()?;
        self.text.try_line_to_byte(line).ok()
    }

    /// The end of the line that holds this offset, after its line break.
    fn line_end(&self, offset: usize) -> Option<usize> {
        let line = self.text.try_byte_to_line(offset).ok()?;
        self.text.try_line_to_byte(line.checked_add(1)?).ok()
    }

    /// Takes character indexes, not bytes, and returns the text it replaced.
    fn replace(&mut self, characters: Range<usize>, text: &str) -> Option<String> {
        let start = characters.start;
        let replaced = self.text.get_slice(characters.clone())?.to_string();
        self.text.try_remove(characters).ok()?;
        self.text.try_insert(start, text).ok()?;
        self.parsed = self.parsed.after_change();
        Some(replaced)
    }
}

/// What takes back one undo step.
#[derive(Clone, Debug)]
struct Step {
    /// These apply from last to first.
    changes: Vec<Change>,
    /// The empty line that the cursor is on once this is taken back.
    restored_line: EmptyLine,
    /// The one that the step itself left the cursor on.
    left_line: EmptyLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    Inserting,
    Deleting,
}

/// The texts of a piece's sections, and every change that can be undone.
#[derive(Clone, Debug)]
pub struct Document {
    sections: Vec<Section>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Set while the next key press can still join the last undo step.
    run: Option<Run>,
    /// Whether the last undo step is a substitution that joins the step below it once the writer
    /// types on. Right after it, undo takes back only the substitution.
    is_substitution_held: bool,
    /// Where the last change to the text added a line break or a new paragraph, if it did.
    line_place: Option<Place>,
    /// The empty line that the last change, undo or redo left the cursor on.
    line: EmptyLine,
    marks: Vec<(Mark, Option<Selection>)>,
    next_mark: u64,
    #[cfg(test)]
    origins: Vec<Origin>,
}

/// Names a selection that a document keeps with its text. See [`Document::mark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mark(u64);

/// What an empty line with the cursor is. The text can look the same for all of these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EmptyLine {
    /// A line between blocks, where text is a paragraph of its own. Also stands for any line with
    /// text.
    #[default]
    Blank,
    /// A line of a paragraph, where text goes on in that.
    OfParagraph,
    /// A line that a line break started right below a heading or another block that can't have
    /// lines. Text is a paragraph there without a blank line above it.
    RightBelow,
    /// A line where an empty item was, in a list without blank lines between its items. Text is a
    /// paragraph of its own there too.
    OfItem,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    pub position: Position,
    pub line: EmptyLine,
}

/// A document before some changes that undo as one.
pub(crate) struct StepsStart {
    sections: Vec<Section>,
    step_count: usize,
    redo: Vec<Step>,
}

impl Document {
    pub fn new<'a>(file_texts: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            sections: file_texts.into_iter().map(Section::new).collect(),
            undo: Vec::new(),
            redo: Vec::new(),
            run: None,
            is_substitution_held: false,
            line_place: None,
            line: EmptyLine::Blank,
            marks: Vec::new(),
            next_mark: 0,
            #[cfg(test)]
            origins: Vec::new(),
        }
    }

    pub fn section_count(&self) -> usize {
        self.sections.len()
    }

    /// The text that positions count from, which leaves out a byte order mark.
    pub fn section_text(&self, section: usize) -> Option<String> {
        Some(self.sections.get(section)?.text.to_string())
    }

    /// The same text with its blocks.
    pub(crate) fn parsed(&self, section: usize) -> Option<Arc<Parsed>> {
        let section = self.sections.get(section)?;
        Some(section.parsed.get(|| section.text.to_string()))
    }

    /// The same texts without anything to undo, for reading them on another thread. This is quick,
    /// and the copy shares what's already known about the text.
    #[must_use]
    pub fn without_history(&self) -> Self {
        Self {
            sections: self.sections.clone(),
            ..Self::new([])
        }
    }

    /// The exact text to save, which includes a byte order mark if the file had one.
    pub fn file_text(&self, section: usize) -> Option<String> {
        let section = self.sections.get(section)?;
        let mut text = String::new();
        if section.has_byte_order_mark {
            text.push(BYTE_ORDER_MARK);
        }
        text.extend(section.text.chunks());
        Some(text)
    }

    /// Makes every edit in the change, or none of them if it returns an error.
    pub fn apply(&mut self, change: Change) -> Result<(), EditError> {
        self.apply_between(change, EmptyLine::Blank, EmptyLine::Blank)
    }

    /// Does the same, and remembers for undo and redo which empty line the cursor is on before the
    /// change and after it.
    pub(crate) fn apply_between(
        &mut self,
        change: Change,
        line_before: EmptyLine,
        line_after: EmptyLine,
    ) -> Result<(), EditError> {
        let mut sections = self.sections.clone();
        let inverse = write(&mut sections, &change)?;
        if change.edits.iter().all(Edit::does_nothing) {
            self.end_run();
            return Ok(());
        }
        let run = match change.origin {
            Origin::Typing => Some(Run::Inserting),
            Origin::Deleting => Some(Run::Deleting),
            _ => None,
        };
        self.sections = sections;
        self.move_marks(&change);
        self.redo.clear();
        self.line_place = None;
        self.line = line_after;
        #[cfg(test)]
        self.origins.push(change.origin);

        let last = self.undo.last().and_then(|step| step.changes.last());
        let joins_run = run.is_some()
            && run == self.run
            && last.is_some_and(|latest| latest.selection_before == change.selection_before);
        if std::mem::take(&mut self.is_substitution_held) && joins_run {
            self.release_substitution();
        }
        match self.undo.last_mut() {
            Some(step) if joins_run => {
                step.changes.push(inverse);
                step.left_line = line_after;
            }
            _ => self.undo.push(Step {
                changes: vec![inverse],
                restored_line: line_before,
                left_line: line_after,
            }),
        }
        self.run = run;
        Ok(())
    }

    /// Makes a change that the system made to what the writer just typed. It's an undo step of its
    /// own until the writer types on, and then it undoes along with the typing.
    pub(crate) fn apply_substitution(&mut self, change: Change) -> Result<(), EditError> {
        let (run, line) = (self.run, self.line);
        self.apply_between(change, line, line)?;
        if run == Some(Run::Inserting) {
            self.run = run;
            self.is_substitution_held = true;
        }
        Ok(())
    }

    fn release_substitution(&mut self) {
        if self.undo.len() < 2 {
            return;
        }
        if let Some(substitution) = self.undo.pop()
            && let Some(below) = self.undo.last_mut()
        {
            below.changes.extend(substitution.changes);
            below.left_line = substitution.left_line;
        }
    }

    /// Keeps a selection with the text it's in, through every change, undo and redo, until
    /// [`Self::forget_mark`].
    ///
    /// A cursor stays before text that's added right at it, and goes after text that replaces
    /// what was before it. A selection keeps the same text selected, so text added at either end
    /// stays out of it. If a change replaces or splits what's selected, or the text around a
    /// cursor, the mark becomes a cursor at the start of the new text. If another app made that
    /// change, the mark is lost, because nothing says where in the new text its place is.
    pub fn mark(&mut self, selection: Selection) -> Mark {
        let mark = Mark(self.next_mark);
        self.next_mark = self.next_mark.saturating_add(1);
        self.marks.push((mark, Some(selection)));
        mark
    }

    /// Where a marked selection is now, with each end at the start of a character. Returns `None`
    /// if the mark is lost or forgotten, or isn't one of this document's.
    pub fn marked(&self, mark: Mark) -> Option<Selection> {
        let (_, selection) = self.marks.iter().find(|(other, _)| *other == mark)?;
        let selection = (*selection)?;
        let at_character = |position: Position| {
            let text = self.section_text(position.section)?;
            let offset = character_start(&text, position.offset.min(text.len()));
            Some(Position { offset, ..position })
        };
        Some(Selection {
            anchor: at_character(selection.anchor)?,
            head: at_character(selection.head)?,
        })
    }

    pub fn forget_mark(&mut self, mark: Mark) {
        self.marks.retain(|(other, _)| *other != mark);
    }

    fn move_marks(&mut self, change: &Change) {
        for (_, selection) in &mut self.marks {
            *selection = selection.and_then(|selection| moved(selection, change));
        }
    }

    /// Takes in what another app wrote to a section's file, as one change with `Origin::Outside`,
    /// and returns where the selection is after it. `file_text` then gives exactly this text.
    ///
    /// The change covers only what's between the start and the end that both texts have. An end of
    /// the selection in there stays as far from the start of the draft as it was, or goes to the
    /// end of the change if that's shorter now. Undo doesn't bring back a byte order mark, because
    /// the writer can't see one.
    pub fn reload(
        &mut self,
        section: usize,
        file_text: &str,
        selection: Selection,
    ) -> Result<Selection, EditError> {
        self.check_selection(selection)?;
        let old = self
            .section_text(section)
            .ok_or(EditError::NoSuchPosition(Position { section, offset: 0 }))?;
        let without_mark = file_text.strip_prefix(BYTE_ORDER_MARK);
        let new = without_mark.unwrap_or(file_text);

        let mut selection_after = selection;
        if old != new {
            let start = common_start(&old, new);
            let shared_end = common_end(&old, new, start);
            let range = start..old.len().saturating_sub(shared_end);
            let new_end = new.len().saturating_sub(shared_end);
            for position in [&mut selection_after.anchor, &mut selection_after.head] {
                if position.section != section || position.offset <= range.start {
                    continue;
                }
                position.offset = match position.offset.checked_sub(range.end) {
                    Some(past_change) => new_end.saturating_add(past_change),
                    None => character_start(new, position.offset.min(new_end)),
                };
            }
            self.apply(Change {
                edits: vec![Edit {
                    section,
                    text: new.get(start..new_end).unwrap_or_default().into(),
                    range,
                }],
                origin: Origin::Outside,
                selection_before: selection,
                selection_after,
            })?;
        }
        if let Some(section) = self.sections.get_mut(section) {
            section.has_byte_order_mark = without_mark.is_some();
        }
        Ok(selection_after)
    }

    pub(crate) fn steps_start(&mut self) -> StepsStart {
        self.end_run();
        StepsStart {
            sections: self.sections.clone(),
            step_count: self.undo.len(),
            redo: self.redo.clone(),
        }
    }

    /// Makes one undo step of the changes since `start`. Undoing it selects what was selected
    /// before. Returns whether the text is any different.
    pub(crate) fn join_steps(&mut self, start: StepsStart, selection: Selection) -> bool {
        self.end_run();
        let steps = self.undo.split_off(start.step_count.min(self.undo.len()));
        if self.sections == start.sections {
            self.redo = start.redo;
            return false;
        }
        let (first, last) = (steps.first(), steps.last());
        let restored_line = first.map_or(EmptyLine::Blank, |step| step.restored_line);
        let left_line = last.map_or(EmptyLine::Blank, |step| step.left_line);
        let changes = steps.into_iter().flat_map(|step| step.changes);
        let mut changes: Vec<Change> = changes.collect();
        if let Some(first) = changes.first_mut() {
            first.selection_after = selection;
        }
        self.undo.push(Step {
            changes,
            restored_line,
            left_line,
        });
        true
    }

    /// Does the same for changes of which the last added a line break or a new paragraph at
    /// `place`.
    pub(crate) fn finish_line(&mut self, start: StepsStart, selection: Selection, place: Place) {
        if self.join_steps(start, selection) {
            self.line_place = Some(place);
        }
    }

    /// Lets Backspace right after the last change take it back, as it does a new line, and leave
    /// the cursor at `place`.
    pub(crate) fn finish_taken_back(&mut self, place: Place) {
        self.line_place = Some(place);
    }

    /// Sets what redoing the last change selects. The place can depend on the text after the change.
    pub(crate) fn finish_selection(&mut self, selection: Selection) {
        // The history holds the reverse of each change.
        let last = self.undo.last_mut();
        let last = last.and_then(|step| step.changes.last_mut());
        if let Some(last) = last {
            last.selection_before = selection;
        }
    }

    /// The change that takes back a line break or a new paragraph and where the cursor was before
    /// it, if nothing has changed since and the cursor is still after it.
    pub(crate) fn line_before(&self, cursor: Position) -> Option<(&Change, Place)> {
        let change = self.undo.last()?.changes.last()?;
        (change.selection_before == Selection::cursor(cursor)).then_some((change, self.line_place?))
    }

    /// Makes the next key press start a new undo step.
    ///
    /// Call this when the writer pauses or moves the cursor. The document has no clock, and it
    /// can't see a cursor that moves away and back.
    pub fn end_run(&mut self) {
        self.run = None;
        self.is_substitution_held = false;
    }

    /// Whether the last change was typing or deleting that the next key press can still join, as
    /// opposed to a paste, a command, undo or a pause.
    pub fn is_in_run(&self) -> bool {
        self.run.is_some()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub(crate) fn has_same_text(&self, other: &Self) -> bool {
        self.sections == other.sections
    }

    /// Returns the changes it made, in order. There are none if there was nothing to undo.
    pub fn undo(&mut self) -> Result<Vec<Change>, EditError> {
        self.end_run();
        let step = self.undo.last();
        let line = step.map_or(self.line, |step| step.restored_line);
        let changes = revert(&mut self.sections, &mut self.undo, &mut self.redo)?;
        changes.iter().for_each(|change| self.move_marks(change));
        self.line = line;
        self.line_place = self.line_place.filter(|_| changes.is_empty());
        Ok(changes)
    }

    /// Returns the changes it made, in order. There are none if there was nothing to redo.
    pub fn redo(&mut self) -> Result<Vec<Change>, EditError> {
        self.end_run();
        let step = self.redo.last();
        let line = step.map_or(self.line, |step| step.restored_line);
        let changes = revert(&mut self.sections, &mut self.redo, &mut self.undo)?;
        changes.iter().for_each(|change| self.move_marks(change));
        self.line = line;
        self.line_place = self.line_place.filter(|_| changes.is_empty());
        Ok(changes)
    }

    /// The empty line that the last change, undo or redo left the cursor on. The cursor can have
    /// moved since.
    pub(crate) fn line(&self) -> EmptyLine {
        self.line
    }

    /// The start of the character before a position, or the same position at the start of a
    /// section.
    ///
    /// A character here is what a reader sees as one, such as an emoji made of several code
    /// points or a Windows line ending.
    pub fn previous_character(&self, position: Position) -> Result<Position, EditError> {
        let section = self.section(position)?;
        let find = || {
            let Some(before) = position.offset.checked_sub(1) else {
                return Some(0);
            };
            let line = section.slice(section.line_start(before)?..position.offset)?;
            let character = line.graphemes(true).next_back()?;
            position.offset.checked_sub(character.len())
        };
        let offset = find().ok_or(EditError::NoSuchPosition(position))?;
        Ok(Position { offset, ..position })
    }

    /// The end of the character after a position, or the same position at the end of a section.
    pub fn next_character(&self, position: Position) -> Result<Position, EditError> {
        let section = self.section(position)?;
        let find = || {
            let line = section.slice(position.offset..section.line_end(position.offset)?)?;
            let length = line.graphemes(true).next().map_or(0, str::len);
            position.offset.checked_add(length)
        };
        let offset = find().ok_or(EditError::NoSuchPosition(position))?;
        Ok(Position { offset, ..position })
    }

    /// The line ending that a new line at this position should use.
    ///
    /// A section with mixed endings gives the one before the position, or else the one after. A
    /// carriage return alone doesn't count as one, but after it, a line feed alone would only make
    /// it longer.
    pub fn line_ending(&self, position: Position) -> Result<&'static str, EditError> {
        let section = self.section(position)?;
        let find = || {
            let line_start = section.line_start(position.offset)?;
            let line = match line_start.checked_sub(1) {
                Some(before) => section.line_start(before)?..line_start,
                None => line_start..section.line_end(position.offset)?,
            };
            section.slice(line)
        };
        let line = find().ok_or(EditError::NoSuchPosition(position))?;
        let before = position.offset.checked_sub(1);
        let before = before.and_then(|before| section.slice(before..position.offset));
        let is_after_return = before.is_some_and(|before| before == "\r");
        Ok(if line.ends_with("\r\n") || is_after_return {
            "\r\n"
        } else {
            "\n"
        })
    }

    pub(crate) fn check_selection(&self, selection: Selection) -> Result<(), EditError> {
        check_selection(&self.sections, selection)
    }

    fn section(&self, position: Position) -> Result<&Section, EditError> {
        self.sections
            .get(position.section)
            .ok_or(EditError::NoSuchPosition(position))
    }
}

/// How many bytes two texts have in common at their start, without cutting a character of either.
pub(crate) fn common_start(one: &str, other: &str) -> usize {
    let pairs = one.bytes().zip(other.bytes());
    let mut length = pairs.take_while(|(one, other)| one == other).count();
    while !(is_between_characters(one, length) && is_between_characters(other, length)) {
        length = length.saturating_sub(1);
    }
    length
}

/// The same at their end, without going back into the first `start` bytes.
pub(crate) fn common_end(one: &str, other: &str, start: usize) -> usize {
    let shorter = one.len().min(other.len());
    let pairs = one.bytes().rev().zip(other.bytes().rev());
    let pairs = pairs.take(shorter.saturating_sub(start));
    let mut length = pairs.take_while(|(one, other)| one == other).count();
    let is_apart = |text: &str, length| {
        let offset = text.len().saturating_sub(length);
        is_between_characters(text, offset)
    };
    while !(is_apart(one, length) && is_apart(other, length)) {
        length = length.saturating_sub(1);
    }
    length
}

fn character_start(text: &str, mut offset: usize) -> usize {
    while !is_between_characters(text, offset) {
        offset = offset.saturating_sub(1);
    }
    offset
}

/// Always true at both ends of the text.
fn is_between_characters(text: &str, offset: usize) -> bool {
    offset == 0
        || offset == text.len()
        || text.is_char_boundary(offset)
            && GraphemeCursor::new(offset, text.len(), true).is_boundary(text, 0) == Ok(true)
}

/// Makes a change and returns the one that takes it back.
///
/// Every change to a draft goes through here. If it fails, some edits may already be made, so
/// callers pass a copy of the sections.
fn write(sections: &mut [Section], change: &Change) -> Result<Change, EditError> {
    check_selection(sections, change.selection_before)?;
    let mut edits = Vec::with_capacity(change.edits.len());
    let mut section_index = 0;
    let mut old_end: usize = 0;
    let mut new_end: usize = 0;
    for edit in &change.edits {
        if edit.section < section_index || edit.range.start > edit.range.end {
            return Err(EditError::EditsOutOfOrder);
        }
        if edit.section > section_index {
            section_index = edit.section;
            old_end = 0;
            new_end = 0;
        }
        let unchanged = edit
            .range
            .start
            .checked_sub(old_end)
            .ok_or(EditError::EditsOutOfOrder)?;
        let start = new_end.saturating_add(unchanged);
        let end = start.saturating_add(edit.range.len());
        let no_position = |offset| {
            EditError::NoSuchPosition(Position {
                section: edit.section,
                offset,
            })
        };
        let section = sections
            .get_mut(edit.section)
            .ok_or(no_position(edit.range.start))?;
        let first = section
            .character_index(start)
            .ok_or(no_position(edit.range.start))?;
        let last = section
            .character_index(end)
            .ok_or(no_position(edit.range.end))?;
        let replaced = section
            .replace(first..last, &edit.text)
            .ok_or(no_position(edit.range.start))?;
        old_end = edit.range.end;
        new_end = start.saturating_add(edit.text.len());
        edits.push(Edit {
            section: edit.section,
            range: start..new_end,
            text: replaced,
        });
    }
    check_selection(sections, change.selection_after)?;
    Ok(Change {
        edits,
        origin: Origin::Undo,
        selection_before: change.selection_after,
        selection_after: change.selection_before,
    })
}

/// Where a marked selection is after a change, or `None` if another app changed the text at it.
fn moved(selection: Selection, change: &Change) -> Option<Selection> {
    let (start, end) = (selection.start(), selection.end());
    let is_at = |edit: &Edit| {
        let at = |offset| Position {
            section: edit.section,
            offset,
        };
        let (edit_start, edit_end) = (at(edit.range.start), at(edit.range.end));
        if edit.range.is_empty() {
            start < edit_start && edit_start < end
        } else {
            edit_start < end && start < edit_end
        }
    };
    if !change.edits.iter().any(is_at) {
        let moved = |position| moved_position(position, change, position == start && start != end);
        return Some(Selection {
            anchor: moved(selection.anchor),
            head: moved(selection.head),
        });
    }
    let is_known = change.origin != Origin::Outside;
    is_known.then(|| Selection::cursor(moved_position(start, change, false)))
}

/// Where a place is after a change. It's at the start of text that replaces what's around it, and
/// before text that's added right at it, or after that if `goes_after`.
fn moved_position(position: Position, change: &Change, goes_after: bool) -> Position {
    let mut added: usize = 0;
    let mut removed: usize = 0;
    let edits = change.edits.iter();
    for edit in edits.filter(|edit| edit.section == position.section) {
        let is_added_here = edit.range.is_empty() && edit.range.start == position.offset;
        if position.offset <= edit.range.start && !(is_added_here && goes_after) {
            break;
        }
        if position.offset < edit.range.end {
            let offset = edit.range.start.saturating_add(added);
            return Position {
                offset: offset.saturating_sub(removed),
                ..position
            };
        }
        added = added.saturating_add(edit.text.len());
        removed = removed.saturating_add(edit.range.len());
    }
    let offset = position.offset.saturating_add(added);
    Position {
        offset: offset.saturating_sub(removed),
        ..position
    }
}

fn check_selection(sections: &[Section], selection: Selection) -> Result<(), EditError> {
    for position in [selection.anchor, selection.head] {
        sections
            .get(position.section)
            .and_then(|section| section.character_index(position.offset))
            .ok_or(EditError::NoSuchPosition(position))?;
    }
    Ok(())
}

fn revert(
    sections: &mut Vec<Section>,
    from: &mut Vec<Step>,
    to: &mut Vec<Step>,
) -> Result<Vec<Change>, EditError> {
    let Some(step) = from.last() else {
        return Ok(Vec::new());
    };
    let mut reverted = sections.clone();
    let inverse = step
        .changes
        .iter()
        .rev()
        .map(|change| write(&mut reverted, change))
        .collect::<Result<_, _>>()?;
    *sections = reverted;
    to.push(Step {
        changes: inverse,
        restored_line: step.left_line,
        left_line: step.restored_line,
    });
    let mut changes = from.pop().map_or(Vec::new(), |step| step.changes);
    changes.reverse();
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Outcome, ViewMode, Viewpoint};

    fn position(section: usize, offset: usize) -> Position {
        Position { section, offset }
    }

    fn edit(section: usize, range: Range<usize>, text: &str) -> Edit {
        Edit {
            section,
            range,
            text: text.into(),
        }
    }

    fn change(edits: Vec<Edit>) -> Change {
        Change {
            edits,
            origin: Origin::Command,
            selection_before: Selection::cursor(position(0, 0)),
            selection_after: Selection::cursor(position(0, 0)),
        }
    }

    /// Runs a command in faded mode, and returns the selection it leaves.
    fn run(
        command: &Command,
        document: &mut Document,
        selection: Selection,
    ) -> Result<Selection, EditError> {
        let mut viewpoint = Viewpoint::new(document, selection, ViewMode::Faded);
        let outcome = command.run(document, &mut viewpoint)?;
        assert_eq!(outcome, Outcome::Done);
        Ok(viewpoint.selection())
    }

    fn texts(document: &Document) -> Vec<String> {
        (0..document.section_count())
            .map(|section| document.section_text(section).unwrap())
            .collect()
    }

    #[test]
    fn edits_in_one_change_use_positions_from_before_it() {
        let mut document = Document::new(["one two", "three"]);

        document
            .apply(change(vec![
                edit(0, 0..0, "a"),
                edit(0, 0..0, "b"),
                edit(0, 0..3, "1"),
                edit(0, 3..4, ""),
                edit(0, 7..7, "!"),
                edit(1, 1..5, ""),
            ]))
            .unwrap();
        assert_eq!(texts(&document), ["ab1two!", "t"]);

        let undone = document.undo().unwrap();
        assert_eq!(texts(&document), ["one two", "three"]);
        assert!(undone.iter().all(|change| change.origin == Origin::Undo));

        document.redo().unwrap();
        assert_eq!(texts(&document), ["ab1two!", "t"]);
    }

    #[test]
    fn only_typing_and_deleting_are_in_a_run() {
        let mut document = Document::new(["one"]);
        let end = Selection::cursor(position(0, 3));
        assert!(!document.is_in_run());
        let typed = run(&Command::Type("s".into()), &mut document, end).unwrap();
        assert!(document.is_in_run());
        run(&Command::Undo, &mut document, typed).unwrap();
        assert!(!document.is_in_run());
        let end = run(&Command::Paste("two".into()), &mut document, end).unwrap();
        assert!(!document.is_in_run());
        run(&Command::Backspace, &mut document, end).unwrap();
        assert!(document.is_in_run());
        document.end_run();
        assert!(!document.is_in_run());
    }

    #[test]
    fn a_change_that_fails_leaves_everything_alone() {
        let mut document = Document::new(["héllo", "b"]);
        document.apply(change(vec![edit(1, 0..0, "a")])).unwrap();
        document.undo().unwrap();

        let no_position =
            |section, offset| Err(EditError::NoSuchPosition(position(section, offset)));
        let good = edit(0, 0..1, "");
        for (edits, error) in [
            (vec![good.clone(), edit(0, 7..7, "x")], no_position(0, 7)),
            (vec![good.clone(), edit(0, 2..3, "x")], no_position(0, 2)),
            (vec![good.clone(), edit(2, 0..0, "x")], no_position(2, 0)),
            (vec![edit(0, 0..99, "x")], no_position(0, 99)),
            (vec![good.clone(), edit(0, 1..2, "x")], no_position(0, 2)),
            (vec![edit(7, 0..0, "")], no_position(7, 0)),
            (vec![edit(0, 2..2, "")], no_position(0, 2)),
            (
                vec![edit(0, Range { start: 4, end: 3 }, "")],
                Err(EditError::EditsOutOfOrder),
            ),
            (
                vec![good.clone(), edit(0, usize::MAX..usize::MAX, "x")],
                no_position(0, usize::MAX),
            ),
            (
                vec![edit(0, 0..3, ""), edit(0, 1..1, "x")],
                Err(EditError::EditsOutOfOrder),
            ),
            (
                vec![edit(1, 0..1, ""), good.clone()],
                Err(EditError::EditsOutOfOrder),
            ),
            (
                vec![good.clone(), edit(0, Range { start: 4, end: 3 }, "x")],
                Err(EditError::EditsOutOfOrder),
            ),
        ] {
            assert_eq!(document.apply(change(edits)), error);
        }
        for edits in [vec![], vec![edit(1, 0..0, "")], vec![edit(1, 0..1, "")]] {
            let mut before = change(edits.clone());
            before.selection_before = Selection::cursor(position(1, 2));
            assert_eq!(document.apply(before), no_position(1, 2));
            let mut after = change(edits);
            after.selection_after = Selection::cursor(position(1, 2));
            assert_eq!(document.apply(after), no_position(1, 2));
        }

        assert_eq!(texts(&document), ["héllo", "b"]);
        document.redo().unwrap();
        assert_eq!(texts(&document), ["héllo", "ab"]);
    }

    #[test]
    fn a_mark_stays_with_its_text_through_changes() {
        let cursor = |offset| Selection::cursor(position(0, offset));
        let selection = |start, end| Selection {
            anchor: position(0, start),
            head: position(0, end),
        };
        for (edits, then, expected) in [
            (vec![], selection(4, 7), selection(4, 7)),
            (vec![edit(0, 7..7, "!x")], cursor(7), cursor(7)),
            (vec![edit(0, 3..3, ",")], cursor(7), cursor(8)),
            (vec![edit(0, 1..3, "")], cursor(7), cursor(5)),
            (
                vec![edit(0, 0..0, "X"), edit(0, 13..13, "Y")],
                cursor(7),
                cursor(8),
            ),
            (vec![edit(0, 4..7, "2")], cursor(7), cursor(5)),
            (vec![edit(0, 4..7, "2")], cursor(4), cursor(4)),
            (vec![edit(0, 4..7, "2")], cursor(6), cursor(4)),
            (vec![edit(0, 4..7, "!")], selection(4, 7), cursor(4)),
            (vec![edit(0, 2..5, "!")], selection(7, 4), cursor(2)),
            (vec![edit(0, 5..5, "!")], selection(4, 7), cursor(4)),
            (vec![edit(0, 4..4, "!")], selection(7, 4), selection(8, 5)),
            (vec![edit(0, 7..7, "!")], selection(4, 7), selection(4, 7)),
            (vec![edit(0, 11..12, "é")], cursor(13), cursor(14)),
        ] {
            let mut document = Document::new(["one two three"]);
            let mark = document.mark(then);
            document.apply(change(edits.clone())).unwrap();
            assert_eq!(document.marked(mark), Some(expected), "{edits:?}");
        }
    }

    #[test]
    fn a_mark_stays_before_the_same_letters_typed_before_it() {
        let mut document = Document::new(["abab"]);
        let mark = document.mark(Selection::cursor(position(0, 2)));
        document.apply(change(vec![edit(0, 0..0, "ab")])).unwrap();
        assert_eq!(texts(&document), ["ababab"]);
        assert_eq!(
            document.marked(mark),
            Some(Selection::cursor(position(0, 4)))
        );
    }

    #[test]
    fn a_mark_follows_undo_and_redo_and_is_lost_where_another_app_writes() {
        let cursor = |offset| Selection::cursor(position(0, offset));
        let mut document = Document::new(["one two three"]);
        document.apply(change(vec![edit(0, 0..0, "So ")])).unwrap();
        document.apply(change(vec![edit(0, 7..10, "2")])).unwrap();
        let mark = document.mark(cursor(8));
        let other = document.mark(cursor(2));
        document.undo().unwrap();
        assert_eq!(document.marked(mark), Some(cursor(10)));
        document.undo().unwrap();
        assert_eq!(document.marked(mark), Some(cursor(7)));
        assert_eq!(document.marked(other), Some(cursor(0)));
        document.redo().unwrap();
        document.redo().unwrap();
        assert_eq!(document.marked(mark), Some(cursor(8)));

        document
            .reload(0, "So one 2 three\nmore", cursor(0))
            .unwrap();
        assert_eq!(document.marked(mark), Some(cursor(8)));
        document.reload(0, "So other\nmore", cursor(0)).unwrap();
        assert_eq!(document.marked(mark), None);
        document.undo().unwrap();
        assert_eq!(document.marked(mark), None);
        assert_eq!(document.marked(other), Some(cursor(0)));
        document.forget_mark(other);
        assert_eq!(document.marked(other), None);
        assert_eq!(Document::new(["So one"]).marked(mark), None);
    }

    #[test]
    fn a_mark_is_read_at_the_start_of_a_character() {
        let mut document = Document::new(["cafe"]);
        let mark = document.mark(Selection::cursor(position(0, 4)));
        document
            .apply(change(vec![edit(0, 4..4, "\u{301}")]))
            .unwrap();
        assert_eq!(
            document.marked(mark),
            Some(Selection::cursor(position(0, 3)))
        );
    }

    #[test]
    fn typing_somewhere_else_starts_a_new_step() {
        let mut document = Document::new(["", ""]);
        for section in [0, 1] {
            let cursor = Selection::cursor(position(section, 0));
            run(&Command::Type("a".into()), &mut document, cursor).unwrap();
        }

        document.undo().unwrap();

        assert_eq!(texts(&document), ["a", ""]);
    }

    #[test]
    fn undo_restores_which_way_a_selection_goes() {
        let backward = Selection {
            anchor: position(1, 1),
            head: position(0, 1),
        };
        let mut document = Document::new(["one", "two"]);

        let cursor = run(&Command::Backspace, &mut document, backward).unwrap();
        assert_eq!(cursor, Selection::cursor(position(0, 1)));
        assert_eq!(run(&Command::Undo, &mut document, cursor), Ok(backward));
    }

    #[test]
    fn a_position_that_does_not_exist_is_an_error() {
        for position in [position(0, 1), position(0, 9), position(1, 0)] {
            let mut document = Document::new(["é"]);
            for command in [
                Command::Type("a".into()),
                Command::NewLine,
                Command::Backspace,
                Command::Delete,
            ] {
                let result = run(&command, &mut document, Selection::cursor(position));
                assert_eq!(result, Err(EditError::NoSuchPosition(position)));
            }
            assert_eq!(texts(&document), ["é"]);
        }
        let mut empty = Document::new([]);
        let result = run(
            &Command::Delete,
            &mut empty,
            Selection::cursor(position(0, 0)),
        );
        assert_eq!(result, Err(EditError::NoSuchPosition(position(0, 0))));
    }

    #[test]
    fn a_selection_that_does_not_exist_is_an_error() {
        for (texts_before, start, end, missing) in [
            (
                ["one", "two"],
                position(0, 5),
                position(1, 0),
                position(0, 5),
            ),
            (
                ["one", "two"],
                position(0, 3),
                position(2, 0),
                position(2, 0),
            ),
            (
                ["one", "two"],
                position(0, 1),
                position(0, 5),
                position(0, 5),
            ),
            (["one", "é"], position(0, 1), position(1, 1), position(1, 1)),
        ] {
            for (anchor, head) in [(start, end), (end, start)] {
                let mut document = Document::new(texts_before);
                for command in [
                    Command::Type("a".into()),
                    Command::NewLine,
                    Command::Backspace,
                    Command::Delete,
                ] {
                    let result = run(&command, &mut document, Selection { anchor, head });
                    assert_eq!(result, Err(EditError::NoSuchPosition(missing)));
                }
                assert_eq!(texts(&document), texts_before);
            }
        }
    }

    #[test]
    fn keeps_a_byte_order_mark_out_of_positions() {
        let mut document = Document::new(["\u{feff}one"]);
        assert_eq!(document.section_text(0).unwrap(), "one");

        document.apply(change(vec![edit(0, 0..3, "")])).unwrap();

        assert_eq!(document.file_text(0).unwrap(), "\u{feff}");
    }

    #[test]
    fn a_reload_changes_only_what_differs() {
        for (before, after, edited) in [
            ("one two three", "one 2 three", edit(0, 4..7, "2")),
            ("one three", "one two three", edit(0, 5..5, "wo t")),
            ("one", "one\n", edit(0, 3..3, "\n")),
            ("aaa", "aa", edit(0, 2..3, "")),
            ("", "one", edit(0, 0..0, "one")),
            ("one", "", edit(0, 0..3, "")),
            ("caf\u{e9}", "caf\u{e8}", edit(0, 3..5, "\u{e8}")),
            ("e", "e\u{301}", edit(0, 0..1, "e\u{301}")),
            ("👍🏽 a", "👍🏿 a", edit(0, 0..8, "👍🏿")),
            ("a\r\nb", "a\nb", edit(0, 1..3, "\n")),
            ("a\rb", "a\r\nb", edit(0, 1..2, "\r\n")),
        ] {
            let mut document = Document::new([before]);
            let start = Selection::cursor(position(0, 0));

            assert_eq!(document.reload(0, after, start), Ok(start));

            assert_eq!(document.file_text(0).unwrap(), after);
            assert_eq!(document.origins, [Origin::Outside]);
            document.undo().unwrap();
            assert_eq!(document.file_text(0).unwrap(), before);
            assert_eq!(document.redo().unwrap()[0].edits, [edited], "{before:?}");
        }
    }

    #[test]
    fn a_reload_keeps_the_selection_on_its_text() {
        for (before, after, selected, kept) in [
            ("one two three", "one 2 three", (1, 2), (1, 2)),
            ("one two three", "one 2 three", (8, 13), (6, 11)),
            ("one two three", "one 2 three", (13, 8), (11, 6)),
            ("one two three", "zero one two three", (4, 7), (9, 12)),
            ("one two three", "one", (13, 13), (3, 3)),
            ("one two", "one 👍🏽!", (4, 6), (4, 4)),
        ] {
            let selection = |(anchor, head)| Selection {
                anchor: position(0, anchor),
                head: position(0, head),
            };
            let mut document = Document::new([before, "four"]);

            let result = document.reload(0, after, selection(selected));

            assert_eq!(result, Ok(selection(kept)), "{before:?} to {after:?}");
            let elsewhere = Selection::cursor(position(1, 4));
            assert_eq!(document.reload(0, before, elsewhere), Ok(elsewhere));
        }
    }

    #[test]
    fn a_reload_takes_the_byte_order_mark_of_the_file() {
        let mut cursor = Selection::cursor(position(0, 1));
        let mut document = Document::new(["one"]);
        for text in [
            "\u{feff}one",
            "one",
            "\u{feff}\u{feff}one",
            "\u{feff}two",
            "o",
        ] {
            cursor = document.reload(0, text, cursor).unwrap();
            assert_eq!(document.file_text(0).unwrap(), text);
        }

        let mut document = Document::new(["\u{feff}one"]);
        document.reload(0, "one", cursor).unwrap();
        assert_eq!(document.undo(), Ok(vec![]));
        assert_eq!(document.file_text(0).unwrap(), "one");
    }

    #[test]
    fn a_reload_that_fails_changes_nothing() {
        let mut document = Document::new(["one"]);
        let missing = Selection::cursor(position(0, 9));
        let result = document.reload(0, "\u{feff}two", missing);
        assert_eq!(result, Err(EditError::NoSuchPosition(position(0, 9))));
        let cursor = Selection::cursor(position(0, 0));
        let result = document.reload(1, "two", cursor);
        assert_eq!(result, Err(EditError::NoSuchPosition(position(1, 0))));
        assert_eq!(document.file_text(0).unwrap(), "one");
    }

    #[test]
    fn only_a_paste_is_labelled_as_one() {
        let text = "one *two* three\n\n- four\n- five\n\n`six`";
        let commands = [
            "edit.new_line",
            "edit.line_break",
            "edit.backspace",
            "edit.delete",
            "edit.indent",
            "edit.outdent",
            "edit.undo",
            "edit.redo",
            "format.bold",
            "format.italic",
            "format.strikethrough",
            "format.code",
            "block.heading_1",
            "block.bulleted_list",
            "block.numbered_list",
            "block.quote",
            "block.paragraph",
            "view.hidden",
            "view.faded",
        ];
        let commands = commands.map(|name| Command::from_name(name, None).unwrap());
        let typed = ["x", " ", "*", "\n", "- seven\n\neight"];
        let typed = typed.map(|text| Command::Type(text.into()));
        let pasted = ["x", "*seven*", "- seven\n\neight", " ", "\n\n"];
        let pasted = pasted.map(|text| Command::Paste(text.into()));
        let ends = [(0, 0), (0, 6), (0, 28), (17, 28), (30, 34)];

        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            for (start, end) in ends {
                for command in commands.iter().chain(&typed).chain(&pasted) {
                    let mut document = Document::new([text, "nine"]);
                    let selection = Selection {
                        anchor: position(0, start),
                        head: position(0, end),
                    };
                    let mut viewpoint = Viewpoint::new(&document, selection, mode);
                    let outcome = command.run(&mut document, &mut viewpoint).unwrap();
                    assert_eq!(outcome, Outcome::Done, "{command:?} over {start}..{end}");
                    let changes = usize::from(texts(&document) != [text, "nine"]);
                    match command {
                        Command::Paste(_) => {
                            assert_eq!(document.origins, vec![Origin::Paste; changes]);
                        }
                        _ => assert!(!document.origins.contains(&Origin::Paste)),
                    }
                }
            }
        }
    }

    #[test]
    fn a_paste_over_sections_is_one_change() {
        let mut document = Document::new(["one", "two", "three"]);
        let selection = Selection {
            anchor: position(0, 1),
            head: position(2, 2),
        };

        run(&Command::Paste("x\n\ny".into()), &mut document, selection).unwrap();

        assert_eq!(texts(&document), ["ox\n\ny", "", "ree"]);
        assert_eq!(document.origins, [Origin::Paste]);
    }

    #[test]
    fn a_paste_is_an_undo_step_between_two_runs_of_typing() {
        let mut document = Document::new([""]);
        let cursor = Selection::cursor(position(0, 0));
        let mut viewpoint = Viewpoint::new(&document, cursor, ViewMode::Hidden);
        let keys = ["a", "b"].map(|key| Command::Type(key.into()));
        let paste = Command::Paste("c".into());
        for command in keys.iter().chain([&paste, &paste]).chain(&keys) {
            let outcome = command.run(&mut document, &mut viewpoint).unwrap();
            assert_eq!(outcome, Outcome::Done);
        }
        assert_eq!(texts(&document), ["abccab"]);

        for text in ["abcc", "abc", "ab", ""] {
            document.undo().unwrap();
            assert_eq!(texts(&document), [text]);
        }
    }
}
