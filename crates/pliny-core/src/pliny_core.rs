#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

mod copies;
mod draft;
mod files;
mod recovery;
#[cfg(test)]
mod tests;

pub use draft::{
    Asked, Draft, Event, Finished, Opened, Problem, RECOVERY_INTERVAL, SAVE_PAUSE, Theirs, Work,
};
pub use files::{FileAccess, FileError};
pub use recovery::{FileSince, Recoverable, Recovered, find_recoverable};
