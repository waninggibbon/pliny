use std::{error::Error, fmt};

use pliny_doc as doc;

/// It's signed because Swift counts with `Int`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Count(pub i64);

impl From<usize> for Count {
    fn from(count: usize) -> Self {
        Self(i64::try_from(count).unwrap_or(i64::MAX))
    }
}

impl TryFrom<Count> for usize {
    type Error = DraftError;

    fn try_from(count: Count) -> Result<Self, DraftError> {
        Self::try_from(count.0).map_err(|_| DraftError::NoSuchPosition)
    }
}

/// UTF-16 units, as in `NSRange`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TextRange {
    pub location: Count,
    pub length: Count,
}

/// UTF-16 offsets in the page's text. Both are the same for a cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TextSelection {
    pub anchor: Count,
    /// The end that moves when the writer extends the selection. It can come before the anchor.
    pub head: Count,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ViewMode {
    /// Leaves markdown symbols out.
    Hidden,
    /// Shows the whole source, and says which parts are symbols.
    Faded,
}

/// Everything a text view needs to show a draft from nothing.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Page {
    /// The blocks' text with a line feed between them. A line break inside a block is U+2028.
    pub text: String,
    pub blocks: Vec<StyledBlock>,
    pub selection: TextSelection,
}

/// What a command did to the page.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Update {
    pub outcome: Outcome,
    /// Nothing if the text is the same.
    pub text: Option<TextChange>,
    /// Nothing if every block has the same text and looks the same.
    pub blocks: Option<BlockChange>,
    pub selection: TextSelection,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TextChange {
    /// In the text before the change.
    pub range: TextRange,
    pub text: String,
}

/// Puts blocks in place of some of the ones before.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct BlockChange {
    /// The index of the first block that goes.
    pub first: Count,
    pub removed: Count,
    /// Where the first new block starts in the text after the change.
    pub start: Count,
    pub blocks: Vec<StyledBlock>,
}

/// A paragraph, heading, table cell or other piece that starts on its own line or in its own cell.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct StyledBlock {
    /// Leaves out the line feed after the block.
    pub length: Count,
    pub kind: BlockKind,
    /// What the block is inside, from the outside in. The number of list items among them is how
    /// deep it's nested.
    pub containers: Vec<Container>,
    /// These cover the block's text in order. An empty block has none.
    pub runs: Vec<StyledRun>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum BlockKind {
    Paragraph,
    /// The level is from 1 to 6.
    Heading {
        level: u8,
    },
    Code {
        language: String,
    },
    /// The header is row 0.
    TableCell {
        row: Count,
        column: Count,
        alignment: Alignment,
    },
    /// The line under a table's header, which only faded mode shows.
    TableRule,
    SceneBreak,
    /// A line with nothing on it.
    Blank,
    /// Frontmatter.
    Properties,
    /// Markdown that shows as its source, such as raw HTML or the address a link refers to.
    Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Alignment {
    Default,
    Left,
    Center,
    Right,
}

/// A quote, list item, footnote or table that a block is inside.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Container {
    pub kind: ContainerKind,
    /// Whether the block above is in the same one. Otherwise this block is the first in it, which
    /// is where a list item's marker goes.
    pub continues: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ContainerKind {
    Quote,
    Item {
        /// The number to show, or nothing for a bullet.
        number: Option<u64>,
        /// Whether a to-do item is done, or nothing if it isn't one.
        done: Option<bool>,
    },
    Footnote {
        label: String,
    },
    Table,
}

/// A stretch of a block's text that looks the same throughout.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct StyledRun {
    /// Counts from the start of the block.
    pub range: TextRange,
    pub kind: RunKind,
    pub formats: Formats,
    pub link: Option<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RunKind {
    /// Text that spelling, quotes and writing checks can read.
    Prose,
    /// Code, frontmatter, an address, or markdown that shows as its source.
    Literal,
    /// Markdown symbols, which only faded mode shows.
    Symbol,
    /// In hidden mode, U+FFFC stands for the whole image.
    Image {
        address: String,
        description: String,
    },
    /// In hidden mode, the text is only the footnote's label.
    FootnoteReference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Formats {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Link {
    pub address: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Format {
    Bold,
    Italic,
    Strikethrough,
    Code,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Command {
    /// Types one key press, which can hold more than one character. U+2028 is a line break here, as
    /// it is in the page's text.
    Type {
        text: String,
    },
    /// Puts text in place of the selection, and reads it as markdown. U+2028 is a line break here
    /// too.
    Paste {
        text: String,
    },
    /// Starts a paragraph or a list item, as Enter does.
    NewLine,
    /// Starts a line in the same paragraph or list item, as Shift+Enter does.
    LineBreak,
    Backspace,
    Delete,
    DeleteWordBefore,
    DeleteWordAfter,
    /// Deletes the selection, or everything between the cursor and a UTF-16 offset in the page's
    /// text. If that's where the cursor is, nothing changes.
    DeleteTo {
        offset: Count,
    },
    /// Deletes the selection. `copy_markdown` gives what to put on the clipboard before this.
    Cut,
    Indent,
    Outdent,
    Undo,
    Redo,
    /// Turns a format on for all of the selection, or off if all of it has the format already.
    /// With nothing selected, it applies to what the writer types next.
    Format {
        format: Format,
    },
    /// The level is from 1 to 6. This and the other block formats go off if every selected
    /// paragraph has them already.
    Heading {
        level: u8,
    },
    BulletedList,
    NumberedList,
    Quote,
    /// Takes off a heading or list, and leaves quotes alone.
    Paragraph,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Outcome {
    Done,
    /// Nothing changed, because markdown can't format this selection.
    CannotFormat,
    /// Nothing changed, because markdown can't write what would be left.
    CannotDelete,
    /// Nothing changed, because markdown can't write the pasted text in that place.
    CannotPaste,
    /// Nothing changed, because automatic corrections can't go there, or because more than the
    /// corrected text would look different.
    CannotCorrect,
}

/// What the text at the cursor or in the selection has already.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FormatState {
    pub formats: Formats,
    pub is_bulleted_list: bool,
    pub is_numbered_list: bool,
    pub style: SelectedStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum SelectedStyle {
    /// Every paragraph has this one.
    Shared {
        style: ParagraphStyle,
    },
    Mixed,
    /// There is no paragraph that can have a style, as in code or a table.
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ParagraphStyle {
    Text,
    /// The level is from 1 to 6.
    Heading {
        level: u8,
    },
    Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Error)]
pub enum DraftError {
    /// The offset is before the start of the text or past its end.
    NoSuchPosition,
    EditsOutOfOrder,
    /// The level isn't from 1 to 6.
    NoSuchHeading,
}

impl fmt::Display for DraftError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NoSuchPosition => "the draft has no such position",
            Self::EditsOutOfOrder => "the edits overlap or are out of order",
            Self::NoSuchHeading => "markdown has no heading of this level",
        })
    }
}

impl Error for DraftError {}

impl From<doc::EditError> for DraftError {
    fn from(error: doc::EditError) -> Self {
        match error {
            doc::EditError::NoSuchPosition(_) => Self::NoSuchPosition,
            doc::EditError::EditsOutOfOrder => Self::EditsOutOfOrder,
        }
    }
}

impl From<ViewMode> for doc::ViewMode {
    fn from(mode: ViewMode) -> Self {
        match mode {
            ViewMode::Hidden => Self::Hidden,
            ViewMode::Faded => Self::Faded,
        }
    }
}

impl From<Format> for doc::Format {
    fn from(format: Format) -> Self {
        match format {
            Format::Bold => Self::Bold,
            Format::Italic => Self::Italic,
            Format::Strikethrough => Self::Strikethrough,
            Format::Code => Self::Code,
        }
    }
}

impl From<doc::Formats> for Formats {
    fn from(formats: doc::Formats) -> Self {
        Self {
            bold: formats.contains(doc::Format::Bold),
            italic: formats.contains(doc::Format::Italic),
            strikethrough: formats.contains(doc::Format::Strikethrough),
            code: formats.contains(doc::Format::Code),
        }
    }
}

impl From<&doc::Link> for Link {
    fn from(link: &doc::Link) -> Self {
        Self {
            address: link.address.clone(),
            title: link.title.clone(),
        }
    }
}

impl From<&doc::BlockKind> for BlockKind {
    fn from(kind: &doc::BlockKind) -> Self {
        match kind {
            doc::BlockKind::Paragraph => Self::Paragraph,
            doc::BlockKind::Heading(level) => Self::Heading { level: *level },
            doc::BlockKind::Code { language } => Self::Code {
                language: language.clone(),
            },
            doc::BlockKind::TableCell {
                row,
                column,
                alignment,
            } => Self::TableCell {
                row: (*row).into(),
                column: (*column).into(),
                alignment: match alignment {
                    doc::Alignment::Default => Alignment::Default,
                    doc::Alignment::Left => Alignment::Left,
                    doc::Alignment::Center => Alignment::Center,
                    doc::Alignment::Right => Alignment::Right,
                },
            },
            doc::BlockKind::TableRule => Self::TableRule,
            doc::BlockKind::SceneBreak => Self::SceneBreak,
            doc::BlockKind::Blank => Self::Blank,
            doc::BlockKind::Properties => Self::Properties,
            doc::BlockKind::Source => Self::Source,
        }
    }
}

impl From<&doc::ContainerKind> for ContainerKind {
    fn from(kind: &doc::ContainerKind) -> Self {
        match kind {
            doc::ContainerKind::Quote => Self::Quote,
            doc::ContainerKind::Item { number, done } => Self::Item {
                number: *number,
                done: *done,
            },
            doc::ContainerKind::Footnote { label } => Self::Footnote {
                label: label.clone(),
            },
            doc::ContainerKind::Table => Self::Table,
        }
    }
}

impl From<&doc::RunKind> for RunKind {
    fn from(kind: &doc::RunKind) -> Self {
        match kind {
            doc::RunKind::Prose => Self::Prose,
            doc::RunKind::Literal => Self::Literal,
            doc::RunKind::Symbol => Self::Symbol,
            doc::RunKind::Image {
                address,
                description,
            } => Self::Image {
                address: address.clone(),
                description: description.clone(),
            },
            doc::RunKind::FootnoteReference => Self::FootnoteReference,
        }
    }
}

impl From<doc::Outcome> for Outcome {
    fn from(outcome: doc::Outcome) -> Self {
        match outcome {
            doc::Outcome::Done => Self::Done,
            doc::Outcome::CannotFormat => Self::CannotFormat,
            doc::Outcome::CannotDelete => Self::CannotDelete,
            doc::Outcome::CannotPaste => Self::CannotPaste,
            doc::Outcome::NoLink | doc::Outcome::NoTask => Self::CannotFormat,
        }
    }
}

impl From<doc::FormatState> for FormatState {
    fn from(state: doc::FormatState) -> Self {
        Self {
            formats: state.formats.into(),
            is_bulleted_list: state.is_bulleted_list,
            is_numbered_list: state.is_numbered_list,
            style: match state.style {
                doc::SelectedStyle::Shared(style) => SelectedStyle::Shared {
                    style: style.into(),
                },
                doc::SelectedStyle::Mixed => SelectedStyle::Mixed,
                doc::SelectedStyle::Unavailable => SelectedStyle::Unavailable,
            },
        }
    }
}

impl From<doc::ParagraphStyle> for ParagraphStyle {
    fn from(style: doc::ParagraphStyle) -> Self {
        match style {
            doc::ParagraphStyle::Text => Self::Text,
            doc::ParagraphStyle::Heading(level) => Self::Heading { level },
            doc::ParagraphStyle::Quote => Self::Quote,
        }
    }
}
