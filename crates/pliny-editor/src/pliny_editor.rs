#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

#[cfg(test)]
extern crate self as pliny_editor;

mod accessibility;
mod editor;
mod editor_element;
mod frame;
mod input;
mod layout;
mod piece;
#[cfg(test)]
mod tests;
mod tokens;

pub use editor::{Direction, Editor, Move, Passage, PassageLook, Problem, RunCommand, bind_keys};
pub use piece::Pictures;
pub use tokens::Tokens;
