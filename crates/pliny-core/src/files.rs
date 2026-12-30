use std::{error::Error, ffi::OsString, fmt, path::Path};

/// How `pliny-core` reaches files. The app supplies it, because each system controls access in its
/// own way.
///
/// Every call can take long, so none of them belong on the thread that draws the window.
///
/// Files in Pliny's app folder are named by their path in it, with `/` between folders. Only the
/// writer's own account can read them.
pub trait FileAccess: Send + Sync {
    fn read_draft(&self, draft: &Path) -> Result<Vec<u8>, FileError>;

    /// Puts `contents` in place of a draft that still holds exactly `expected`, and fails with
    /// `ChangedElsewhere` if it holds something else.
    ///
    /// Whatever goes wrong, even a crash, the draft holds all of the old contents or all of the
    /// new ones, and nothing else is left in its folder. The file keeps everything that isn't its
    /// contents, such as permissions and tags. If it can't keep its group, nobody gets more access
    /// than before. A link stays a link. This never creates a draft.
    fn replace_draft(
        &self,
        draft: &Path,
        expected: &[u8],
        contents: &[u8],
    ) -> Result<(), FileError>;

    /// Fails with `AlreadyExists` if there's anything at that path. A crash leaves the whole draft
    /// or nothing.
    fn create_draft(&self, draft: &Path, contents: &[u8]) -> Result<(), FileError>;

    /// Gives a draft or a folder another name in the folder that it's in. `name` is the whole new
    /// name and not a path. What's in a folder goes with it.
    ///
    /// This never replaces anything. If something else has the name, it fails with `AlreadyExists`
    /// and both stay as they are, also if the other one appears at the same moment. A name that
    /// the disk takes for the old one, such as the same in other capitals, belongs to the same
    /// file, which then gets the new spelling. A link gets the name itself, and what it leads to
    /// keeps its own. It fails with `Gone` if there's nothing at `from`, and with `Other` if `name`
    /// can't be a name.
    fn rename(&self, from: &Path, name: &str) -> Result<(), FileError>;

    /// Creates an empty folder with this name right inside `parent`. `name` is one name and not a
    /// path.
    ///
    /// It never creates `parent` or anything above it, and fails with `Gone` if `parent` isn't
    /// there. If anything has the name, also a file or a link, it fails with `AlreadyExists` and
    /// that stays as it is. It fails with `Other` if `name` can't be a name.
    fn create_folder(&self, parent: &Path, name: &str) -> Result<(), FileError>;

    /// Whether two paths lead to the same draft, also through a link or in another spelling that the
    /// disk takes for the same name. Neither has to be there, and then this says whether they would.
    /// If it can't tell, because a folder is gone or can't be read, only the same path is the same.
    ///
    /// Two hard links are two drafts, because `replace_draft` changes only the one it gets.
    fn is_same_draft(&self, one: &Path, other: &Path) -> bool;

    /// What's in a folder of drafts, but not in the folders inside it. Leaves out links, because
    /// they can lead anywhere, and what the system hides.
    ///
    /// The order is the one in which the system lists files by name. With more than `most`, it's any
    /// `most` of them.
    fn list_folder(&self, folder: &Path, most: usize) -> Result<Vec<FolderEntry>, FileError>;

    /// The names of the files in one folder of the app folder. There are none if it doesn't exist.
    fn app_files(&self, folder: &str) -> Result<Vec<String>, FileError>;

    fn read_app_file(&self, path: &str) -> Result<Vec<u8>, FileError>;

    /// Creates a file and the folders it's in, or fails with `AlreadyExists`. The contents have to
    /// be on the disk when this returns.
    fn create_app_file(&self, path: &str, contents: &[u8]) -> Result<(), FileError>;

    /// Does nothing if the file is already gone.
    fn remove_app_file(&self, path: &str) -> Result<(), FileError>;

    /// Whether a folder is in a git repository, or is one. Fails if a folder that could hold one
    /// can't be read.
    fn is_in_git_repository(&self, folder: &Path) -> Result<bool, FileError>;

    /// The names of the files in one folder of a project's own data, which is `.pliny` in the
    /// project's folder. There are none if it doesn't exist. Paths in it have `/` between folders.
    fn project_files(&self, project: &Path, folder: &str) -> Result<Vec<String>, FileError>;

    fn read_project_file(&self, project: &Path, path: &str) -> Result<Vec<u8>, FileError>;

    /// Creates a file and the folders it's in, or fails with `AlreadyExists`. The contents have to
    /// be on the disk when this returns.
    fn create_project_file(
        &self,
        project: &Path,
        path: &str,
        contents: &[u8],
    ) -> Result<(), FileError>;

    /// Does nothing if the file is already gone.
    fn remove_project_file(&self, project: &Path, path: &str) -> Result<(), FileError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderEntry {
    pub name: OsString,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    /// Without a version, reading the file would download it first.
    File(Option<FileVersion>),
}

/// Changes whenever the file does, so that nobody has to read it to find out. It says nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileVersion {
    pub id: u64,
    pub size: u64,
    /// In nanoseconds since 1970.
    pub changed: i128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileError {
    /// The file or its folder doesn't exist, or its disk isn't there.
    Gone,
    /// It can be read but not written: the file is locked or read-only, or its folder or disk is.
    ReadOnly,
    /// The writer's account can't read it.
    NoPermission,
    DiskFull,
    ChangedElsewhere,
    AlreadyExists,
    /// It isn't UTF-8.
    NotText,
    /// The system's own words for anything else.
    Other(String),
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Gone => "the file or its folder is gone",
            Self::ReadOnly => "the file, its folder or its disk is locked or read-only",
            Self::NoPermission => "your account can't read the file",
            Self::DiskFull => "the disk is full",
            Self::ChangedElsewhere => "another app changed the file",
            Self::AlreadyExists => "there's already a file with this name",
            Self::NotText => "the file isn't UTF-8 text",
            Self::Other(reason) => reason,
        })
    }
}

impl Error for FileError {}
