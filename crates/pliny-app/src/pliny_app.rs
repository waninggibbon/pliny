#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

#[cfg(target_os = "macos")]
mod mac_files;

#[cfg(target_os = "macos")]
pub use mac_files::MacFiles;
