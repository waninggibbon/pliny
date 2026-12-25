use std::{error::Error, fmt, ops::Range};

use crate::{
    Change, Document, Edit, EditError, Format, Formats, Origin, Position, Selection, ViewMode,
    formatting::{Edits, Replacement, Section, Typed},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Types one key press, which can hold more than one character.
    Type(String),
    NewLine,
    /// Deletes the selection, or the character before the cursor.
    Backspace,
    /// Deletes the selection, or the character after the cursor.
    Delete,
    Undo,
    Redo,
    /// Turns a format on for all of the selection, or off if all of it has the format already.
    /// With nothing selected, it applies to what the writer types next.
    Format(Format),
    View(ViewMode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Outcome {
    Done,
    /// Nothing changed, because markdown has no way to format this selection, or because nothing
    /// in it can be formatted.
    CannotFormat,
}

/// Where a writer is in a document, and how they see it. Several can share one document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewpoint {
    selection: Selection,
    mode: ViewMode,
    /// What to type next with, if the text around the cursor doesn't say.
    formats: Option<Formats>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandError {
    Unknown,
    NeedsText,
    TakesNoText,
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unknown => "there is no command with this name",
            Self::NeedsText => "this command needs text",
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
            "edit.new_line" => Self::NewLine,
            "edit.backspace" => Self::Backspace,
            "edit.delete" => Self::Delete,
            "edit.undo" => Self::Undo,
            "edit.redo" => Self::Redo,
            "format.bold" => Self::Format(Format::Bold),
            "format.italic" => Self::Format(Format::Italic),
            "format.strikethrough" => Self::Format(Format::Strikethrough),
            "format.code" => Self::Format(Format::Code),
            "view.hidden" => Self::View(ViewMode::Hidden),
            "view.faded" => Self::View(ViewMode::Faded),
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
            Self::NewLine => "edit.new_line",
            Self::Backspace => "edit.backspace",
            Self::Delete => "edit.delete",
            Self::Undo => "edit.undo",
            Self::Redo => "edit.redo",
            Self::Format(Format::Bold) => "format.bold",
            Self::Format(Format::Italic) => "format.italic",
            Self::Format(Format::Strikethrough) => "format.strikethrough",
            Self::Format(Format::Code) => "format.code",
            Self::View(ViewMode::Hidden) => "view.hidden",
            Self::View(ViewMode::Faded) => "view.faded",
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
                replace_selection(document, viewpoint, Typed::Text(text), Origin::Typing)?;
            }
            Self::Type(_) | Self::NewLine => {
                let line_ending = Typed::LineBreak(document.line_ending(selection.start())?);
                replace_selection(document, viewpoint, line_ending, Origin::Command)?;
            }
            Self::Backspace | Self::Delete => {
                if selection.is_cursor() {
                    let is_backspace = *self == Self::Backspace;
                    let (range, mode) = character_beside(document, viewpoint, is_backspace)?;
                    let nothing = Typed::Nothing;
                    replace(document, viewpoint, range, mode, nothing, Origin::Deleting)?;
                } else {
                    replace_selection(document, viewpoint, Typed::Nothing, Origin::Deleting)?;
                }
            }
            Self::Undo => viewpoint.follow(&document.undo()?),
            Self::Redo => viewpoint.follow(&document.redo()?),
            Self::Format(format) => return toggle_format(document, viewpoint, *format),
            Self::View(mode) => viewpoint.mode = *mode,
        }
        Ok(Outcome::Done)
    }
}

impl Viewpoint {
    pub fn new(selection: Selection, mode: ViewMode) -> Self {
        Self {
            selection,
            mode,
            formats: None,
        }
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn mode(&self) -> ViewMode {
        self.mode
    }

    /// Moves the cursor or selection, which cancels formatting that waits for the next letter.
    ///
    /// Call [`Document::end_run`] too if the writer moved it.
    pub fn select(&mut self, selection: Selection) {
        self.selection = selection;
        self.formats = None;
    }

    fn follow(&mut self, changes: &[Change]) {
        if let Some(change) = changes.last() {
            self.select(change.selection_after);
        }
    }
}

fn section(document: &Document, position: Position) -> Result<Section, EditError> {
    document
        .section_text(position.section)
        .map(Section::new)
        .ok_or(EditError::NoSuchPosition(position))
}

/// The range that Backspace or Delete removes when nothing is selected, and the mode to remove it
/// in. Where a block's own symbols are in the way, it removes those as faded mode would.
fn character_beside(
    document: &Document,
    viewpoint: &Viewpoint,
    is_before: bool,
) -> Result<((Position, Position), ViewMode), EditError> {
    let cursor = viewpoint.selection.head;
    if viewpoint.mode == ViewMode::Hidden
        && let Some(range) = section(document, cursor)?.character_beside(cursor.offset, is_before)
    {
        let position = |offset| Position { offset, ..cursor };
        let range = (position(range.start), position(range.end));
        return Ok((range, ViewMode::Hidden));
    }
    let range = if is_before {
        (document.previous_character(cursor)?, cursor)
    } else {
        (cursor, document.next_character(cursor)?)
    };
    Ok((range, ViewMode::Faded))
}

fn replace_selection(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    typed: Typed<'_>,
    origin: Origin,
) -> Result<(), EditError> {
    let range = (viewpoint.selection.start(), viewpoint.selection.end());
    replace(document, viewpoint, range, viewpoint.mode, typed, origin)
}

/// The text goes in the first section. Sections in between end up empty but stay.
fn replace(
    document: &mut Document,
    viewpoint: &mut Viewpoint,
    (start, end): (Position, Position),
    mode: ViewMode,
    typed: Typed<'_>,
    origin: Origin,
) -> Result<(), EditError> {
    let to_edits = |index: usize, edits: Edits| {
        edits.into_iter().map(move |(range, text)| Edit {
            section: index,
            range,
            text,
        })
    };
    let formats = viewpoint.formats;
    let replace_in_section = |index, typed| -> Result<Replacement, EditError> {
        let range = offsets_in_section(document, (start, end), index)?;
        let position = Position {
            section: index,
            offset: range.start,
        };
        Ok(section(document, position)?.replace(range, typed, mode, formats))
    };
    let first = replace_in_section(start.section, typed)?;
    let mut edits: Vec<Edit> = to_edits(start.section, first.edits).collect();
    for index in start.section.saturating_add(1)..=end.section {
        let rest = replace_in_section(index, Typed::Nothing)?;
        edits.extend(to_edits(index, rest.edits));
    }
    let cursor = |offset| Selection::cursor(Position { offset, ..start });
    let typed = cursor(first.cursor);
    document.apply(Change {
        edits,
        origin,
        selection_before: viewpoint.selection,
        selection_after: typed,
    })?;
    viewpoint.select(typed);
    if let Some((edits, offset)) = first.substitution {
        let finished = cursor(offset);
        document.apply(Change {
            edits: to_edits(start.section, edits).collect(),
            origin: Origin::Substitution,
            selection_before: typed,
            selection_after: finished,
        })?;
        viewpoint.select(finished);
    }
    let cursor = viewpoint.selection.head;
    if let Some(formats) = first.formats {
        let around = section(document, cursor)?.formats_at(cursor.offset, viewpoint.mode);
        viewpoint.formats = (formats != around).then_some(formats);
    }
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
            .section_text(index)
            .ok_or(EditError::NoSuchPosition(position))?
            .len()
    };
    Ok(from..to)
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
        if !section.can_format_at(start.offset) {
            return Ok(Outcome::CannotFormat);
        }
        let around = section.formats_at(start.offset, viewpoint.mode);
        let formats = viewpoint.formats.unwrap_or(around);
        let formats = if formats.contains(format) {
            formats.without(format)
        } else {
            formats.with(format)
        };
        viewpoint.formats = (formats != around).then_some(formats);
        return Ok(Outcome::Done);
    }

    let mut sections = Vec::new();
    for index in start.section..=end.section {
        let position = Position {
            section: index,
            offset: 0,
        };
        let range = offsets_in_section(document, (start, end), index)?;
        sections.push((index, section(document, position)?, range));
    }
    let has_format: Vec<bool> = sections
        .iter()
        .filter_map(|(_, section, range)| section.has_format(range, format))
        .collect();
    let is_on = has_format.contains(&false);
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
    let selection_after = if selection.anchor <= selection.head {
        Selection {
            anchor: start,
            head: end,
        }
    } else {
        Selection {
            anchor: end,
            head: start,
        }
    };
    document.apply(Change {
        edits,
        origin: Origin::Command,
        selection_before: selection,
        selection_after,
    })?;
    viewpoint.select(selection_after);
    Ok(Outcome::Done)
}
