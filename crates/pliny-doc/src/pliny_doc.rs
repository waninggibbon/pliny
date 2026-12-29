#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

mod arrangement;
mod block_list;
mod blocks;
mod command;
mod copying;
mod document;
mod find;
mod formatting;
mod from_html;
mod inline;
mod markdown;
mod outline;
mod parsed;
mod pasting;
mod substitutions;
mod symbols;
mod view;
mod words;

pub use block_list::{BlockList, Blocks};
pub use command::{
    BlockFormat, Command, CommandError, FormatState, Insertion, Outcome, ParagraphStyle,
    SelectedStyle, Viewpoint, choose_style, pastes_plain_text, replace_parts, text_after_on_line,
    toggle_done,
};
pub use document::{Change, Document, Edit, EditError, Mark, Origin, Position, Selection};
pub use find::{Found, Search};
pub use from_html::{Fallback, FromHtml, PastedHtml, paste_from_html, read_pasted_html};
pub use markdown::{
    Alignment, BlockKind, Container, ContainerKind, Format, Formats, Link, RunKind,
};
pub use outline::{Outline, Part};
pub use substitutions::{Quotes, Substitutions, TextReplacement};
pub use view::{Run, ScreenPosition, View, ViewBlock, ViewMode};
pub use words::{Prose, Words};
