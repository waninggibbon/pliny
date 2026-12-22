use std::path::{Path, PathBuf};

use crate::DiskState;

/// Everything that can go wrong when opening or saving.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The file isn't UTF-8. Nothing was written to it.
    #[error("{} is not UTF-8 text (first bad byte at {valid_up_to})", path.display())]
    NotUtf8 { path: PathBuf, valid_up_to: usize },
    /// The file has no write permission. An atomic save would replace it anyway, so we refuse.
    #[error("{} is read-only", path.display())]
    ReadOnly { path: PathBuf },
    /// The file on disk is no longer what we last read or wrote. Nothing was written.
    ///
    /// To take the disk version, open the file again. To overwrite it with the editor's version,
    /// open it again and save the editor text into the new [`Document`](crate::Document).
    #[error("{} changed outside the editor ({state:?})", path.display())]
    Conflict { path: PathBuf, state: DiskState },
    /// The comments file isn't valid JSON in our format. It is left alone.
    #[error("{} is not a readable comments file: {source}", path.display())]
    BadCommentsFile {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{} uses comments format {version}, which this version can't read", path.display())]
    UnsupportedCommentsVersion { path: PathBuf, version: u32 },
    #[error("no comment with id {0}")]
    UnknownComment(String),
    #[error(transparent)]
    Offset(#[from] OffsetError),
}

impl Error {
    pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.to_owned();
        move |source| Self::Io { path, source }
    }
}

/// Which unit an offset was counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Utf8,
    Utf16,
}

/// An offset or range that doesn't fit the text it was used with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OffsetError {
    #[error("{unit:?} offset {offset} is past the end of the text ({len})")]
    OutOfBounds {
        offset: usize,
        len: usize,
        unit: Unit,
    },
    #[error("{unit:?} offset {offset} is inside a character")]
    InsideCharacter { offset: usize, unit: Unit },
    #[error("range {start}..{end} runs backwards")]
    Backwards { start: usize, end: usize },
    #[error("a comment needs at least one character of text")]
    EmptyPassage,
}
