use std::{error::Error, fmt};

use crate::{Change, Document, EditError, Origin, Position, Selection};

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
        }
    }

    /// Returns the selection to show afterwards. If it returns an error, nothing has changed.
    pub fn run(
        &self,
        document: &mut Document,
        selection: Selection,
    ) -> Result<Selection, EditError> {
        let (start, end) = (selection.start(), selection.end());
        match self {
            Self::Type(text) if !matches!(text.as_str(), "\n" | "\r" | "\r\n") => {
                replace_selection(document, selection, (start, end), text, Origin::Typing)
            }
            Self::Type(_) | Self::NewLine => {
                let line_ending = document.line_ending(start)?;
                replace_selection(
                    document,
                    selection,
                    (start, end),
                    line_ending,
                    Origin::Command,
                )
            }
            Self::Backspace => {
                let start = if selection.is_cursor() {
                    document.previous_character(start)?
                } else {
                    start
                };
                replace_selection(document, selection, (start, end), "", Origin::Typing)
            }
            Self::Delete => {
                let end = if selection.is_cursor() {
                    document.next_character(end)?
                } else {
                    end
                };
                replace_selection(document, selection, (start, end), "", Origin::Typing)
            }
            Self::Undo => Ok(selection_after(&document.undo()?, selection)),
            Self::Redo => Ok(selection_after(&document.redo()?, selection)),
        }
    }
}

fn replace_selection(
    document: &mut Document,
    selection: Selection,
    (start, end): (Position, Position),
    text: &str,
    origin: Origin,
) -> Result<Selection, EditError> {
    let selection_after = Selection::cursor(Position {
        offset: start.offset.saturating_add(text.len()),
        ..start
    });
    document.apply(Change {
        edits: document.replacement(start, end, text)?,
        origin,
        selection_before: selection,
        selection_after,
    })?;
    Ok(selection_after)
}

fn selection_after(changes: &[Change], selection: Selection) -> Selection {
    changes
        .last()
        .map_or(selection, |change| change.selection_after)
}
