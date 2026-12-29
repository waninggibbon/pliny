#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

mod draft_text;
mod joined;
#[cfg(test)]
mod tests;
mod types;

pub use draft_text::DraftText;
pub use types::{
    Alignment, BlockChange, BlockKind, Command, Container, ContainerKind, Count, DraftError,
    Format, FormatState, Formats, Link, Outcome, Page, ParagraphStyle, RunKind, SelectedStyle,
    StyledBlock, StyledRun, TextChange, TextRange, TextSelection, Update, ViewMode,
};

uniffi::setup_scaffolding!();

uniffi::custom_newtype!(
    /// A number of UTF-16 units, blocks, rows or columns.
    Count,
    i64
);
