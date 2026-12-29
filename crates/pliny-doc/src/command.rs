use std::{error::Error, fmt, ops::Range, sync::Arc};

use crate::{
    Change, Document, Edit, EditError, Format, Formats, Found, Origin, Position, ScreenPosition,
    Search, Selection, Substitutions, View, ViewMode,
    document::{EmptyLine, Place},
    formatting::{Edits, Replacement, Section, Typed},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Types one key press, which can hold more than one character.
    Type(String),
    /// Puts text in place of the selection, and reads it as markdown.
    Paste(String),
    /// Starts a paragraph or a list item, as Enter does. On an empty list item or an empty line of
    /// a quote, it leaves that instead.
    NewLine,
    /// Starts a line in the same paragraph or list item, as Shift+Enter does.
    LineBreak,
    /// Deletes the selection, or the character before the cursor. Right after a new paragraph or a
    /// line break, it takes that back.
    Backspace,
    /// Deletes the selection, or the character after the cursor.
    Delete,
    /// Deletes the selection, or everything from the start of the word before the cursor. At the
    /// start of a block it works like Backspace.
    DeleteWordBefore,
    /// Deletes the selection, or everything up to the end of the word after the cursor. At the end
    /// of a block it works like Delete.
    DeleteWordAfter,
    /// Deletes the selection, or everything between the cursor and a byte offset in its section. The
    /// caller says where a row on screen starts.
    DeleteTo(usize),
    /// Deletes the selection. [`Viewpoint::copy`] gives what to put on the clipboard.
    Cut,
    /// Moves the list items with the cursor or in the selection a level in, or indents the
    /// paragraphs, as Tab does. In code it types a tab.
    Indent,
    /// Moves list items a level out, or takes one indent off paragraphs.
    Outdent,
    Undo,
    Redo,
    /// Turns a format on for all of the selection, or off if all of it has the format already.
    /// With nothing selected, it applies to what the writer types next.
    Format(Format),
    /// Gives the paragraph with the cursor, or each one in the selection, a block format. If all of
    /// them have it already, it takes it off.
    Block(BlockFormat),
    View(ViewMode),
    /// Selects the first match of the viewpoint's search after the selection, or else the first of
    /// all.
    FindNext,
    /// Selects the last match of the search before the selection, or else the last of all.
    FindPrevious,
    /// Puts text in place of the selected match of the search, as typing over it would, and selects
    /// the next match. If the selection isn't a match, it only selects the next one. Line breaks in
    /// the text go in as spaces.
    Replace(String),
    /// Puts text in place of every match of the search, as one undo step, and leaves the cursor
    /// after the last one.
    ReplaceAll(String),
}

/// What a paragraph can be, or be in. It has at most one of a heading and a list, and can be in a
/// quote either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockFormat {
    /// The level is from 1 to 6.
    Heading(u8),
    BulletedList,
    NumberedList,
    Quote,
    /// No heading or list. This leaves quotes alone.
    Paragraph,
}

/// What a paragraph looks like as a whole. A heading in a quote is a heading here, and a list item
/// is text or a quote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParagraphStyle {
    Text,
    /// The level is from 1 to 6.
    Heading(u8),
    Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedStyle {
    /// Every paragraph has this one.
    Shared(ParagraphStyle),
    Mixed,
    /// There is no paragraph that can have a style, as in code or a table.
    Unavailable,
}

/// What the text at the cursor or in the selection has already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatState {
    /// The formats that [`Command::Format`] would take off.
    pub formats: Formats,
    /// Whether [`Command::Block`] would take the list off.
    pub is_bulleted_list: bool,
    pub is_numbered_list: bool,
    pub style: SelectedStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Outcome {
    Done,
    /// Nothing changed, because markdown has no way to format this selection, or because nothing
    /// in it can be formatted.
    CannotFormat,
    /// Nothing changed, because markdown has no way to write what would be left without the
    /// selection.
    CannotDelete,
    /// Nothing changed, because markdown has no way to write the pasted text in that place.
    CannotPaste,
}

/// Where a writer is in a document, and how they see it. Several can share one document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewpoint {
    selection: Selection,
    mode: ViewMode,
    /// What to type next with, if the text around the cursor doesn't say.
    formats: Option<Formats>,
    line: EmptyLine,
    substitutions: Arc<Substitutions>,
    search: Arc<Search>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandError {
    Unknown,
    NeedsText,
    NeedsOffset,
    TakesNoText,
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unknown => "there is no command with this name",
            Self::NeedsText => "this command needs text",
            Self::NeedsOffset => "this command needs a number of bytes",
            Self::TakesNoText => "this command doesn't take text",
        })
    }
}

impl Error for CommandError {}

impl Command {
    pub fn from_name(name: &str, text: Option<&str>) -> Result<Self, CommandError> {
        let command = match name {
            "edit.type" => {
                let text = text.filter(|text| !text.is_empty());
                return Ok(Self::Type(text.ok_or(CommandError::NeedsText)?.into()));
            }
            "edit.paste" => {
                return Ok(Self::Paste(text.ok_or(CommandError::NeedsText)?.into()));
            }
            "find.replace" => {
                return Ok(Self::Replace(text.ok_or(CommandError::NeedsText)?.into()));
            }
            "find.replace_all" => {
                return Ok(Self::ReplaceAll(
                    text.ok_or(CommandError::NeedsText)?.into(),
                ));
            }
            "edit.delete_to" => {
                let offset = text.and_then(|text| text.parse().ok());
                return Ok(Self::DeleteTo(offset.ok_or(CommandError::NeedsOffset)?));
            }
            "edit.new_line" => Self::NewLine,
            "edit.line_break" => Self::LineBreak,
            "edit.backspace" => Self::Backspace,
            "edit.delete" => Self::Delete,
            "edit.delete_word_before" => Self::DeleteWordBefore,
            "edit.delete_word_after" => Self::DeleteWordAfter,
            "edit.cut" => Self::Cut,
            "edit.indent" => Self::Indent,
            "edit.outdent" => Self::Outdent,
            "edit.undo" => Self::Undo,
            "edit.redo" => Self::Redo,
            "format.bold" => Self::Format(Format::Bold),
            "format.italic" => Self::Format(Format::Italic),
            "format.strikethrough" => Self::Format(Format::Strikethrough),
            "format.code" => Self::Format(Format::Code),
            "block.heading_1" => Self::Block(BlockFormat::Heading(1)),
            "block.heading_2" => Self::Block(BlockFormat::Heading(2)),
            "block.heading_3" => Self::Block(BlockFormat::Heading(3)),
            "block.heading_4" => Self::Block(BlockFormat::Heading(4)),
            "block.heading_5" => Self::Block(BlockFormat::Heading(5)),
            "block.heading_6" => Self::Block(BlockFormat::Heading(6)),
            "block.bulleted_list" => Self::Block(BlockFormat::BulletedList),
            "block.numbered_list" => Self::Block(BlockFormat::NumberedList),
            "block.quote" => Self::Block(BlockFormat::Quote),
            "block.paragraph" => Self::Block(BlockFormat::Paragraph),
            "view.hidden" => Self::View(ViewMode::Hidden),
            "view.faded" => Self::View(ViewMode::Faded),
            "find.next" => Self::FindNext,
            "find.previous" => Self::FindPrevious,
            _ => return Err(CommandError::Unknown),
        };
        match text {
            Some(_) => Err(CommandError::TakesNoText),
            None => Ok(command),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Type(_) => "edit.type",
            Self::Paste(_) => "edit.paste",
            Self::NewLine => "edit.new_line",
            Self::LineBreak => "edit.line_break",
            Self::Backspace => "edit.backspace",
            Self::Delete => "edit.delete",
            Self::DeleteWordBefore => "edit.delete_word_before",
            Self::DeleteWordAfter => "edit.delete_word_after",
            Self::DeleteTo(_) => "edit.delete_to",
            Self::Cut => "edit.cut",
            Self::Indent => "edit.indent",
            Self::Outdent => "edit.outdent",
            Self::Undo => "edit.undo",
            Self::Redo => "edit.redo",
            Self::Format(Format::Bold) => "format.bold",
            Self::Format(Format::Italic) => "format.italic",
            Self::Format(Format::Strikethrough) => "format.strikethrough",
            Self::Format(Format::Code) => "format.code",
            Self::Block(BlockFormat::Heading(0 | 1)) => "block.heading_1",
            Self::Block(BlockFormat::Heading(2)) => "block.heading_2",
            Self::Block(BlockFormat::Heading(3)) => "block.heading_3",
            Self::Block(BlockFormat::Heading(4)) => "block.heading_4",
            Self::Block(BlockFormat::Heading(5)) => "block.heading_5",
            Self::Block(BlockFormat::Heading(_)) => "block.heading_6",
            Self::Block(BlockFormat::BulletedList) => "block.bulleted_list",
            Self::Block(BlockFormat::NumberedList) => "block.numbered_list",
            Self::Block(BlockFormat::Quote) => "block.quote",
            Self::Block(BlockFormat::Paragraph) => "block.paragraph",
            Self::View(ViewMode::Hidden) => "view.hidden",
            Self::View(ViewMode::Faded) => "view.faded",
            Self::FindNext => "find.next",
            Self::FindPrevious => "find.previous",
            Self::Replace(_) => "find.replace",
            Self::ReplaceAll(_) => "find.replace_all",
        }
    }

    /// Changes the document, and moves the viewpoint to match. If it returns an error, nothing
    /// has changed.
    pub fn run(
        &self,
        document: &mut Document,
        viewpoint: &mut Viewpoint,
    ) -> Result<Outcome, EditError> {
        let selection = viewpoint.selection;
        document.check_selection(selection)?;
        match self {
            Self::Type(text) if !matches!(text.as_str(), "\n" | "\r" | "\r\n") => {
                if viewpoint.mode == ViewMode::Hidden
                    && selection.is_cursor()
                    && indents_instead(document, viewpoint, text)?
                {
                    return Ok(Outcome::Done);
                }
                let outcome =
                    replace_selection(document, viewpoint, Typed::Text(text), Origin::Typing)?;
                if outcome == Outcome::Done {
                    substitute(document, viewpoint, text)?;
                }
                return Ok(outcome);
            }
            Self::Type(_) | Self::NewLine => {
                return end_line_after_word(document, viewpoint, false);
            }
            Self::LineBreak => return end_line_after_word(document, viewpoint, true),
            Self::Paste(text) => return paste(document, viewpoint, text),
            Self::Backspace | Self::Delete => {
                let outcome = if selection.is_cursor() {
                    delete_beside(document, viewpoint, *self == Self::Backspace)?
                } else {
                    replace_selection(document, viewpoint, Typed::Nothing, Origin::Deleting)?
                };
                if outcome == Outcome::CannotDelete {
                    document.end_run();
                }
                return Ok(outcome);
            }
            Self::DeleteWordBefore | Self::DeleteWordAfter | Self::DeleteTo(_) | Self::Cut => {
                document.end_run();
                let outcome = self.delete_more(document, viewpoint);
                document.end_run();
                return outcome;
            }
            Self::Indent | Self::Outdent => {
                return change_indents(document, viewpoint, *self == Self::Indent);
            }
            Self::Undo => {
                let changes = document.undo()?;
                viewpoint.follow(document, &changes);
            }
            Self::Redo => {
                let changes = document.redo()?;
                viewpoint.follow(document, &changes);
            }
            Self::Format(format) => return toggle_format(document, viewpoint, *format),
            Self::Block(format) => return set_blocks(document, viewpoint, *format, None),
            Self::View(mode) => {
                viewpoint.mode = *mode;
                viewpoint.place(document, selection);
            }
            Self::FindNext | Self::FindPrevious => {
                find(document, viewpoint, *self == Self::FindNext);
            }
            Self::Replace(text) => return replace_found(document, viewpoint, text),
            Self::ReplaceAll(text) => return replace_all(document, viewpoint, text),
        }
        Ok(Outcome::Done)
    }

    fn delete_more(
        &self,
        document: &mut Document,
        viewpoint: &mut Viewpoint,
    ) -> Result<Outcome, EditError> {
        let selection = viewpoint.selection;
        let mode = viewpoint.mode;
        let cursor = selection.head;
        if !selection.is_cursor() {
            let shared = shared_formats(document, viewpoint)?;
            let outcome = replace_selection(document, viewpoint, Typed::Nothing, Origin::Deleting)?;
            // A paste gets the formatting that waits here, so what was cut can come back as it was.
            if *self == Self::Cut && outcome == Outcome::Done && mode == ViewMode::Hidden {
                viewpoint.formats = shared.or(viewpoint.formats);
            }
            return Ok(outcome);
        }
        let is_before = *self == Self::DeleteWordBefore;
        let to = match self {
            Self::DeleteTo(offset) => Some(*offset),
            Self::Cut => return Ok(Outcome::Done),
            _ => word_edge(document, cursor, mode, is_before),
        };
        let Some(to) = to else {
            return delete_beside(document, viewpoint, is_before);
        };
        let place = Position {
            offset: to,
            ..cursor
        };
        let selected = Selection {
            anchor: place.min(cursor),
            head: place.max(cursor),
        };
        document.check_selection(selected)?;
        if selected.is_cursor() {
            return Ok(Outcome::Done);
        }
        let selected = match mode {
            ViewMode::Hidden => with_whole_blocks(document, selected),
            ViewMode::Faded => selected,
        };
        let range = (selected.start(), selected.end());
        let origin = Origin::Deleting;
        replace(document, viewpoint, range, mode, Typed::Nothing, origin)
    }
}

/// The formatting that all of the selected text has, or `None` if there is no text in it.
fn shared_formats(
    document: &Document,
    viewpoint: &Viewpoint,
) -> Result<Option<Formats>, EditError> {
    let ends = (viewpoint.selection.start(), viewpoint.selection.end());
    let sections = sections_in(document, ends)?;
    let formats = sections
        .iter()
        .filter_map(|(_, section, range)| section.shared_formats(range));
    Ok(formats.reduce(Formats::intersection))
}

/// How far a deletion of the word beside a cursor goes, which is never past the cursor's block.
/// Returns `None` if the cursor is at the edge of that.
fn word_edge(
    document: &Document,
    cursor: Position,
    mode: ViewMode,
    is_before: bool,
) -> Option<usize> {
    let view = View::new(document, cursor.section, mode)?;
    let place = view.screen_position(cursor.offset);
    let edge = if is_before {
        0
    } else {
        view.blocks().get(place.block)?.text.len()
    };
    if place.offset == edge {
        return None;
    }
    let word = view.word_beside(place, is_before);
    let word = word.filter(|word| word.block == place.block);
    view.source_offset(ScreenPosition {
        offset: word.map_or(edge, |word| word.offset),
        ..place
    })
}

impl Viewpoint {
    /// The selection can grow, as in [`Viewpoint::select`].
    pub fn new(document: &Document, selection: Selection, mode: ViewMode) -> Self {
        let mut viewpoint = Self {
            selection,
            mode,
            formats: None,
            line: EmptyLine::Blank,
            substitutions: Arc::default(),
            search: Arc::default(),
        };
        viewpoint.place(document, selection);
        viewpoint
    }

    /// What typing in prose puts in place of some keys from now on.
    pub fn set_substitutions(&mut self, substitutions: Arc<Substitutions>) {
        self.substitutions = substitutions;
    }

    pub fn substitutions(&self) -> &Arc<Substitutions> {
        &self.substitutions
    }

    /// What finding and replacing look for from now on.
    pub fn set_search(&mut self, search: Arc<Search>) {
        self.search = search;
    }

    pub fn search(&self) -> &Arc<Search> {
        &self.search
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn mode(&self) -> ViewMode {
        self.mode
    }

    /// Whether the cursor is on an empty line of a paragraph, as after a line break or after
    /// deleting the text of a line. What's typed there in hidden mode goes on in that paragraph.
    ///
    /// The text can look the same as with a blank line, where that starts another paragraph.
    pub fn is_on_line_of_paragraph(&self) -> bool {
        self.line == EmptyLine::OfParagraph
    }

    /// Moves the cursor or selection, which cancels formatting that waits for the next letter. It
    /// also makes a blank line of an empty line of a paragraph, unless the cursor stays there and
    /// the document hasn't changed. In hidden mode, a selection with only one end in a code block or
    /// table takes in all of it.
    ///
    /// Call [`Document::end_run`] too if the writer moved it.
    pub fn select(&mut self, document: &Document, selection: Selection) {
        let before = self.selection;
        self.place(document, selection);
        self.formats = None;
        if self.selection != before || self.line != document.line() {
            self.line = EmptyLine::Blank;
        }
    }

    /// The selection as markdown for the clipboard, or `None` if nothing is selected.
    pub fn copy(&self, document: &Document) -> Result<Option<String>, EditError> {
        document.check_selection(self.selection)?;
        if self.selection.is_cursor() {
            return Ok(None);
        }
        let ends = (self.selection.start(), self.selection.end());
        let parts = sections_in(document, ends)?;
        let parts = parts.into_iter();
        let parts = parts.map(|(_, section, range)| section.copy(range, self.mode));
        Ok(Some(parts.collect::<Vec<_>>().join("\n\n")))
    }

    /// Reads the whole section or sections, which takes a while in a long draft.
    pub fn format_state(&self, document: &Document) -> Result<FormatState, EditError> {
        document.check_selection(self.selection)?;
        let ends = (self.selection.start(), self.selection.end());
        let sections = sections_in(document, ends)?;
        let formats = if self.selection.is_cursor() {
            let mut sections = sections.iter();
            let formats = sections.find_map(|(_, section, _)| self.typing_formats(section));
            formats.map_or(Formats::default(), |(formats, _)| formats)
        } else {
            let mut formats = Formats::default();
            for format in Format::ALL {
                if have_format(&sections, format) == Some(true) {
                    formats = formats.with(format);
                }
            }
            formats
        };
        let chosen = self.chosen_paragraphs(sections);
        Ok(FormatState {
            formats,
            is_bulleted_list: have_block_format(&chosen, BlockFormat::BulletedList) == Some(true),
            is_numbered_list: have_block_format(&chosen, BlockFormat::NumberedList) == Some(true),
            style: selected_style(&chosen),
        })
    }

    /// What the next letter at the cursor gets, and what the text around it has. Returns `None`
    /// where text can't have formatting.
    fn typing_formats(&self, section: &Section) -> Option<(Formats, Formats)> {
        let offset = self.selection.head.offset;
        if !section.can_format_at(offset) {
            return None;
        }
        let around = section.formats_at(offset, self.mode);
        Some((self.formats.unwrap_or(around), around))
    }

    fn chosen_paragraphs(&self, sections: Vec<(usize, Section, Range<usize>)>) -> Vec<Chosen> {
        let first = self.selection.start().section;
        let chosen = sections.into_iter().map(|(index, section, range)| {
            let paragraphs = if self.selection.is_cursor() {
                section.paragraph_at(range.start).into_iter().collect()
            } else {
                section.paragraphs_in(&range, index == first)
            };
            Chosen {
                index,
                section,
                range,
                paragraphs,
            }
        });
        chosen.collect()
    }

    fn place(&mut self, document: &Document, selection: Selection) {
        self.selection = match self.mode {
            ViewMode::Hidden => with_whole_blocks(document, selection),
            ViewMode::Faded => selection,
        };
    }

    fn follow(&mut self, document: &Document, changes: &[Change]) {
        if let Some(change) = changes.last() {
            self.select(document, change.selection_after);
            self.line = document.line();
        }
    }
}

fn with_whole_blocks(document: &Document, selection: Selection) -> Selection {
    if selection.is_cursor() {
        return selection;
    }
    let (mut start, mut end) = (selection.start(), selection.end());
    let section_at = |position| section(document, position).ok();
    let above = section_at(start);
    let is_one = start.section == end.section;
    let other = (!is_one).then(|| section_at(end)).flatten();
    let below = if is_one { &above } else { &other };
    let block_at = |section: &Option<Section>, position: Position| {
        section.as_ref()?.whole_block(position.offset)
    };
    let (first, last) = (block_at(&above, start), block_at(below, end));
    let is_same = is_one && first == last;
    let is_cut = |text: &Range<usize>, position: Position| {
        !is_same && text.start < position.offset && position.offset < text.end
    };
    if let Some(text) = first.filter(|text| is_cut(text, start)) {
        start.offset = text.start;
    }
    if let Some(text) = last.filter(|text| is_cut(text, end)) {
        end.offset = text.end;
    }
    with_ends(selection, start, end)
}

/// A selection in the same direction as another one.
fn with_ends(selection: Selection, start: Position, end: Position) -> Selection {
    let (anchor, head) = if selection.anchor <= selection.head {
        (start, end)
    } else {
        (end, start)
    };
    Selection { anchor, head }
}

fn section(document: &Document, position: Position) -> Result<Section, EditError> {
    document
        .parsed(position.section)
        .map(Section::of)
        .ok_or(EditError::NoSuchPosition(position))
}

/// The section with a viewpoint's cursor or a part of its selection.
fn section_with(
    document: &Document,
    viewpoint: &Viewpoint,
    position: Position,
) -> Result<Section, EditError> {
    let mut section = section(document, position)?;
    section.line = viewpoint.line;
    Ok(section)
}

/// Deletes the character before or after the cursor. At the start of a heading, list item, quote or
/// footnote, Backspace takes the text out of that.
fn delete_beside(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    is_before: bool,
) -> Result<Outcome, EditError> {
    let cursor = viewpoint.selection.head;
    let formats = viewpoint.formats;
    let mode = viewpoint.mode;
    let line = document.line_before(cursor).filter(|_| is_before);
    if let Some((change, place)) = line {
        let edit = InSections {
            first: Section::take_back(change, place.position.offset, formats),
            rest: Vec::new(),
            line: place.line,
        };
        apply(document, viewpoint, cursor, edit, Origin::Deleting)?;
        return Ok(Outcome::Done);
    }
    let section = section_with(document, viewpoint, cursor)?;
    let at = |offset| Position { offset, ..cursor };
    let indent = section.indent_beside(cursor.offset, mode);
    let range = if let Some(indent) = indent.filter(|_| is_before) {
        (at(indent.start), at(indent.end))
    } else if mode == ViewMode::Faded {
        if is_before {
            (document.previous_character(cursor)?, cursor)
        } else {
            (cursor, document.next_character(cursor)?)
        }
    } else {
        if let Some(character) = section.character_beside(cursor.offset, is_before) {
            (at(character.start), at(character.end))
        } else {
            let left = is_before.then(|| section.leave_block(cursor.offset, formats));
            let left = left.flatten();
            let leaves_line = left.is_some() && section.is_empty_item_in_tight_list(cursor.offset);
            let deletion = match left {
                Some(left) if left.edits.is_empty() => return Ok(Outcome::CannotDelete),
                Some(left) => left,
                None => section.delete_beside(cursor.offset, is_before, formats),
            };
            let edit = InSections {
                line: if leaves_line {
                    EmptyLine::OfItem
                } else {
                    section.line_after(cursor.offset, &deletion, false)
                },
                first: deletion,
                rest: Vec::new(),
            };
            apply(document, viewpoint, cursor, edit, Origin::Deleting)?;
            return Ok(Outcome::Done);
        }
    };
    let origin = Origin::Deleting;
    replace(document, viewpoint, range, mode, Typed::Nothing, origin)
}

/// Deletes the selection, and starts a new line where it was. That is one undo step.
fn end_line(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    is_line_break: bool,
) -> Result<Outcome, EditError> {
    let selection = viewpoint.selection;
    let ending_before = document.line_ending(selection.start())?;
    let start = document.steps_start();
    let has_selection = !selection.is_cursor();
    if has_selection {
        let outcome = replace_selection(document, viewpoint, Typed::Nothing, Origin::Command)?;
        if outcome != Outcome::Done {
            return Ok(outcome);
        }
    }
    let cursor = viewpoint.selection.head;
    let line_before = viewpoint.line;
    let section = section_with(document, viewpoint, cursor)?;
    if has_selection && section.is_in_table(cursor.offset) {
        return Ok(Outcome::Done);
    }
    // The selection can hold the only line endings.
    let line_ending = match document.line_ending(cursor)? {
        "\n" => ending_before,
        ending => ending,
    };
    let mode = viewpoint.mode;
    // The indent stays with the text after it.
    let indent = section
        .indent_before(cursor.offset, mode)
        .filter(|_| !is_line_break);
    let started = || {
        section.end_line(
            indent.as_ref().map_or(cursor.offset, |indent| indent.start),
            line_ending,
            mode,
            viewpoint.formats,
            is_line_break,
        )
    };
    let left = section
        .leave_held_item(cursor.offset, viewpoint.formats)
        .filter(|_| !is_line_break || mode == ViewMode::Hidden);
    let mut line = left.unwrap_or_else(started);
    line.cursor += indent.map_or(0, |indent| indent.len());
    let edit = InSections {
        line: if is_line_break {
            section.line_after(cursor.offset, &line, true)
        } else {
            EmptyLine::Blank
        },
        first: line,
        rest: Vec::new(),
    };
    apply(document, viewpoint, cursor, edit, Origin::Command)?;
    let place = Place {
        position: cursor,
        line: line_before,
    };
    document.finish_line(start, selection, place);
    Ok(Outcome::Done)
}

fn replace_selection(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    typed: Typed<'_>,
    origin: Origin,
) -> Result<Outcome, EditError> {
    let range = (viewpoint.selection.start(), viewpoint.selection.end());
    replace(document, viewpoint, range, viewpoint.mode, typed, origin)
}

fn paste(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    text: &str,
) -> Result<Outcome, EditError> {
    document.end_run();
    if text.is_empty() {
        return Ok(Outcome::Done);
    }
    let (mode, formats) = (viewpoint.mode, viewpoint.formats);
    let (start, end) = (viewpoint.selection.start(), viewpoint.selection.end());
    let ending = document.line_ending(start)?;
    let range = offsets_in_section(document, (start, end), start.section)?;
    let mut section = section_with(document, viewpoint, start)?;
    section.is_selected_beyond = start.section != end.section;
    let Some(pasted) = section.paste(range.clone(), text, ending, mode, formats) else {
        return Ok(Outcome::CannotPaste);
    };
    let mut rest = Vec::new();
    for index in start.section.saturating_add(1)..=end.section {
        let range = offsets_in_section(document, (start, end), index)?;
        let position = Position {
            section: index,
            offset: range.start,
        };
        let mut section = section_with(document, viewpoint, position)?;
        section.is_selected_beyond = true;
        let deletion = section.replace(range, Typed::Nothing, mode, formats);
        rest.extend(edits_in(index, deletion.edits));
    }
    let is_same = section.text_with(&pasted.edits) == section.text;
    if is_same && rest.is_empty() {
        viewpoint.selection = Selection::cursor(Position {
            section: start.section,
            offset: pasted.cursor,
        });
        return Ok(Outcome::Done);
    }
    let edit = InSections {
        line: section.line_after(range.start, &pasted, false),
        first: pasted,
        rest,
    };
    apply(document, viewpoint, start, edit, Origin::Paste)?;
    document.end_run();
    Ok(Outcome::Done)
}

/// The text goes in the first section. Sections in between end up empty but stay.
fn replace(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    (start, end): (Position, Position),
    mode: ViewMode,
    typed: Typed<'_>,
    origin: Origin,
) -> Result<Outcome, EditError> {
    let formats = viewpoint.formats;
    let mut shows_text = false;
    let mut is_stuck = matches!(typed, Typed::Nothing);
    let mut replace_in_section = |index, typed| -> Result<(Replacement, EmptyLine), EditError> {
        let range = offsets_in_section(document, (start, end), index)?;
        let position = Position {
            section: index,
            offset: range.start,
        };
        let mut section = section_with(document, viewpoint, position)?;
        section.is_selected_beyond = start.section != end.section;
        let mut replacement = section.replace(range.clone(), typed, mode, formats);
        let is_space = matches!(typed, Typed::Text(" ")) && range.is_empty();
        if is_space && mode == ViewMode::Hidden && !section.is_selected_beyond {
            let started = section.start_block(range.start, &replacement);
            replacement.substitution = replacement.substitution.or(started);
        }
        is_stuck &= replacement.edits.is_empty();
        shows_text |= section.shows_text(&range, mode);
        let line = section.line_after(range.start, &replacement, false);
        Ok((replacement, line))
    };
    let (first, line) = replace_in_section(start.section, typed)?;
    let mut rest = Vec::new();
    for index in start.section.saturating_add(1)..=end.section {
        let (replacement, _) = replace_in_section(index, Typed::Nothing)?;
        rest.extend(edits_in(index, replacement.edits));
    }
    if is_stuck && shows_text {
        return Ok(Outcome::CannotDelete);
    }
    let edit = InSections { first, rest, line };
    apply(document, viewpoint, start, edit, origin)?;
    Ok(Outcome::Done)
}

/// Selects the next or the previous match of the search, if there is one.
fn find(document: &mut Document, viewpoint: &mut Viewpoint, is_next: bool) {
    let (search, mode, selection) = (
        Arc::clone(&viewpoint.search),
        viewpoint.mode,
        viewpoint.selection,
    );
    let found = if is_next {
        search.next(document, mode, selection.end())
    } else {
        search.previous(document, mode, selection.start())
    };
    if let Some(found) = found {
        document.end_run();
        viewpoint.select(document, found.selection());
    }
}

fn replace_found(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    text: &str,
) -> Result<Outcome, EditError> {
    let search = Arc::clone(&viewpoint.search);
    if search.is_selected(document, viewpoint.mode, viewpoint.selection) {
        document.end_run();
        let outcome = replace_with(document, viewpoint, text)?;
        document.end_run();
        if outcome != Outcome::Done {
            return Ok(outcome);
        }
    }
    find(document, viewpoint, true);
    Ok(Outcome::Done)
}

/// Replaces every match as one undo step. The replacements of a section are worked out together
/// from its text before any of them, and go in as one change, so a long draft is parsed once. Where
/// that doesn't show what replacing them one by one should, the section is done one by one.
fn replace_all(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    text: &str,
) -> Result<Outcome, EditError> {
    let search = Arc::clone(&viewpoint.search);
    let (mode, selection) = (viewpoint.mode, viewpoint.selection);
    let found = search.find_all(document, mode);
    let start = document.steps_start();
    let mut done = AllReplaced::default();
    let mut replace_each = || -> Result<(), EditError> {
        let mut found = found.as_slice();
        while let Some(first) = found.first() {
            let count = found.partition_point(|other| other.section == first.section);
            let (in_section, rest) = found.split_at(count);
            found = rest;
            if !replace_together(document, viewpoint, in_section, text, &mut done)? {
                replace_one_by_one(document, viewpoint, in_section, text, &mut done)?;
            }
        }
        Ok(())
    };
    let result = replace_each();
    document.join_steps(start, selection);
    result?;
    match (done.refused, done.cursor) {
        (_, Some(cursor)) => viewpoint.select(document, Selection::cursor(cursor)),
        (Some(outcome), None) => {
            viewpoint.select(document, selection);
            return Ok(outcome);
        }
        (None, None) => viewpoint.select(document, selection),
    }
    Ok(Outcome::Done)
}

#[derive(Default)]
struct AllReplaced {
    /// After the last replacement.
    cursor: Option<Position>,
    refused: Option<Outcome>,
}

/// Replaces the matches in one section with one change, unless their edits touch each other or the
/// change wouldn't show the text with every match replaced. Returns whether it did.
fn replace_together(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    found: &[Found],
    text: &str,
    done: &mut AllReplaced,
) -> Result<bool, EditError> {
    let Some(first) = found.first() else {
        return Ok(true);
    };
    let index = first.section;
    let text = text.replace(['\r', '\n'], " ");
    let typed = if text.is_empty() {
        Typed::Nothing
    } else {
        Typed::Text(&text)
    };
    let (mode, formats) = (viewpoint.mode, viewpoint.formats);
    let section = section_with(document, viewpoint, first.start())?;
    let mut edits: Edits = Vec::new();
    let mut cursor = None;
    let mut refused = None;
    let mut moved: isize = 0;
    for found in found {
        let old = section.text.get(found.range.clone()).unwrap_or("");
        let replacement = if formats.is_none() && is_plain_swap(old, &text) {
            Replacement {
                edits: vec![(found.range.clone(), text.clone())],
                cursor: found.range.start + text.len(),
                substitution: None,
                formats: None,
            }
        } else {
            section.replace(found.range.clone(), typed, mode, formats)
        };
        if replacement.substitution.is_some() {
            return Ok(false);
        }
        if replacement.edits.is_empty() {
            if section.shows_text(&found.range, mode) && matches!(typed, Typed::Nothing) {
                refused = Some(Outcome::CannotDelete);
            }
            continue;
        }
        let last_end = edits.last().map_or(0, |(range, _)| range.end);
        let touches = replacement
            .edits
            .first()
            .is_some_and(|(range, _)| range.start < last_end);
        if touches {
            return Ok(false);
        }
        cursor = moved
            .checked_add_unsigned(replacement.cursor)
            .and_then(|offset| usize::try_from(offset).ok());
        for (range, new) in &replacement.edits {
            let longer = new.len().cast_signed() - range.len().cast_signed();
            moved = moved.saturating_add(longer);
        }
        edits.extend(replacement.edits);
    }
    let parsed = document
        .parsed(index)
        .ok_or(EditError::NoSuchPosition(first.start()))?;
    let after = parsed.with_text(section.text_with(&edits));
    let expected = viewpoint
        .search
        .shown_after(&View::of(&parsed, mode), &text);
    let shown = View::of(&after, mode);
    let shown = shown.blocks().iter().map(|block| block.text.as_str());
    if !shown.eq(expected.iter().map(String::as_str)) {
        return Ok(false);
    }
    done.refused = done.refused.or(refused);
    let Some(offset) = cursor else {
        return Ok(true);
    };
    let cursor = Position {
        section: index,
        offset,
    };
    let change = Change {
        edits: edits_in(index, edits).collect(),
        origin: Origin::Command,
        selection_before: viewpoint.selection,
        selection_after: Selection::cursor(cursor),
    };
    document.apply(change)?;
    viewpoint.select(document, Selection::cursor(cursor));
    done.cursor = Some(cursor);
    Ok(true)
}

/// Whether typing one text over the other would only swap them, which is quick to know. Markdown's
/// symbols are all ASCII punctuation, and whether one opens or closes depends on whether the
/// characters beside it are letters, spaces or punctuation.
fn is_plain_swap(old: &str, new: &str) -> bool {
    #[derive(PartialEq)]
    enum Kind {
        Letter,
        Space,
        Punctuation,
    }
    let kind = |character: Option<char>| {
        character.map(|character| {
            if character.is_alphanumeric() {
                Kind::Letter
            } else if character.is_whitespace() {
                Kind::Space
            } else {
                Kind::Punctuation
            }
        })
    };
    let is_plain = |text: &str| {
        !text.is_empty()
            && !text.contains(|character: char| {
                character.is_ascii_punctuation() || character.is_control()
            })
    };
    is_plain(old)
        && is_plain(new)
        && kind(old.chars().next()) == kind(new.chars().next())
        && kind(old.chars().next_back()) == kind(new.chars().next_back())
}

/// Replaces the matches in one section one after another. Only as many as there are now get
/// replaced, because the text that goes in can make new ones with the text beside it.
fn replace_one_by_one(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    found: &[Found],
    text: &str,
    done: &mut AllReplaced,
) -> Result<(), EditError> {
    let search = Arc::clone(&viewpoint.search);
    let mode = viewpoint.mode;
    let Some(mut from) = found.first().map(Found::start) else {
        return Ok(());
    };
    for _ in found {
        let next = search.first_from(document, mode, from);
        let Some(found) = next.filter(|next| next.section == from.section) else {
            break;
        };
        viewpoint.select(document, found.selection());
        match replace_with(document, viewpoint, text)? {
            Outcome::Done => {
                from = viewpoint.selection.head.max(found.start());
                done.cursor = Some(viewpoint.selection.head);
            }
            outcome => {
                done.refused = Some(outcome);
                viewpoint.select(document, Selection::cursor(found.end()));
                from = found.end();
            }
        }
        document.end_run();
    }
    Ok(())
}

/// Puts text in place of the selection, as typing it would but as a command of its own.
fn replace_with(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    text: &str,
) -> Result<Outcome, EditError> {
    let text = text.replace(['\r', '\n'], " ");
    let typed = if text.is_empty() {
        Typed::Nothing
    } else {
        Typed::Text(&text)
    };
    let range = (viewpoint.selection.start(), viewpoint.selection.end());
    replace(
        document,
        viewpoint,
        range,
        viewpoint.mode,
        typed,
        Origin::Command,
    )
}

fn edits_in(section: usize, edits: Edits) -> impl Iterator<Item = Edit> {
    edits.into_iter().map(move |(range, text)| Edit {
        section,
        range,
        text,
    })
}

/// What an edit does to one or more sections.
struct InSections {
    first: Replacement,
    rest: Vec<Edit>,
    /// The empty line that it leaves the cursor on.
    line: EmptyLine,
}

fn apply(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    start: Position,
    edit: InSections,
    origin: Origin,
) -> Result<(), EditError> {
    let InSections {
        first: replacement,
        rest,
        line,
    } = edit;
    let cursor = |offset| Selection::cursor(Position { offset, ..start });
    let typed = cursor(replacement.cursor);
    let change = Change {
        edits: edits_in(start.section, replacement.edits)
            .chain(rest)
            .collect(),
        origin,
        selection_before: viewpoint.selection,
        selection_after: typed,
    };
    document.apply_between(change, viewpoint.line, line)?;
    viewpoint.select(document, typed);
    viewpoint.line = line;
    if let Some((edits, offset)) = replacement.substitution {
        let finished = cursor(offset);
        document.apply(Change {
            edits: edits_in(start.section, edits).collect(),
            origin: Origin::Substitution,
            selection_before: typed,
            selection_after: finished,
        })?;
        viewpoint.select(document, finished);
    }
    let cursor = viewpoint.selection.head;
    if let Some(formats) = replacement.formats {
        let around = section(document, cursor)?.formats_at(cursor.offset, viewpoint.mode);
        viewpoint.formats = (formats != around).then_some(formats);
    }
    Ok(())
}

/// Puts in what the writer's system substitutes for a key that was just typed in prose, such as a
/// curly quote. Undo right after takes back only that.
fn substitute(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    typed: &str,
) -> Result<(), EditError> {
    let substitutions = Arc::clone(&viewpoint.substitutions);
    let cursor = viewpoint.selection;
    // A key that started a heading or a list is out of the run already, with a substitution of its
    // own.
    if substitutions.is_empty() || !cursor.is_cursor() || !document.is_in_run() {
        return Ok(());
    }
    let end = cursor.head;
    let Some(start) = end.offset.checked_sub(typed.len()) else {
        return Ok(());
    };
    let mut characters = typed.chars();
    // A dead key can commit a quote and the letter after it at once, as `'t`. Longer text comes
    // from dictation or an input method, and stays as it is, as a paste does.
    let (key, range) = match (characters.next(), characters.next(), characters.next()) {
        (Some(key), None, _) => (key, start..end.offset),
        (Some(quote @ ('"' | '\'')), Some(_), None) => (quote, start..start + quote.len_utf8()),
        _ => return Ok(()),
    };
    let parsed = document
        .parsed(end.section)
        .ok_or(EditError::NoSuchPosition(end))?;
    let planned = substitutions.plan(&parsed.text, &parsed.blocks, range.clone(), key);
    let mut edits = replacement_edits(document, viewpoint, end, planned.replacement, range.start)?;
    edits.extend(
        planned
            .quote
            .map(|(range, quote)| (range, quote.to_string())),
    );
    apply_substitution(document, viewpoint, edits)
}

/// Ends a line, and then puts a replacement in place of the shortcut that the line ended with,
/// as a space after it would.
fn end_line_after_word(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    is_line_break: bool,
) -> Result<Outcome, EditError> {
    let cursor = viewpoint.selection;
    let substitutions = Arc::clone(&viewpoint.substitutions);
    let mut planned = None;
    if cursor.is_cursor() && !substitutions.replacements.is_empty() {
        let end = cursor.head;
        let parsed = document
            .parsed(end.section)
            .ok_or(EditError::NoSuchPosition(end))?;
        let found = substitutions.plan_line_end(&parsed.text, &parsed.blocks, end.offset);
        planned = found.and_then(|(range, text)| {
            let shortcut = parsed.text.get(range.clone())?.to_string();
            Some((range, text, shortcut))
        });
    }
    let outcome = end_line(document, viewpoint, is_line_break)?;
    let Some((range, text, shortcut)) = planned.filter(|_| outcome == Outcome::Done) else {
        return Ok(outcome);
    };
    let end = viewpoint.selection.head;
    let parsed = document
        .parsed(end.section)
        .ok_or(EditError::NoSuchPosition(end))?;
    let is_kept = end.offset >= range.end && parsed.text.get(range.clone()) == Some(&shortcut);
    if is_kept {
        let before = range.end;
        let edits = replacement_edits(document, viewpoint, end, Some((range, text)), before)?;
        apply_substitution(document, viewpoint, edits)?;
    }
    Ok(outcome)
}

/// The edits that put a replacement in place of its shortcut, as typing would, if they all end by
/// `before`.
fn replacement_edits(
    document: &Document,
    viewpoint: &Viewpoint,
    position: Position,
    replacement: Option<(Range<usize>, String)>,
    before: usize,
) -> Result<Edits, EditError> {
    let Some((shortcut, text)) = replacement else {
        return Ok(Edits::new());
    };
    let section = section_with(document, viewpoint, position)?;
    let replaced = section.replace(shortcut, Typed::Text(&text), viewpoint.mode, None);
    let is_before = replaced.edits.iter().all(|(range, _)| range.end <= before);
    Ok(if is_before {
        replaced.edits
    } else {
        Edits::new()
    })
}

/// Makes edits before the cursor as a substitution, and keeps the cursor after them.
fn apply_substitution(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    edits: Edits,
) -> Result<(), EditError> {
    if edits.is_empty() {
        return Ok(());
    }
    let cursor = viewpoint.selection;
    let end = cursor.head;
    let added: usize = edits.iter().map(|(_, text)| text.len()).sum();
    let removed: usize = edits.iter().map(|(range, _)| range.len()).sum();
    let offset = end.offset.saturating_add(added).saturating_sub(removed);
    let after = Selection::cursor(Position { offset, ..end });
    document.apply_substitution(Change {
        edits: edits_in(end.section, edits).collect(),
        origin: Origin::Substitution,
        selection_before: cursor,
        selection_after: after,
    })?;
    let (formats, line) = (viewpoint.formats, viewpoint.line);
    viewpoint.select(document, after);
    viewpoint.formats = formats;
    viewpoint.line = line;
    Ok(())
}

/// The part of a range that is in one section.
fn offsets_in_section(
    document: &Document,
    (start, end): (Position, Position),
    index: usize,
) -> Result<Range<usize>, EditError> {
    let from = if index == start.section {
        start.offset
    } else {
        0
    };
    let to = if index == end.section {
        end.offset
    } else {
        let position = Position {
            section: index,
            offset: 0,
        };
        document
            .parsed(index)
            .ok_or(EditError::NoSuchPosition(position))?
            .text
            .len()
    };
    Ok(from..to)
}

/// The sections that a selection touches, with the part of it in each.
fn sections_in(
    document: &Document,
    (start, end): (Position, Position),
) -> Result<Vec<(usize, Section, Range<usize>)>, EditError> {
    let sections = (start.section..=end.section).map(|index| {
        let position = Position {
            section: index,
            offset: 0,
        };
        let range = offsets_in_section(document, (start, end), index)?;
        Ok((index, section(document, position)?, range))
    });
    sections.collect()
}

/// Whether all of the text that can have a format has it. Returns `None` if none can.
fn have_format(sections: &[(usize, Section, Range<usize>)], format: Format) -> Option<bool> {
    let sections = sections.iter();
    let has_format = sections.filter_map(|(_, section, range)| section.has_format(range, format));
    has_format.reduce(|all, has_format| all && has_format)
}

/// The paragraphs of one section that a block command changes.
struct Chosen {
    index: usize,
    section: Section,
    /// The part of the section that's selected.
    range: Range<usize>,
    paragraphs: Vec<usize>,
}

/// Whether all paragraphs have a block format. Returns `None` if there are none.
fn have_block_format(chosen: &[Chosen], format: BlockFormat) -> Option<bool> {
    let has_format = chosen.iter().flat_map(|chosen| {
        let paragraphs = chosen.paragraphs.iter();
        paragraphs.map(|index| chosen.section.has_block_format(*index, format))
    });
    has_format.reduce(|all, has_format| all && has_format)
}

fn selected_style(chosen: &[Chosen]) -> SelectedStyle {
    let mut styles = chosen.iter().flat_map(|chosen| {
        let paragraphs = chosen.paragraphs.iter();
        paragraphs.filter_map(|index| chosen.section.style(*index))
    });
    match styles.next() {
        None => SelectedStyle::Unavailable,
        Some(first) if styles.all(|style| style == first) => SelectedStyle::Shared(first),
        Some(_) => SelectedStyle::Mixed,
    }
}

fn toggle_format(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    format: Format,
) -> Result<Outcome, EditError> {
    let selection = viewpoint.selection;
    let (start, end) = (selection.start(), selection.end());
    if selection.is_cursor() {
        document.end_run();
        let section = section(document, start)?;
        let Some((formats, around)) = viewpoint.typing_formats(&section) else {
            return Ok(Outcome::CannotFormat);
        };
        let formats = if formats.contains(format) {
            formats.without(format)
        } else {
            formats.with(format)
        };
        viewpoint.formats = (formats != around).then_some(formats);
        return Ok(Outcome::Done);
    }

    let sections = sections_in(document, (start, end))?;
    let is_on = have_format(&sections, format) == Some(false);
    let mut edits = Vec::new();
    let (mut start, mut end) = (start, end);
    for (index, section, range) in &sections {
        let Some((section_edits, range)) = section.set_format(range, format, is_on) else {
            return Ok(Outcome::CannotFormat);
        };
        edits.extend(section_edits.into_iter().map(|(range, text)| Edit {
            section: *index,
            range,
            text,
        }));
        if *index == start.section {
            start.offset = range.start;
        }
        if *index == end.section {
            end.offset = range.end;
        }
    }
    if edits.is_empty() {
        return Ok(Outcome::CannotFormat);
    }
    let selection_after = with_ends(selection, start, end);
    document.apply(Change {
        edits,
        origin: Origin::Command,
        selection_before: selection,
        selection_after,
    })?;
    viewpoint.select(document, selection_after);
    document.finish_selection(viewpoint.selection);
    Ok(Outcome::Done)
}

/// Types an indent in place of a tab at the start of a paragraph, or in place of the fourth space in
/// a row there. Returns whether it did.
fn indents_instead(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    typed: &str,
) -> Result<bool, EditError> {
    if !matches!(typed, " " | "\t") {
        return Ok(false);
    }
    let cursor = viewpoint.selection.head;
    let section = section_with(document, viewpoint, cursor)?;
    let place = if typed == "\t" {
        section.place_for_indent(cursor.offset)
    } else {
        section.three_spaces(cursor.offset)
    };
    let Some(place) = place else {
        return Ok(false);
    };
    type_indent(document, viewpoint, place, Origin::Typing)?;
    Ok(true)
}

/// The indent has no formatting, but what's typed after it still gets what was waiting.
fn type_indent(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    place: Range<usize>,
    origin: Origin,
) -> Result<(), EditError> {
    let cursor = viewpoint.selection.head;
    let formats = viewpoint.formats;
    let section = section_with(document, viewpoint, cursor)?;
    let replacement = section.type_indent(place, cursor.offset, formats);
    let edit = InSections {
        first: replacement,
        rest: Vec::new(),
        line: EmptyLine::Blank,
    };
    apply(document, viewpoint, cursor, edit, origin)
}

/// Moves list items, and indents paragraphs or takes an indent off them. Leaves the rest as it is.
fn change_indents(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    is_in: bool,
) -> Result<Outcome, EditError> {
    document.end_run();
    let selection = viewpoint.selection;
    let formats = viewpoint.formats;
    let (mut start, mut end) = (selection.start(), selection.end());
    if start.section == end.section {
        let section = section_with(document, viewpoint, start)?;
        let range = start.offset..end.offset;
        if section.is_in_source(&range) {
            if !is_in || !section.takes_tab(&range, viewpoint.mode) {
                return Ok(Outcome::Done);
            }
            let tab = section.tab_in_source(&range, viewpoint.mode);
            return replace_selection(document, viewpoint, Typed::Text(&tab), Origin::Command);
        }
        if let Some(place) = section
            .place_for_indent(start.offset)
            .filter(|_| is_in && selection.is_cursor())
        {
            type_indent(document, viewpoint, place, Origin::Command)?;
            return Ok(Outcome::Done);
        }
    }
    let mut edits = Vec::new();
    for (index, section, range) in sections_in(document, (start, end))? {
        let is_first = index == start.section;
        let blocks = if selection.is_cursor() {
            vec![section.block_at(range.start)]
        } else {
            section.touched_blocks(&range, is_first)
        };
        let is_beyond = start.section != end.section;
        let Some(change) = section.change_indents(&blocks, &range, is_in, is_beyond) else {
            continue;
        };
        if is_first {
            start.offset = change.start;
        }
        if index == end.section {
            end.offset = change.end;
        }
        edits.extend(edits_in(index, change.edits));
    }
    if edits.is_empty() {
        return Ok(Outcome::Done);
    }
    let selection_after = with_ends(selection, start, end);
    let change = Change {
        edits,
        origin: Origin::Command,
        selection_before: selection,
        selection_after,
    };
    document.apply_between(change, viewpoint.line, EmptyLine::Blank)?;
    viewpoint.select(document, selection_after);
    document.finish_selection(viewpoint.selection);
    if selection.is_cursor() {
        viewpoint.formats = formats;
    }
    Ok(Outcome::Done)
}

/// Gives the paragraphs with the cursor or in the selection a style, with block commands that undo
/// as one. If they all have it already, or if it can't be done, nothing has changed.
///
/// A heading stays in the quote it's in. Text comes out of all quotes.
pub fn choose_style(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    style: ParagraphStyle,
) -> Result<Outcome, EditError> {
    match viewpoint.format_state(document)?.style {
        SelectedStyle::Shared(selected) if selected == style => return Ok(Outcome::Done),
        SelectedStyle::Unavailable => return Ok(Outcome::CannotFormat),
        _ => {}
    }
    let before = (document.clone(), viewpoint.clone());
    let selection = viewpoint.selection;
    let start = document.steps_start();
    let outcome = run_style_commands(document, viewpoint, style);
    if matches!(outcome, Ok(Outcome::Done)) {
        document.join_steps(start, selection);
    } else {
        (*document, *viewpoint) = before;
    }
    outcome
}

/// Types a text over each of some ranges of one section, the last first, as one undo step. The
/// ranges have to be in order and apart, and a range with no text for it is deleted. If any of it
/// can't be done, nothing has changed.
pub fn replace_parts(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    section: usize,
    parts: &[(Range<usize>, String)],
) -> Result<Outcome, EditError> {
    let before = (document.clone(), viewpoint.clone());
    let selection = viewpoint.selection;
    let start = document.steps_start();
    let outcome = type_over_parts(document, viewpoint, section, parts);
    if matches!(outcome, Ok(Outcome::Done)) {
        document.join_steps(start, selection);
    } else {
        (*document, *viewpoint) = before;
    }
    outcome
}

fn type_over_parts(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    section: usize,
    parts: &[(Range<usize>, String)],
) -> Result<Outcome, EditError> {
    for (range, text) in parts.iter().rev() {
        let position = |offset| Position { section, offset };
        let selection = Selection {
            anchor: position(range.start),
            head: position(range.end),
        };
        document.check_selection(selection)?;
        viewpoint.select(document, selection);
        document.end_run();
        let command = if !text.is_empty() {
            Command::Type(text.clone())
        } else if !range.is_empty() {
            Command::Delete
        } else {
            continue;
        };
        let outcome = command.run(document, viewpoint)?;
        if outcome != Outcome::Done {
            return Ok(outcome);
        }
    }
    Ok(Outcome::Done)
}

fn run_style_commands(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    style: ParagraphStyle,
) -> Result<Outcome, EditError> {
    if let ParagraphStyle::Heading(level) = style {
        return set_blocks(document, viewpoint, BlockFormat::Heading(level), Some(true));
    }
    let is_heading =
        |section: &Section, index| matches!(section.style(index), Some(ParagraphStyle::Heading(_)));
    if is_any_paragraph(document, viewpoint, is_heading)? {
        let outcome = set_blocks(document, viewpoint, BlockFormat::Paragraph, Some(true))?;
        if outcome != Outcome::Done {
            return Ok(outcome);
        }
    }
    if style == ParagraphStyle::Quote {
        return set_blocks(document, viewpoint, BlockFormat::Quote, Some(true));
    }
    // Each round takes the paragraphs out of one quote, and quotes can be in other quotes.
    let is_quoted = |section: &Section, index| section.has_block_format(index, BlockFormat::Quote);
    while is_any_paragraph(document, viewpoint, is_quoted)? {
        let before = document.clone();
        let outcome = set_blocks(document, viewpoint, BlockFormat::Quote, Some(false))?;
        if outcome != Outcome::Done || document.has_same_text(&before) {
            return Ok(Outcome::CannotFormat);
        }
    }
    Ok(Outcome::Done)
}

/// Whether something is true of a paragraph with the cursor or in the selection.
fn is_any_paragraph(
    document: &Document,
    viewpoint: &Viewpoint,
    check: impl Fn(&Section, usize) -> bool,
) -> Result<bool, EditError> {
    let ends = (viewpoint.selection.start(), viewpoint.selection.end());
    let chosen = viewpoint.chosen_paragraphs(sections_in(document, ends)?);
    Ok(chosen.iter().any(|chosen| {
        let mut paragraphs = chosen.paragraphs.iter();
        paragraphs.any(|index| check(&chosen.section, *index))
    }))
}

/// Turns a block format on or off. Without `is_on`, it goes off if all of the paragraphs have it.
fn set_blocks(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    format: BlockFormat,
    is_on: Option<bool>,
) -> Result<Outcome, EditError> {
    document.end_run();
    let selection = viewpoint.selection;
    let formats = viewpoint.formats;
    let (mut start, mut end) = (selection.start(), selection.end());
    let chosen = viewpoint.chosen_paragraphs(sections_in(document, (start, end))?);
    let Some(have_format) = have_block_format(&chosen, format) else {
        return Ok(Outcome::CannotFormat);
    };
    let is_on = is_on.unwrap_or(!have_format);
    let mut edits = Vec::new();
    for Chosen {
        index,
        section,
        range,
        paragraphs,
    } in &chosen
    {
        let Some(change) = section.change_blocks(paragraphs, format, is_on, None) else {
            return Ok(Outcome::CannotFormat);
        };
        if *index == start.section {
            start.offset = change.place(range.start);
        }
        if *index == end.section {
            end.offset = change.place(range.end);
        }
        edits.extend(edits_in(*index, change.edits));
    }
    if edits.is_empty() {
        return Ok(Outcome::Done);
    }
    let selection_after = with_ends(selection, start, end);
    let change = Change {
        edits,
        origin: Origin::Command,
        selection_before: selection,
        selection_after,
    };
    document.apply_between(change, viewpoint.line, EmptyLine::Blank)?;
    viewpoint.select(document, selection_after);
    document.finish_selection(viewpoint.selection);
    if selection.is_cursor() {
        viewpoint.formats = formats;
    }
    Ok(Outcome::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(parts: &[(Range<usize>, &str)]) -> Vec<(Range<usize>, String)> {
        let owned = |(range, text): &(Range<usize>, &str)| (range.clone(), text.to_string());
        parts.iter().map(owned).collect()
    }

    #[test]
    fn replaced_parts_undo_as_one() {
        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            let text = "One [te](x)h 👍🏽 **naï**f.\n";
            let mut document = Document::new([text]);
            let selection = Selection::cursor(Position {
                section: 0,
                offset: 0,
            });
            let mut viewpoint = Viewpoint::new(&document, selection, mode);
            let parts = parts(&[(6..7, "h"), (11..12, "e"), (25..28, "o"), (30..31, "")]);
            let outcome = replace_parts(&mut document, &mut viewpoint, 0, &parts).unwrap();
            assert_eq!(outcome, Outcome::Done);
            let replaced = "One [th](x)e 👍🏽 **no**.\n";
            assert_eq!(document.section_text(0).unwrap(), replaced, "{mode:?}");
            let undone = Command::Undo.run(&mut document, &mut viewpoint).unwrap();
            assert_eq!(undone, Outcome::Done);
            assert_eq!(document.section_text(0).unwrap(), text, "{mode:?}");
            assert_eq!(viewpoint.selection(), selection);
            assert!(!document.can_undo());
            let redone = Command::Redo.run(&mut document, &mut viewpoint).unwrap();
            assert_eq!(redone, Outcome::Done);
            assert_eq!(document.section_text(0).unwrap(), replaced, "{mode:?}");
        }
    }

    #[test]
    fn parts_that_are_not_in_the_text_change_nothing() {
        let text = "naïf 👍🏽\n";
        let mut document = Document::new([text]);
        let selection = Selection::cursor(Position {
            section: 0,
            offset: 0,
        });
        let mut viewpoint = Viewpoint::new(&document, selection, ViewMode::Hidden);
        for range in [3..4, 6..8, 40..41] {
            let mut parts = parts(&[(0..1, "m"), (range.clone(), "x")]);
            if range.end <= 4 {
                parts.push((4..5, "r".into()));
            }
            assert!(replace_parts(&mut document, &mut viewpoint, 0, &parts).is_err());
            assert_eq!(document.section_text(0).unwrap(), text);
            assert!(!document.can_undo());
            assert_eq!(viewpoint.selection(), selection);
        }
    }
}
