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
#[cfg(target_os = "macos")]
mod mac_fonts;
mod moving;
mod piece;
#[cfg(test)]
mod tests;
mod tokens;

pub use editor::{
    Copy, Cut, Editor, EditorEvent, EditorPlace, KEY_CONTEXT, Passage, PassageLook, Paste,
    PasteAndMatchStyle, Problem, Reach, RunCommand, SelectAll, SwitchView, bind_keys,
};
#[cfg(target_os = "macos")]
pub use mac_fonts::register_font;
pub use moving::{DeleteTo, Direction, Move, ScrollTo};
pub use piece::Pictures;
pub use tokens::Tokens;
