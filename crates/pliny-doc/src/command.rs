use std::{error::Error, fmt, ops::Range, sync::Arc};

use crate::{
    BlockKind, Change, ContainerKind, Document, Edit, EditError, Format, Formats, Found, Link,
    Origin, Position, RunKind, ScreenPosition, Search, Selection, Substitutions, View, ViewBlock,
    ViewMode,
    copying::copy_sections,
    document::{EmptyLine, Place},
    formatting::{Edits, Linked, Replacement, Section, Typed, smallest_edit},
    inline::InlineLink,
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
    /// Makes the selection a link to an address, or gives the link at the cursor that address.
    /// With nothing selected and no link there, it puts in the address as a link.
    Link(String),
    /// Takes the links off the selection, or off the link at the cursor.
    Unlink,
    /// Gives the paragraph with the cursor, or each one in the selection, a block format. If all of
    /// them have it already, it takes it off.
    Block(BlockFormat),
    /// Puts something in, as pasting its markdown would.
    Insert(Insertion),
    /// Ticks the check box of every task with the cursor or in the selection, or clears them all if
    /// they're all ticked. Only the character in each box changes.
    ToggleDone,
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

/// What [`Command::Insert`] puts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insertion {
    /// The cursor goes to the start of the text after it, if the scene break splits a paragraph.
    SceneBreak,
    /// The selected text, as the view shows it, goes in the code. The cursor goes to the end of
    /// the code.
    CodeBlock,
    /// A reference with the first number that no footnote of the section has, after the selection,
    /// and its note at the end of the section. The cursor goes in the note.
    Footnote,
}

/// What a paragraph can be, or be in. It has at most one of a heading and a list, and can be in a
/// quote either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockFormat {
    /// The level is from 1 to 6.
    Heading(u8),
    BulletedList,
    NumberedList,
    /// Bulleted list items with check boxes. An item of either kind keeps its marker and gets a
    /// box.
    TaskList,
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
    pub is_task_list: bool,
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
    /// Nothing changed, because markdown has no way to write the pasted or inserted text in that
    /// place.
    CannotPaste,
    /// Nothing changed, because there's no link at the cursor or in the selection to take off.
    NoLink,
    /// Nothing changed, because there's no task at the cursor or in the selection to tick.
    NoTask,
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
            "format.link" => {
                let text = text.filter(|text| !text.is_empty());
                return Ok(Self::Link(text.ok_or(CommandError::NeedsText)?.into()));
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
            "format.unlink" => Self::Unlink,
            "block.heading_1" => Self::Block(BlockFormat::Heading(1)),
            "block.heading_2" => Self::Block(BlockFormat::Heading(2)),
            "block.heading_3" => Self::Block(BlockFormat::Heading(3)),
            "block.heading_4" => Self::Block(BlockFormat::Heading(4)),
            "block.heading_5" => Self::Block(BlockFormat::Heading(5)),
            "block.heading_6" => Self::Block(BlockFormat::Heading(6)),
            "block.bulleted_list" => Self::Block(BlockFormat::BulletedList),
            "block.numbered_list" => Self::Block(BlockFormat::NumberedList),
            "block.task_list" => Self::Block(BlockFormat::TaskList),
            "block.toggle_done" => Self::ToggleDone,
            "insert.scene_break" => Self::Insert(Insertion::SceneBreak),
            "insert.code_block" => Self::Insert(Insertion::CodeBlock),
            "insert.footnote" => Self::Insert(Insertion::Footnote),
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
            Self::Link(_) => "format.link",
            Self::Unlink => "format.unlink",
            Self::Block(BlockFormat::Heading(0 | 1)) => "block.heading_1",
            Self::Block(BlockFormat::Heading(2)) => "block.heading_2",
            Self::Block(BlockFormat::Heading(3)) => "block.heading_3",
            Self::Block(BlockFormat::Heading(4)) => "block.heading_4",
            Self::Block(BlockFormat::Heading(5)) => "block.heading_5",
            Self::Block(BlockFormat::Heading(_)) => "block.heading_6",
            Self::Block(BlockFormat::BulletedList) => "block.bulleted_list",
            Self::Block(BlockFormat::NumberedList) => "block.numbered_list",
            Self::Block(BlockFormat::TaskList) => "block.task_list",
            Self::ToggleDone => "block.toggle_done",
            Self::Insert(Insertion::SceneBreak) => "insert.scene_break",
            Self::Insert(Insertion::CodeBlock) => "insert.code_block",
            Self::Insert(Insertion::Footnote) => "insert.footnote",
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
                if let Some(symbols) = symbols_for_enter(document, viewpoint)? {
                    return start_block_with_enter(document, viewpoint, &symbols);
                }
                if leave_code(document, viewpoint)? {
                    return Ok(Outcome::Done);
                }
                return end_line_after_word(document, viewpoint, false);
            }
            Self::LineBreak => return end_line_after_word(document, viewpoint, true),
            Self::Paste(text) => {
                return paste(document, viewpoint, text, Origin::Paste, |_, cursor| {
                    Some(cursor)
                });
            }
            Self::Backspace | Self::Delete => {
                if *self == Self::Backspace && remove_empty_code(document, viewpoint)? {
                    return Ok(Outcome::Done);
                }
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
                if *self == Self::DeleteWordBefore && remove_empty_code(document, viewpoint)? {
                    document.end_run();
                    return Ok(Outcome::Done);
                }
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
            Self::Link(address) => return set_link(document, viewpoint, Some(address)),
            Self::Unlink => return set_link(document, viewpoint, None),
            Self::Block(format) => return set_blocks(document, viewpoint, *format, None),
            Self::ToggleDone => {
                document.end_run();
                return toggle_done(document, viewpoint, None);
            }
            Self::Insert(Insertion::SceneBreak) => {
                document.end_run();
                return insert_scene_break(document, viewpoint);
            }
            Self::Insert(Insertion::CodeBlock) => {
                document.end_run();
                return insert_code_block(document, viewpoint);
            }
            Self::Insert(Insertion::Footnote) => {
                document.end_run();
                return insert_footnote(document, viewpoint);
            }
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
        let parts = parts.map(|(_, section, range)| (section, range));
        Ok(Some(copy_sections(parts.collect(), self.mode)))
    }

    /// The link at the cursor, or the first one in the selection.
    pub fn link(&self, document: &Document) -> Result<Option<Link>, EditError> {
        document.check_selection(self.selection)?;
        let ends = (self.selection.start(), self.selection.end());
        let sections = sections_in(document, ends)?;
        let mut links = sections
            .iter()
            .filter_map(|(_, section, range)| section.first_link(range));
        Ok(links.next())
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
            is_task_list: have_block_format(&chosen, BlockFormat::TaskList) == Some(true),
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

/// Unless it's a paste, `place_cursor` gets what the section shows after it and the cursor, and
/// gives where the cursor goes instead, or `None` if what went in isn't what the command makes.
fn paste(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    text: &str,
    origin: Origin,
    place_cursor: impl Fn(&View, usize) -> Option<usize>,
) -> Result<Outcome, EditError> {
    let range = (viewpoint.selection.start(), viewpoint.selection.end());
    paste_over(document, viewpoint, range, text, origin, place_cursor)
}

/// Whether a copy from another app goes in at the selection as its plain text, and not as the
/// markdown made of its formatting. That's where a paste of the plain text goes in as it is: in
/// code, frontmatter and raw source, where symbols and backslashes would stay as they are. A copy
/// without plain text never does.
pub fn pastes_plain_text(
    document: &Document,
    viewpoint: &Viewpoint,
    plain_text: &str,
) -> Result<bool, EditError> {
    if plain_text.trim().is_empty() {
        return Ok(false);
    }
    let (start, end) = (viewpoint.selection.start(), viewpoint.selection.end());
    let (mode, formats) = (viewpoint.mode, viewpoint.formats);
    let ending = document.line_ending(start)?;
    let range = offsets_in_section(document, (start, end), start.section)?;
    let mut section = section_with(document, viewpoint, start)?;
    section.is_selected_beyond = start.section != end.section;
    Ok(section.pastes_as_source(range, plain_text, ending, mode, formats))
}

/// Pastes over a range that can be wider than the selection, which undo still gives back.
fn paste_over(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    (start, end): (Position, Position),
    text: &str,
    origin: Origin,
    place_cursor: impl Fn(&View, usize) -> Option<usize>,
) -> Result<Outcome, EditError> {
    document.end_run();
    if text.is_empty() {
        return Ok(Outcome::Done);
    }
    let (mode, formats) = (viewpoint.mode, viewpoint.formats);
    let ending = document.line_ending(start)?;
    let range = offsets_in_section(document, (start, end), start.section)?;
    let mut section = section_with(document, viewpoint, start)?;
    section.is_selected_beyond = start.section != end.section;
    let Some(mut pasted) = section.paste(range.clone(), text, ending, mode, formats) else {
        return Ok(Outcome::CannotPaste);
    };
    if origin != Origin::Paste {
        let after = section.with_edits(&pasted.edits);
        let placed = place_cursor(&View::of(after.parsed(), mode), pasted.cursor);
        let Some(cursor) = placed else {
            return Ok(Outcome::CannotPaste);
        };
        pasted.cursor = cursor;
    }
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
    apply(document, viewpoint, start, edit, origin)?;
    document.end_run();
    Ok(Outcome::Done)
}

/// In hidden mode, a paragraph that's only `---`, `***` or `___`, or ```` ``` ```` and a language,
/// becomes a scene break or a code block when Enter is pressed at its end. Returns the markdown
/// that the paragraph's text turns into.
fn symbols_for_enter(
    document: &Document,
    viewpoint: &Viewpoint,
) -> Result<Option<String>, EditError> {
    let selection = viewpoint.selection;
    if viewpoint.mode != ViewMode::Hidden || !selection.is_cursor() {
        return Ok(None);
    }
    let cursor = selection.head;
    let view = View::new(document, cursor.section, ViewMode::Hidden)
        .ok_or(EditError::NoSuchPosition(cursor))?;
    let place = view.screen_position(cursor.offset);
    let Some(block) = view.blocks().get(place.block) else {
        return Ok(None);
    };
    let is_plain = block.runs.iter().all(|run| {
        matches!(run.kind, RunKind::Prose | RunKind::Symbol)
            && run.link.is_none()
            && run.formats == Formats::default()
    });
    let in_table = block
        .containers
        .iter()
        .any(|container| container.kind == ContainerKind::Table);
    if block.kind != BlockKind::Paragraph
        || !is_plain
        || in_table
        || place.offset != block.text.len()
    {
        return Ok(None);
    }
    let text = block.text.as_str();
    let is_first = view
        .blocks()
        .iter()
        .take(place.block)
        .all(|block| block.kind == BlockKind::Blank);
    let item = block
        .containers
        .iter()
        .rfind(|container| matches!(container.kind, ContainerKind::Item { .. }));
    let source = document.section_text(cursor.section).unwrap_or_default();
    let marker = item.and_then(|item| source.get(item.source.start..)?.trim_start().chars().next());
    // Dashes on the first line could open frontmatter once more dashes come below, and in a list
    // item they would make a heading of the item above. After a star, stars would make the whole
    // line a break, which ends the list.
    match text {
        "---" if marker == Some('*') => return Ok(Some("---".into())),
        "---" if is_first || item.is_some() => return Ok(Some("***".into())),
        "***" if marker == Some('*') => return Ok(Some("---".into())),
        "---" | "***" | "___" => return Ok(Some(text.into())),
        _ => {}
    }
    let language = text.strip_prefix("```");
    let is_language = |language: &str| {
        !language.contains(|character: char| character.is_whitespace() || character == '`')
    };
    Ok(language
        .filter(|language| is_language(language))
        .map(|language| format!("```{language}\n```")))
}

/// Starts a line as Enter does, and then puts the block that the symbols before it stand for in
/// place of the two lines, as a substitution that undo takes back alone.
fn start_block_with_enter(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    symbols: &str,
) -> Result<Outcome, EditError> {
    let cursor = viewpoint.selection.head;
    let outcome = end_line(document, viewpoint, false)?;
    let typed = viewpoint.selection;
    if outcome != Outcome::Done || typed.head.section != cursor.section {
        return Ok(outcome);
    }
    let section = section_with(document, viewpoint, typed.head)?;
    let index = section.block_at(cursor.offset);
    let Some(start) = section.blocks.get(index).map(|block| block.content.start) else {
        return Ok(outcome);
    };
    let ending = document.line_ending(typed.head)?;
    let range = start..typed.head.offset;
    let Some(started) = section.paste(range, symbols, ending, ViewMode::Hidden, None) else {
        return Ok(outcome);
    };
    let after = section.with_edits(&started.edits);
    let started_block = after.blocks.get(after.block_at(started.cursor));
    let is_started = started_block
        .is_some_and(|block| matches!(block.kind, BlockKind::SceneBreak | BlockKind::Code { .. }));
    if !is_started {
        return Ok(outcome);
    }
    let finished = Selection::cursor(Position {
        offset: started.cursor,
        ..typed.head
    });
    let line = viewpoint.line;
    document.apply(Change {
        edits: edits_in(typed.head.section, started.edits).collect(),
        origin: Origin::Substitution,
        selection_before: typed,
        selection_after: finished,
    })?;
    viewpoint.select(document, finished);
    document.finish_taken_back(Place {
        position: typed.head,
        line,
    });
    Ok(outcome)
}

/// The fenced code block with the cursor in hidden mode, with its block in the view and the place
/// of the cursor in its text.
fn code_at_cursor(
    document: &Document,
    viewpoint: &Viewpoint,
) -> Result<Option<(Section, usize, View, ScreenPosition)>, EditError> {
    let selection = viewpoint.selection;
    if viewpoint.mode != ViewMode::Hidden || !selection.is_cursor() {
        return Ok(None);
    }
    let cursor = selection.head;
    let section = section_with(document, viewpoint, cursor)?;
    let view = View::of(section.parsed(), ViewMode::Hidden);
    let place = view.screen_position(cursor.offset);
    let index = section.block_at(cursor.offset);
    let is_fenced = section.blocks.get(index).is_some_and(|block| {
        matches!(block.kind, BlockKind::Code { .. }) && section.fence(block).is_some()
    });
    let is_code = view
        .blocks()
        .get(place.block)
        .is_some_and(|block| matches!(block.kind, BlockKind::Code { .. }));
    Ok((is_fenced && is_code).then_some((section, index, view, place)))
}

/// Enter at the end of fenced code that ends with two empty lines takes them out, and starts an
/// empty line below the code, as many editors do on the third Enter. Returns whether it did.
fn leave_code(document: &mut Document, viewpoint: &mut Viewpoint) -> Result<bool, EditError> {
    let Some((section, index, view, place)) = code_at_cursor(document, viewpoint)? else {
        return Ok(false);
    };
    let Some(shown) = view.blocks().get(place.block) else {
        return Ok(false);
    };
    let Some(block) = section.blocks.get(index) else {
        return Ok(false);
    };
    let close = section.fence(block).and_then(|fence| fence.close);
    let Some(close) =
        close.filter(|_| place.offset == shown.text.len() && shown.text.ends_with("\n\n"))
    else {
        return Ok(false);
    };
    let line_end_before = |at: usize| -> Option<usize> {
        let before = section.text.get(..at)?;
        let end = before.rfind('\n')?;
        let is_crlf = before.get(..end).is_some_and(|text| text.ends_with('\r'));
        Some(if is_crlf { end.saturating_sub(1) } else { end })
    };
    let Some(last_end) = line_end_before(close) else {
        return Ok(false);
    };
    // The two empty lines go whole, with the symbols of any quote they're in.
    let Some(start) = line_end_before(last_end).and_then(line_end_before) else {
        return Ok(false);
    };
    let cursor = viewpoint.selection.head;
    let line_before = viewpoint.line;
    let ending = document.line_ending(cursor)?;
    let line = [
        ending,
        &section.blank_line(&block.containers),
        ending,
        &section.indentation(&block.containers),
    ]
    .concat();
    let end = block.source.end;
    let removed = last_end.checked_sub(start);
    let Some(offset) = removed.and_then(|removed| end.checked_sub(removed)) else {
        return Ok(false);
    };
    let after = Selection::cursor(Position {
        offset: offset + line.len(),
        ..cursor
    });
    document.end_run();
    document.apply_between(
        Change {
            edits: vec![
                Edit {
                    section: cursor.section,
                    range: start..last_end,
                    text: String::new(),
                },
                Edit {
                    section: cursor.section,
                    range: end..end,
                    text: line,
                },
            ],
            origin: Origin::Command,
            selection_before: viewpoint.selection,
            selection_after: after,
        },
        viewpoint.line,
        EmptyLine::Blank,
    )?;
    let place = Place {
        position: cursor,
        line: line_before,
    };
    viewpoint.select(document, after);
    document.end_run();
    document.finish_taken_back(place);
    Ok(true)
}

/// Backspace in empty fenced code takes the code out, and leaves an empty line in its place.
/// Returns whether it did.
fn remove_empty_code(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<bool, EditError> {
    if document.line_before(viewpoint.selection.head).is_some() {
        return Ok(false);
    }
    let Some((section, index, view, place)) = code_at_cursor(document, viewpoint)? else {
        return Ok(false);
    };
    let is_empty = view
        .blocks()
        .get(place.block)
        .is_some_and(|block| block.text.is_empty());
    let Some(block) = section.blocks.get(index).filter(|_| is_empty) else {
        return Ok(false);
    };
    // Markdown ends an item whose first two lines are empty, so what's below would leave it.
    let item = block.containers.iter().rev().find(|container| {
        matches!(
            container.kind,
            ContainerKind::Item { .. } | ContainerKind::Footnote { .. }
        )
    });
    let below = section.blocks.iter().skip(index + 1);
    let mut below = below.filter(|below| below.kind != BlockKind::Blank);
    let is_item_below = item.is_some_and(|item| {
        block.source.start <= item.source.start
            && below
                .next()
                .is_some_and(|below| below.containers.contains(item))
    });
    if is_item_below {
        return Ok(false);
    }
    let Some(fence) = section.fence(block) else {
        return Ok(false);
    };
    let cursor = viewpoint.selection.head;
    let start = fence.start;
    let range = start..block.source.end;
    // An item left empty can't break into a paragraph above, so its symbols would become text.
    let letters = |section: &Section| -> String {
        let view = View::of(section.parsed(), ViewMode::Hidden);
        let blocks = view.blocks().iter();
        let texts = blocks.flat_map(|block| block.text.chars());
        texts
            .filter(|character| !character.is_whitespace())
            .collect()
    };
    let without = section.with_edits(&vec![(range.clone(), String::new())]);
    if letters(&section) != letters(&without) {
        return Ok(false);
    }
    let after = Selection::cursor(Position {
        offset: start,
        ..cursor
    });
    document.apply_between(
        Change {
            edits: vec![Edit {
                section: cursor.section,
                range,
                text: String::new(),
            }],
            origin: Origin::Deleting,
            selection_before: viewpoint.selection,
            selection_after: after,
        },
        viewpoint.line,
        EmptyLine::Blank,
    )?;
    viewpoint.select(document, after);
    Ok(true)
}

fn insert_scene_break(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<Outcome, EditError> {
    if !holds_blocks(document, viewpoint)? {
        return Ok(Outcome::CannotPaste);
    }
    let end = viewpoint.selection.end();
    let view =
        View::new(document, end.section, viewpoint.mode).ok_or(EditError::NoSuchPosition(end))?;
    let place = view.screen_position(end.offset);
    let block = view.blocks().get(place.block);
    let has_text_after = block.is_some_and(|block| block.text.len() > place.offset);
    // The break goes where the cursor is once the selection is gone, which can be in another
    // list or quote than either of its ends.
    let containers = if viewpoint.selection.is_cursor() {
        block.map(container_kinds)
    } else {
        let (mut without, mut cursor) = (document.clone(), viewpoint.clone());
        let deleted =
            replace_selection(&mut without, &mut cursor, Typed::Nothing, Origin::Deleting)?;
        let at = cursor.selection.end();
        let view =
            View::new(&without, at.section, cursor.mode).ok_or(EditError::NoSuchPosition(at))?;
        let block = view.blocks().get(view.screen_position(at.offset).block);
        block
            .filter(|_| deleted == Outcome::Done)
            .map(container_kinds)
    };
    // After a `*` or `-` list symbol, a break of the same symbol reads as one break across the
    // whole line, which ends the list.
    for symbols in ["***", "---"] {
        let is_in_place = |block: &ViewBlock| Some(container_kinds(block)) == containers;
        let outcome =
            insert_break_with(document, viewpoint, symbols, has_text_after, &is_in_place)?;
        if outcome != Outcome::CannotPaste {
            return Ok(outcome);
        }
    }
    insert_break_with(document, viewpoint, "***", has_text_after, &|_| true)
}

fn container_kinds(block: &ViewBlock) -> Vec<ContainerKind> {
    let containers = block.containers.iter();
    containers.map(|container| container.kind.clone()).collect()
}

fn insert_break_with(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    symbols: &str,
    has_text_after: bool,
    is_in_place: &dyn Fn(&ViewBlock) -> bool,
) -> Result<Outcome, EditError> {
    paste(
        document,
        viewpoint,
        symbols,
        Origin::Command,
        |view, cursor| {
            let place = view.screen_position(cursor);
            let blocks = view.blocks();
            let is_break = blocks
                .get(place.block)
                .is_some_and(|block| block.kind == BlockKind::SceneBreak && is_in_place(block));
            if !is_break {
                return None;
            }
            if !has_text_after {
                return Some(cursor);
            }
            let below = blocks.iter().enumerate().skip(place.block + 1);
            let mut below = below.filter(|(_, block)| block.kind != BlockKind::Blank);
            let next = below.next().map(|(index, _)| ScreenPosition {
                block: index,
                offset: 0,
            });
            Some(
                next.and_then(|next| view.source_offset(next))
                    .unwrap_or(cursor),
            )
        },
    )
}

/// Where the text after a place on its line starts, after its spaces, or `None` if there's only
/// space after the place on its line.
pub fn text_after_on_line(
    document: &Document,
    mode: ViewMode,
    place: Position,
) -> Result<Option<Position>, EditError> {
    let view = View::new(document, place.section, mode).ok_or(EditError::NoSuchPosition(place))?;
    let screen = view.screen_position(place.offset);
    let Some(block) = view.blocks().get(screen.block) else {
        return Ok(None);
    };
    let rest = block.text.get(screen.offset..).unwrap_or("");
    let line = rest.split('\n').next().unwrap_or("");
    let text = line.trim_start_matches([' ', '\t']);
    if text.trim().is_empty() {
        return Ok(None);
    }
    let offset = screen.offset + line.len() - text.len();
    let at = ScreenPosition {
        block: screen.block,
        offset,
    };
    Ok(view.source_offset(at).map(|offset| Position {
        section: place.section,
        offset,
    }))
}

/// Whether the selection can be replaced with blocks of their own, which it can't in code, raw
/// source, frontmatter or a table.
fn holds_blocks(document: &Document, viewpoint: &Viewpoint) -> Result<bool, EditError> {
    let (start, end) = (viewpoint.selection.start(), viewpoint.selection.end());
    for position in [start, end] {
        let section = section(document, position)?;
        let block = section.blocks.get(section.block_at(position.offset));
        let is_table = block.is_some_and(|block| {
            let mut containers = block.containers.iter();
            containers.any(|container| container.kind == ContainerKind::Table)
        });
        if is_table || block.is_some_and(|block| !block.holds_formatting()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// How many line endings a text ends with. `\r\n` is one, and so is `\r` or `\n` alone.
fn line_endings_at_end(text: &str) -> usize {
    let mut rest = text;
    let mut count = 0;
    while let Some(shorter) = rest
        .strip_suffix("\r\n")
        .or_else(|| rest.strip_suffix(['\r', '\n']))
    {
        rest = shorter;
        count += 1;
    }
    count
}

fn insert_footnote(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<Outcome, EditError> {
    document.end_run();
    let end = viewpoint.selection.end();
    let (mode, formats) = (viewpoint.mode, viewpoint.formats);
    let section = section_with(document, viewpoint, end)?;
    let text = &section.text;
    let label = (1..)
        .map(|number: u32| number.to_string())
        .find(|label| !text.contains(&format!("[^{label}]")))
        .unwrap_or_default();
    let ending = document.line_ending(end)?;
    // A line feed right after a lone carriage return makes one Windows line ending of the two.
    let is_joined = text.ends_with('\r') && ending.starts_with('\n');
    let blank = match line_endings_at_end(text) {
        0 => [ending, ending].concat(),
        1 if is_joined => [ending, ending].concat(),
        1 => ending.to_string(),
        _ => String::new(),
    };
    let place = section.link_end_around(end.offset).unwrap_or(end.offset);
    let is_line_ending = |character| matches!(character, '\r' | '\n');
    let is_on_last_lines = text
        .get(place..)
        .is_some_and(|rest| rest.chars().all(is_line_ending))
        && text
            .get(..place)
            .is_some_and(|before| before.is_empty() || before.ends_with('\n'));
    // On the blank lines at the end, the reference goes on the first and the note below it.
    let (at_end, note) = if is_on_last_lines {
        let note = format!("{ending}{ending}[^{label}]: ");
        (place..text.len(), note)
    } else {
        (text.len()..text.len(), format!("{blank}[^{label}]: "))
    };
    let noted = section.with_edits(&vec![(at_end.clone(), note.clone())]);
    let range = place..place;
    let reference = format!("[^{label}]");
    let Some(pasted) = noted.paste(range, &reference, ending, mode, formats) else {
        return Ok(Outcome::CannotPaste);
    };
    let is_before_note = pasted
        .edits
        .iter()
        .all(|(range, _)| range.end <= text.len());
    let after = noted.with_edits(&pasted.edits);
    let place = after.text.len();
    let is_footnote = after.blocks.iter().any(|block| {
        block.containers.iter().any(|container| {
            container.kind
                == ContainerKind::Footnote {
                    label: label.clone(),
                }
                && container.source.end == place
        })
    });
    let is_reference = |block: &crate::markdown::Block| {
        block.spans.iter().any(|span| {
            span.kind == RunKind::FootnoteReference
                && span.link.is_none()
                && after.text.get(span.source.clone()) == Some(reference.as_str())
        })
    };
    let references = after
        .blocks
        .iter()
        .filter(|block| is_reference(block))
        .count();
    let footnote = ContainerKind::Footnote {
        label: label.clone(),
    };
    let shown = |section: &Section| {
        let view = View::of(section.parsed(), ViewMode::Hidden);
        let mut blocks = Vec::new();
        for block in view.blocks() {
            let is_note = block
                .containers
                .iter()
                .any(|container| container.kind == footnote);
            if is_note {
                continue;
            }
            let mut letters = Vec::new();
            for run in &block.runs {
                let shown = block.text.get(run.screen.clone()).unwrap_or_default();
                if run.kind == RunKind::FootnoteReference && shown == label {
                    continue;
                }
                let link = run.link.and_then(|link| block.links.get(link));
                let address = link.map(|link| link.address.clone());
                let image = match &run.kind {
                    RunKind::Image { address, .. } => Some(address.clone()),
                    _ => None,
                };
                let run_letters = shown.chars();
                letters.extend(run_letters.map(|letter| (letter, address.clone(), image.clone())));
            }
            if !letters.is_empty() {
                blocks.push(letters);
            }
        }
        blocks
    };
    let is_text_kept = shown(&section) == shown(&after);
    if !is_before_note || !is_footnote || references != 1 || !is_text_kept {
        return Ok(Outcome::CannotPaste);
    }
    let edits = if is_on_last_lines {
        vec![smallest_edit(0, &section.text, &after.text)]
    } else {
        let mut edits = pasted.edits;
        edits.push((at_end, note));
        edits
    };
    let cursor = Position {
        section: end.section,
        offset: place,
    };
    let selection = viewpoint.selection;
    document.apply_between(
        Change {
            edits: edits_in(end.section, edits).collect(),
            origin: Origin::Command,
            selection_before: selection,
            selection_after: Selection::cursor(cursor),
        },
        viewpoint.line,
        EmptyLine::Blank,
    )?;
    viewpoint.select(document, Selection::cursor(cursor));
    document.end_run();
    Ok(Outcome::Done)
}

fn insert_code_block(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<Outcome, EditError> {
    if !holds_blocks(document, viewpoint)? {
        return Ok(Outcome::CannotPaste);
    }
    let (start, end) = (viewpoint.selection.start(), viewpoint.selection.end());
    let mut lines = Vec::new();
    for (index, section, range) in sections_in(document, (start, end))? {
        // Hidden mode shows an image as one character, and links and footnotes without their
        // addresses, so the code takes the markdown that faded mode shows.
        let view =
            View::new(document, index, ViewMode::Faded).ok_or(EditError::NoSuchPosition(start))?;
        // Hidden mode doesn't show the spaces after the symbols that a block starts with, so
        // they aren't part of what's selected there. Neither are the symbols, if the selection
        // ends among them.
        let block = section.blocks.get(section.block_at(range.start));
        let text_start = block
            .filter(|block| viewpoint.mode == ViewMode::Hidden && block.holds_formatting())
            .map(|block| block.content.start.min(range.end))
            .filter(|text_start| {
                let lead = section.text.get(range.start..*text_start);
                *text_start == range.end || lead.is_some_and(|lead| lead.trim().is_empty())
            })
            .unwrap_or(range.start);
        let (first, last) = (
            view.screen_position(range.start.max(text_start)),
            view.screen_position(range.end),
        );
        let blocks = view.blocks().range(first.block..last.block + 1);
        for (block, at) in blocks.into_iter().flatten().zip(first.block..) {
            let from = if at == first.block { first.offset } else { 0 };
            let to = if at == last.block {
                last.offset
            } else {
                block.text.len()
            };
            let text = block.text.get(from..to.max(from)).unwrap_or("");
            lines.push(text.to_string());
        }
    }
    // Markdown reads a line of only spaces as a blank line, which loses its spaces in a list, so
    // such lines become empty, and are left out at the ends.
    let joined = lines.join("\n");
    let lines: Vec<&str> = joined
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .map(|line| if line.trim().is_empty() { "" } else { line })
        .collect();
    let first = lines.iter().position(|line| !line.is_empty());
    let first = first.unwrap_or(lines.len());
    let last = lines.iter().rposition(|line| !line.is_empty());
    let last = last.map_or(first, |last| last + 1);
    let code = lines.get(first..last).unwrap_or_default().join("\n");
    let longest = code.split(|character| character != '`').map(str::len).max();
    let fence = "`".repeat(longest.unwrap_or(0).max(2) + 1);
    // In faded mode a letter typed before the closing fence would go on its line.
    let text = if code.is_empty() && viewpoint.mode == ViewMode::Faded {
        format!("{fence}\n\n{fence}")
    } else if code.is_empty() {
        format!("{fence}\n{fence}")
    } else {
        format!("{fence}\n{code}\n{fence}")
    };
    // Text after the selection on the same line would go on the closing fence, which then
    // wouldn't close the code. Spaces before that text would make it indented code.
    let (text, end) = match text_after_on_line(document, viewpoint.mode, end)? {
        Some(end) => (format!("{text}\n"), end),
        None => (text, end),
    };
    let before = View::new(document, start.section, viewpoint.mode)
        .ok_or(EditError::NoSuchPosition(start))?;
    let own = before
        .blocks()
        .get(before.screen_position(start.offset).block);
    let outer: Vec<ContainerKind> = own.map_or_else(Vec::new, container_kinds);
    paste_over(
        document,
        viewpoint,
        (start, end),
        &text,
        Origin::Command,
        |view, cursor| {
            let place = view.screen_position(cursor);
            let blocks = view.blocks().iter().enumerate().take(place.block + 1);
            let found = blocks
                .rev()
                .find(|(_, block)| matches!(block.kind, BlockKind::Code { .. }));
            let (index, block) = found?;
            // Without the selection, symbols beside it can start a list or a quote, and the
            // code would go in that.
            if !outer.starts_with(&container_kinds(block)) {
                return None;
            }
            // The code that the paste leaves can hold more: indentation that's deeper than
            // its place, or the text below it if its fences are read as something else.
            let literal = block.runs.iter().filter(|run| run.kind == RunKind::Literal);
            let held = literal.filter_map(|run| block.text.get(run.screen.clone()));
            let held: String = held.flat_map(|text| text.split(['\r', '\n'])).collect();
            if held != code.replace('\n', "") {
                return None;
            }
            let mut runs = block.runs.iter().rev();
            let literal = runs.find(|run| run.kind == RunKind::Literal);
            let after_fence = block.text.find('\n').map_or(0, |line_break| line_break + 1);
            match literal {
                Some(run) => Some(run.source.end),
                None => view.source_offset(ScreenPosition {
                    block: index,
                    offset: after_fence,
                }),
            }
        },
    )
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

fn set_link(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    address: Option<&str>,
) -> Result<Outcome, EditError> {
    document.end_run();
    let selection = viewpoint.selection;
    let (mut start, mut end) = (selection.start(), selection.end());
    let mut edits = Vec::new();
    let mut has_address = false;
    if selection.is_cursor() {
        let section = section(document, start)?;
        let Some((index, atoms, link)) = section.link_at(start.offset) else {
            let Some(address) = address else {
                return Ok(Outcome::NoLink);
            };
            return insert_link(document, viewpoint, address);
        };
        if address == Some(link.address.as_str()) {
            return Ok(Outcome::Done);
        }
        let inline = section
            .inline(&(index..index + 1))
            .ok_or(EditError::NoSuchPosition(start))?;
        let (link_edits, range) = match section.link_atoms(index, &inline, atoms, address) {
            Some(Linked::Changed(edits, range)) => (edits, range),
            Some(Linked::Unchanged) => return Ok(Outcome::Done),
            None => return Ok(Outcome::CannotFormat),
        };
        edits.extend(edits_in(start.section, link_edits));
        start.offset = range.end;
        end.offset = range.end;
    } else {
        for (index, section, range) in sections_in(document, (start, end))? {
            let Some((section_edits, range)) = section.set_link(&range, address) else {
                return Ok(Outcome::CannotFormat);
            };
            if section_edits.is_empty() {
                let first = section.first_link(&range).map(|link| link.address);
                has_address |= address.is_some() && first.as_deref() == address;
                continue;
            }
            edits.extend(edits_in(index, section_edits));
            if index == start.section {
                start.offset = range.start;
            }
            if index == end.section {
                end.offset = range.end;
            }
        }
    }
    if edits.is_empty() {
        return Ok(match address {
            None => Outcome::NoLink,
            Some(_) if selection.is_cursor() || has_address => Outcome::Done,
            Some(_) => Outcome::CannotFormat,
        });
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

/// Puts an address in at the cursor as a link to itself.
fn insert_link(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    address: &str,
) -> Result<Outcome, EditError> {
    let Some(link) = InlineLink::to(address, "") else {
        return Ok(Outcome::CannotFormat);
    };
    let label: String = address
        .chars()
        .map(|character| {
            if matches!(
                character,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '~' | '!' | '#'
            ) {
                format!("\\{character}")
            } else {
                character.to_string()
            }
        })
        .collect();
    let markdown = format!("{}{label}{}", link.open, link.close);
    paste(
        document,
        viewpoint,
        &markdown,
        Origin::Command,
        |view, cursor| {
            let place = view.screen_position(cursor);
            let block = view.blocks().get(place.block)?;
            // Faded mode shows the link's closing symbols, which belong to no link, before the
            // cursor.
            let runs = block.runs.iter().rev();
            let mut runs = runs.filter(|run| run.screen.end <= place.offset);
            let run = runs.find(|run| run.kind != RunKind::Symbol || run.link.is_some())?;
            let link = block.links.get(run.link?)?;
            (link.address == address && run.kind != RunKind::Literal).then_some(cursor)
        },
    )
}

/// Ticks or clears the check boxes of the tasks at a place, or else at the cursor or in the
/// selection. The selection stays where it is.
pub fn toggle_done(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    place: Option<Position>,
) -> Result<Outcome, EditError> {
    let selection = viewpoint.selection;
    let (start, end) = match place {
        Some(place) => (place, place),
        None => (selection.start(), selection.end()),
    };
    document.check_selection(Selection {
        anchor: start,
        head: end,
    })?;
    let mut tasks = Vec::new();
    for (index, section, range) in sections_in(document, (start, end))? {
        let blocks = if start == end {
            vec![section.block_at(range.start)]
        } else {
            section.touched_blocks(&range, index == start.section)
        };
        let found = section.tasks_of(&blocks).into_iter();
        tasks.extend(found.map(|(item, is_done)| (index, section.box_of(&item), is_done)));
    }
    if tasks.is_empty() {
        return Ok(Outcome::NoTask);
    }
    let is_done = !tasks.iter().all(|(_, _, is_done)| *is_done);
    let tick = if is_done { "x" } else { " " };
    let edits: Vec<Edit> = tasks
        .into_iter()
        .filter(|(_, _, was_done)| *was_done != is_done)
        .filter_map(|(section, range, _)| {
            Some(Edit {
                section,
                range: range?,
                text: tick.into(),
            })
        })
        .collect();
    if edits.is_empty() {
        return Ok(Outcome::NoTask);
    }
    document.end_run();
    document.apply_between(
        Change {
            edits,
            origin: Origin::Command,
            selection_before: selection,
            selection_after: selection,
        },
        viewpoint.line,
        viewpoint.line,
    )?;
    let formats = viewpoint.formats;
    viewpoint.select(document, selection);
    viewpoint.formats = formats;
    document.end_run();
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
