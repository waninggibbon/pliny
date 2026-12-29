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
mod folder;
mod last_tabs;
mod numbered;
mod recovery;
mod rename;
mod settings;
#[cfg(test)]
mod tests;

pub use draft::{
    Asked, Draft, Event, Finished, Opened, Problem, RECOVERY_INTERVAL, SAVE_PAUSE, Theirs, Work,
};
pub use files::{EntryKind, FileAccess, FileError, FileVersion, FolderEntry};
pub use folder::{DraftGroup, DraftList, ListedDraft, MARKDOWN_ENDINGS, count_words, list_drafts};
pub use last_tabs::{DraftPlace, LastTab, LastTabs, find_last_tabs};
pub use numbered::SavedFileProblem;
pub use recovery::{FileSince, Recoverable, Recovered, find_recoverable, moved_path};
pub use rename::{NameProblem, Renamed, name_to_edit, new_name, rename};
pub use settings::{
    FoundSettings, ProjectSettings, Settings, WindowPlace, find_project_settings, find_settings,
};
