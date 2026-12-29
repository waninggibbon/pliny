#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

#[cfg(target_os = "macos")]
mod bars;
#[cfg(target_os = "macos")]
mod clipboard;
#[cfg(target_os = "macos")]
mod controls;
#[cfg(target_os = "macos")]
mod draft_window;
#[cfg(target_os = "macos")]
mod find_bar;
#[cfg(target_os = "macos")]
mod focus_mode;
#[cfg(target_os = "macos")]
mod launch;
#[cfg(target_os = "macos")]
mod link_field;
#[cfg(target_os = "macos")]
mod mac_files;
#[cfg(target_os = "macos")]
mod open_draft;
#[cfg(target_os = "macos")]
mod planets;
#[cfg(target_os = "macos")]
mod settings;
#[cfg(target_os = "macos")]
mod sidebar;
#[cfg(target_os = "macos")]
mod spelling;
#[cfg(target_os = "macos")]
mod substitutions;
#[cfg(target_os = "macos")]
mod tab_row;
#[cfg(test)]
mod tests;
#[cfg(target_os = "macos")]
mod text_field;
#[cfg(target_os = "macos")]
mod toolbar;
#[cfg(target_os = "macos")]
mod view_options;

#[cfg(target_os = "macos")]
pub use launch::{Folders, launch};
#[cfg(target_os = "macos")]
pub use mac_files::MacFiles;
