#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

mod command;
mod document;

pub use command::{Command, CommandError};
pub use document::{Change, Document, Edit, EditError, Origin, Position, Selection};
