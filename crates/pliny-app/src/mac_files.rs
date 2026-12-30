use std::{
    collections::HashMap,
    ffi::{CString, OsStr, OsString},
    fs::{self, DirBuilder, FileTimes, Metadata, OpenOptions, Permissions},
    io::{self, Write as _},
    os::{
        darwin::fs::{FileTimesExt as _, MetadataExt as _},
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{
                DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
                chown,
            },
        },
    },
    path::{Path, PathBuf},
    ptr,
};

use objc2::{rc::autoreleasepool, sel};
use objc2_foundation::{
    NSArray, NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL,
};
use pliny_core::{EntryKind, FileAccess, FileError, FileVersion, FolderEntry};

/// What `libc` doesn't have from `sys/stat.h`: the contents of the file are only in the cloud.
const SF_DATALESS: u32 = 0x4000_0000;

/// Drafts anywhere on the Mac, and an app folder at a path that the app chooses.
#[derive(Clone, Debug)]
pub struct MacFiles {
    app_folder: PathBuf,
}

impl MacFiles {
    /// The folder doesn't have to exist yet.
    pub fn new(app_folder: PathBuf) -> Self {
        Self { app_folder }
    }
}

impl FileAccess for MacFiles {
    fn read_draft(&self, draft: &Path) -> Result<Vec<u8>, FileError> {
        fs::read(draft).map_err(reading)
    }

    fn replace_draft(
        &self,
        draft: &Path,
        expected: &[u8],
        contents: &[u8],
    ) -> Result<(), FileError> {
        // The swap would replace a link itself.
        let draft = fs::canonicalize(draft).map_err(reading)?;
        if fs::read(&draft).map_err(reading)? != expected {
            return Err(FileError::ChangedElsewhere);
        }
        // Replacing a file needs no permission to write it, so this has to ask.
        let is_writable = OpenOptions::new().write(true).open(&draft);
        is_writable.map_err(writing)?;

        let temporary = TemporaryFile::beside(&draft)?;
        copy_whole(&draft, &temporary.path).map_err(writing)?;
        let old = fs::metadata(&draft).map_err(reading)?;
        keep_group(&old, &temporary.path).map_err(writing)?;
        checkpoint();
        // Only a disk that can share contents between two files copies this date too.
        let times = FileTimes::new().set_created(old.created().map_err(reading)?);
        let mut options = OpenOptions::new();
        options.write(true).truncate(true);
        write(&temporary.path, &options, contents, times).map_err(writing)?;
        checkpoint();

        match rename(&temporary.path, &draft, libc::RENAME_SWAP) {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(libc::ENOTSUP) => {
                if fs::read(&draft).map_err(reading)? != expected {
                    return Err(FileError::ChangedElsewhere);
                }
                fs::rename(&temporary.path, &draft).map_err(writing)?;
                return Ok(());
            }
            Err(error) => return Err(writing(error)),
        }
        checkpoint();
        // The old file is the temporary one now, with anything that another app wrote since.
        if fs::read(&temporary.path).is_ok_and(|old| old == expected) {
            return Ok(());
        }
        if let Err(error) = rename(&temporary.path, &draft, libc::RENAME_SWAP) {
            let theirs = temporary.keep();
            let theirs = theirs.display();
            let message = format!("what another app wrote to it is now at {theirs} ({error})");
            return Err(FileError::Other(message));
        }
        Err(FileError::ChangedElsewhere)
    }

    fn create_draft(&self, draft: &Path, contents: &[u8]) -> Result<(), FileError> {
        let mut options = OpenOptions::new();
        create(draft, contents, options.write(true).create_new(true))
    }

    fn rename(&self, from: &Path, name: &str) -> Result<(), FileError> {
        check_name(name)?;
        let to = from.parent().ok_or(FileError::Gone)?.join(name);
        if to == from {
            return fs::symlink_metadata(from).map(|_| ()).map_err(reading);
        }
        checkpoint();
        match rename(from, &to, libc::RENAME_EXCL) {
            // The disk takes the new name for the old one, and so for a file that's there.
            Err(error) if error.raw_os_error() == Some(libc::EEXIST) && is_one_entry(from, &to) => {
                fs::rename(from, &to).map_err(writing)
            }
            Err(error) if error.raw_os_error() == Some(libc::ENOTSUP) => {
                if fs::symlink_metadata(&to).is_ok() && !is_one_entry(from, &to) {
                    return Err(FileError::AlreadyExists);
                }
                fs::rename(from, &to).map_err(writing)
            }
            result => result.map_err(writing),
        }
    }

    fn create_folder(&self, parent: &Path, name: &str) -> Result<(), FileError> {
        check_name(name)?;
        fs::create_dir(parent.join(name)).map_err(writing)
    }

    fn is_same_draft(&self, one: &Path, other: &Path) -> bool {
        if one == other {
            return true;
        }
        let (Ok(one), Ok(other)) = (real_path(one), real_path(other)) else {
            return false;
        };
        let is_there = |path: &Path| fs::symlink_metadata(path).is_ok();
        one == other
            || one.parent() == other.parent()
                && !is_there(&one)
                && !is_there(&other)
                && is_same_name(&one, &other)
    }

    fn list_folder(&self, folder: &Path, most: usize) -> Result<Vec<FolderEntry>, FileError> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(folder).map_err(reading)?.take(most) {
            let entry = entry.map_err(reading)?;
            // This doesn't follow links. A file can go away meanwhile.
            if let Ok(metadata) = entry.metadata()
                && let Some(kind) = kind_of(&metadata)
            {
                entries.push(FolderEntry {
                    name: entry.file_name(),
                    kind,
                });
            }
        }
        let places = places_by_name(entries.iter().map(|entry| entry.name.as_os_str()));
        entries.sort_by_cached_key(|entry| places.get(&entry.name).copied());
        Ok(entries)
    }

    fn app_files(&self, folder: &str) -> Result<Vec<String>, FileError> {
        file_names(&self.app_folder.join(folder))
    }

    fn read_app_file(&self, path: &str) -> Result<Vec<u8>, FileError> {
        fs::read(self.app_folder.join(path)).map_err(reading)
    }

    fn create_app_file(&self, path: &str, contents: &[u8]) -> Result<(), FileError> {
        create_with_folders(&self.app_folder.join(path), contents, 0o700, 0o600)
    }

    fn remove_app_file(&self, path: &str) -> Result<(), FileError> {
        remove_file(&self.app_folder.join(path))
    }

    fn is_in_git_repository(&self, folder: &Path) -> Result<bool, FileError> {
        for folder in folder.ancestors() {
            match fs::symlink_metadata(folder.join(".git")) {
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(reading(error)),
            }
        }
        Ok(false)
    }

    fn project_files(&self, project: &Path, folder: &str) -> Result<Vec<String>, FileError> {
        file_names(&project_data(project).join(folder))
    }

    fn read_project_file(&self, project: &Path, path: &str) -> Result<Vec<u8>, FileError> {
        fs::read(project_data(project).join(path)).map_err(reading)
    }

    fn create_project_file(
        &self,
        project: &Path,
        path: &str,
        contents: &[u8],
    ) -> Result<(), FileError> {
        // Whoever can read the drafts can read what Pliny keeps about them.
        create_with_folders(&project_data(project).join(path), contents, 0o777, 0o666)
    }

    fn remove_project_file(&self, project: &Path, path: &str) -> Result<(), FileError> {
        remove_file(&project_data(project).join(path))
    }
}

fn project_data(project: &Path) -> PathBuf {
    project.join(".pliny")
}

fn file_names(folder: &Path) -> Result<Vec<String>, FileError> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(reading(error)),
    };
    entries
        .filter_map(|entry| match entry {
            Ok(entry) => entry.file_name().into_string().ok().map(Ok),
            Err(error) => Some(Err(reading(error))),
        })
        .collect()
}

/// The modes are for the folders and the file, before the system's mask takes some away.
fn create_with_folders(
    path: &Path,
    contents: &[u8],
    folder_mode: u32,
    file_mode: u32,
) -> Result<(), FileError> {
    let mut folders = DirBuilder::new();
    folders.recursive(true).mode(folder_mode);
    let folder = path.parent().map_or(Ok(()), |it| folders.create(it));
    folder.map_err(writing)?;
    let mut options = OpenOptions::new();
    create(
        path,
        contents,
        options.write(true).create_new(true).mode(file_mode),
    )
}

fn remove_file(path: &Path) -> Result<(), FileError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(writing(error)),
        _ => Ok(()),
    }
}

/// Returns nothing for a link, for what isn't a file or folder, and for what Finder hides.
fn kind_of(metadata: &Metadata) -> Option<EntryKind> {
    let flags = metadata.st_flags();
    if flags & libc::UF_HIDDEN != 0 {
        None
    } else if metadata.is_dir() {
        Some(EntryKind::Folder)
    } else if metadata.is_file() {
        let seconds = i128::from(metadata.ctime());
        let version = FileVersion {
            id: metadata.ino(),
            size: metadata.size(),
            changed: seconds * 1_000_000_000 + i128::from(metadata.ctime_nsec()),
        };
        Some(EntryKind::File(
            (flags & SF_DATALESS == 0).then_some(version),
        ))
    } else {
        None
    }
}

/// Where each name comes in a list that's sorted as Finder does it.
fn places_by_name<'a>(names: impl Iterator<Item = &'a OsStr>) -> HashMap<OsString, usize> {
    let names: Vec<&OsStr> = names.collect();
    autoreleasepool(|_| {
        let by_text: HashMap<String, &OsStr> = names
            .iter()
            .map(|name| (name.to_string_lossy().into_owned(), *name))
            .collect();
        let texts: Vec<_> = by_text
            .keys()
            .map(|text| NSString::from_str(text))
            .collect();
        let texts = NSArray::from_retained_slice(&texts);
        // SAFETY: every object is a string, and this method compares two of them.
        let sorted = unsafe { texts.sortedArrayUsingSelector(sel!(localizedStandardCompare:)) };
        let sorted = sorted.iter().enumerate();
        let places = sorted.filter_map(|(place, text)| {
            let name = by_text.get(&text.to_string())?;
            Some((name.to_os_string(), place))
        });
        places.collect()
    })
}

/// The path without links in it, spelled as on the disk. The file itself doesn't have to be there,
/// and then its name stays as it is.
pub(crate) fn real_path(path: &Path) -> Result<PathBuf, FileError> {
    match fs::canonicalize(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let place = path.parent().zip(path.file_name());
            let (folder, name) = place.ok_or(FileError::Gone)?;
            Ok(fs::canonicalize(folder).map_err(reading)?.join(name))
        }
        path => path.map_err(reading),
    }
}

/// The path without links in the folders above it, or nothing if it leads to a link. A draft in
/// a folder has a path that starts like this, unless the folder is reached through that link.
pub(crate) fn unlinked(path: &Path) -> Result<Option<PathBuf>, FileError> {
    if fs::symlink_metadata(path).map_err(reading)?.is_symlink() {
        return Ok(None);
    }
    let (folder, name) = path.parent().zip(path.file_name()).ok_or(FileError::Gone)?;
    Ok(Some(fs::canonicalize(folder).map_err(reading)?.join(name)))
}

/// Whether a disk takes the names of two files for the same one, which depends on how it was
/// formatted. The files aren't there, so this asks with an empty one in a temporary folder.
fn is_same_name(one: &Path, other: &Path) -> bool {
    let (Some(one_name), Some(other_name)) = (one.file_name(), other.file_name()) else {
        return false;
    };
    TemporaryFile::beside(one).is_ok_and(|temporary| {
        fs::write(temporary.folder.join(one_name), "").is_ok()
            && fs::symlink_metadata(temporary.folder.join(other_name)).is_ok()
    })
}

/// Whether two paths in one folder are one name of a file in two spellings, which the disk takes
/// for the same. Two hard links to a file are two names, and each is spelled as it's asked for.
fn is_one_entry(one: &Path, other: &Path) -> bool {
    let (Ok(file), Ok(other_file)) = (fs::symlink_metadata(one), fs::symlink_metadata(other))
    else {
        return false;
    };
    if (file.dev(), file.ino()) != (other_file.dev(), other_file.ino()) {
        return false;
    }
    if file.is_dir() || file.nlink() == 1 {
        return true;
    }
    // This would follow a link, and say how the file that it leads to is spelled.
    if file.is_symlink() {
        return false;
    }
    let spelled = |path: &Path| Some(fs::canonicalize(path).ok()?.file_name()?.to_owned());
    spelled(one).is_some_and(|name| Some(name) == spelled(other))
}

/// Creates a file that has all of its contents from the first moment on.
fn create(path: &Path, contents: &[u8], options: &OpenOptions) -> Result<(), FileError> {
    let temporary = TemporaryFile::beside(path)?;
    write(&temporary.path, options, contents, FileTimes::new()).map_err(writing)?;
    checkpoint();
    match rename(&temporary.path, path, libc::RENAME_EXCL) {
        Err(error) if error.raw_os_error() == Some(libc::ENOTSUP) => {
            if fs::symlink_metadata(path).is_ok() {
                return Err(FileError::AlreadyExists);
            }
            fs::rename(&temporary.path, path).map_err(writing)
        }
        result => result.map_err(writing),
    }
}

/// Returns once the contents are on the disk and not only in memory, so that a rename can't get
/// there before them.
fn write(path: &Path, options: &OpenOptions, contents: &[u8], times: FileTimes) -> io::Result<()> {
    let mut file = options.open(path)?;
    checkpoint();
    file.write_all(contents)?;
    file.set_times(times)?;
    // Some network drives can't do what `sync_all` asks for, but can do this.
    file.sync_all().or_else(|_| {
        // SAFETY: the descriptor belongs to the open file.
        succeeded(unsafe { libc::fsync(file.as_raw_fd()) })
    })
}

/// A place for a file on the same disk as another one, but not in its folder. It goes away with
/// everything in it. After a crash, macOS clears it.
struct TemporaryFile {
    folder: PathBuf,
    path: PathBuf,
    is_kept: bool,
}

impl TemporaryFile {
    fn beside(path: &Path) -> Result<Self, FileError> {
        let parent = path.parent().ok_or(FileError::Gone)?;
        fs::metadata(parent).map_err(reading)?;
        let folder = autoreleasepool(|_| {
            let parent = NSURL::from_directory_path(parent).ok_or(FileError::Gone)?;
            let folder = NSFileManager::defaultManager()
                .URLForDirectory_inDomain_appropriateForURL_create_error(
                    NSSearchPathDirectory::ItemReplacementDirectory,
                    NSSearchPathDomainMask::UserDomainMask,
                    Some(&parent),
                    true,
                )
                .map_err(|error| FileError::Other(error.localizedDescription().to_string()))?;
            folder.to_file_path().ok_or(FileError::Gone)
        })?;
        Ok(Self {
            path: folder.join("draft"),
            folder,
            is_kept: false,
        })
    }

    fn keep(mut self) -> PathBuf {
        self.is_kept = true;
        self.path.clone()
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if self.is_kept {
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.folder) {
            eprintln!("Pliny couldn't remove {}: {error}", self.folder.display());
        }
    }
}

/// Copies a file with its permissions, extended attributes, access control list and flags.
fn copy_whole(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // Where the disk can share the contents between both files, `COPYFILE_CLONE` leaves out the
    // access control list.
    [libc::COPYFILE_CLONE, libc::COPYFILE_ACL]
        .into_iter()
        .try_for_each(|flags| {
            // SAFETY: both paths are C strings that outlive the call, and it accepts no state.
            succeeded(unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), ptr::null_mut(), flags) })
        })
}

/// Gives a copy the group of the old file, because a new file gets the one of its folder. Only an
/// administrator can give a file to a group they aren't in. Without that, members of either group
/// could end up with the access that was meant for the other or for everyone else, so both get only
/// what everybody had.
fn keep_group(old: &Metadata, copy: &Path) -> io::Result<()> {
    if fs::metadata(copy)?.gid() == old.gid() || chown(copy, None, Some(old.gid())).is_ok() {
        return Ok(());
    }
    let mode = old.mode();
    let shared = (mode >> 6) & (mode >> 3) & mode & 0o7;
    let mode = (mode & 0o700) | (shared << 3) | shared;
    fs::set_permissions(copy, Permissions::from_mode(mode))
}

fn check_name(name: &str) -> Result<(), FileError> {
    let is_name = !name.is_empty() && !name.contains(['/', '\0']) && name != "." && name != "..";
    if is_name {
        Ok(())
    } else {
        Err(FileError::Other(format!("“{name}” can't be a name")))
    }
}

fn rename(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    #[cfg(test)]
    if flags == libc::RENAME_SWAP && !tests::CAN_SWAP.get() {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both paths are C strings that outlive the call.
    succeeded(unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) })
}

fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn succeeded(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn reading(error: io::Error) -> FileError {
    match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => FileError::NoPermission,
        _ => writing(error),
    }
}

fn writing(error: io::Error) -> FileError {
    match error.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => FileError::Gone,
        Some(libc::EACCES | libc::EPERM | libc::EROFS) => FileError::ReadOnly,
        Some(libc::ENOSPC | libc::EDQUOT) => FileError::DiskFull,
        Some(libc::EEXIST) => FileError::AlreadyExists,
        _ => FileError::Other(error.to_string()),
    }
}

/// A place between two steps where a test can end the process.
#[cfg(not(test))]
fn checkpoint() {}

#[cfg(test)]
use tests::checkpoint;

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        env,
        os::unix::{fs::symlink, process::ExitStatusExt as _},
        process::{self, Command},
        thread,
        time::{Duration, Instant, SystemTime},
    };

    use pliny_core::{Draft, Event, FileSince, RECOVERY_INTERVAL, SAVE_PAUSE, find_recoverable};
    use pliny_doc::{Document, Position, Selection};
    use tempfile::TempDir;

    use super::*;

    const OLD: &[u8] = b"\xef\xbb\xbfOne\r\n";
    const NEW: &[u8] = b"\xef\xbb\xbfOne two\r\n";

    type Action = Box<dyn FnOnce()>;

    thread_local! {
        /// What happens at one of the next checkpoints.
        static NEXT: RefCell<Option<(usize, Action)>> = RefCell::default();
        /// Some disks can't swap two files.
        pub static CAN_SWAP: Cell<bool> = const { Cell::new(true) };
    }

    pub fn checkpoint() {
        let next = NEXT.with_borrow_mut(Option::take);
        match next {
            Some((0, action)) => action(),
            Some((count, action)) => at_checkpoint(count - 1, action),
            None => {}
        }
    }

    fn at_checkpoint(count: usize, action: impl FnOnce() + 'static) {
        NEXT.set(Some((count, Box::new(action))));
    }

    /// Fails if the action even starts to write.
    fn without_writing<T>(action: impl FnOnce() -> T) -> T {
        at_checkpoint(0, || panic!("it started to write"));
        let result = action();
        NEXT.set(None);
        result
    }

    struct Place {
        folder: TempDir,
        files: MacFiles,
        draft: PathBuf,
    }

    fn place() -> Place {
        place_in(TempDir::new().unwrap())
    }

    fn place_in(folder: TempDir) -> Place {
        fs::create_dir(folder.path().join("blog")).unwrap();
        let draft = folder.path().join("blog/post.md");
        fs::write(&draft, OLD).unwrap();
        Place {
            files: MacFiles::new(folder.path().join("app")),
            draft,
            folder,
        }
    }

    impl Place {
        /// The only file in the draft's folder is the draft.
        fn check(&self, contents: &[u8]) {
            assert_eq!(fs::read(&self.draft).unwrap(), contents);
            let folder = fs::read_dir(self.folder.path().join("blog")).unwrap();
            let names: Vec<_> = folder.map(|entry| entry.unwrap().file_name()).collect();
            assert_eq!(names, ["post.md"]);
        }
    }

    fn output(program: &str, arguments: &[&str], path: &Path) -> String {
        let output = Command::new(program).args(arguments).arg(path).output();
        let output = output.unwrap();
        assert!(
            output.status.success(),
            "{program} {arguments:?}: {output:?}"
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// Gives the draft some of everything that a save has to keep.
    fn decorate(draft: &Path) -> String {
        output("/usr/bin/chgrp", &["everyone"], draft);
        let created = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let file = OpenOptions::new().write(true).open(draft).unwrap();
        file.set_times(FileTimes::new().set_created(created))
            .unwrap();
        output("/bin/chmod", &["640"], draft);
        output("/bin/chmod", &["+a", "everyone allow read"], draft);
        output("/usr/bin/chflags", &["hidden"], draft);
        let tags = "com.apple.metadata:_kMDItemUserTags";
        output("/usr/bin/xattr", &["-w", tags, "(\"Red\\n6\")"], draft);
        output("/usr/bin/xattr", &["-w", "org.pliny.test", "one"], draft);
        let decorations = decorations(draft);
        for part in ["-rw-r-----", "1000000000", "hidden", "allow read", tags] {
            assert!(decorations.contains(part), "{decorations}");
        }
        decorations
    }

    fn decorations(draft: &Path) -> String {
        let stat = output("/usr/bin/stat", &["-f", "%Sp %Su %Sg %B %Sf"], draft);
        let list = output("/bin/ls", &["-le"], draft);
        let access = list.lines().skip(1).collect::<String>();
        stat + &access + &output("/usr/bin/xattr", &["-lx"], draft)
    }

    /// The names in the draft's folder, with a slash after folders and a star after files that would
    /// have to be downloaded.
    fn names(place: &Place) -> Vec<String> {
        let folder = place.draft.parent().unwrap();
        let entries = place.files.list_folder(folder, usize::MAX).unwrap();
        let names = entries.into_iter().map(|entry| {
            let ending = match entry.kind {
                EntryKind::Folder => "/",
                EntryKind::File(None) => "*",
                EntryKind::File(Some(_)) => "",
            };
            format!("{}{ending}", entry.name.to_str().unwrap())
        });
        names.collect()
    }

    #[test]
    fn a_folder_is_listed_in_finders_order() {
        let place = place();
        let folder = place.draft.parent().unwrap();
        for name in [
            "draft 10.md",
            "draft 9.md",
            "Draft 2.md",
            "émile.md",
            "zoo.md",
            "日本.md",
            "Zebra.md",
            "eve.md",
        ] {
            fs::write(folder.join(name), "").unwrap();
        }
        fs::create_dir(folder.join("notes")).unwrap();
        assert_eq!(
            names(&place),
            [
                "Draft 2.md",
                "draft 9.md",
                "draft 10.md",
                "émile.md",
                "eve.md",
                "notes/",
                "post.md",
                "Zebra.md",
                "zoo.md",
                "日本.md",
            ]
        );
        let some = place.files.list_folder(folder, 3).unwrap();
        assert_eq!(some.len(), 3);
        let gone = place.files.list_folder(&folder.join("gone"), 3);
        assert_eq!(gone, Err(FileError::Gone));
        fs::set_permissions(folder, Permissions::from_mode(0o000)).unwrap();
        let unreadable = place.files.list_folder(folder, 3);
        fs::set_permissions(folder, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(unreadable, Err(FileError::NoPermission));
    }

    #[test]
    fn links_and_hidden_files_are_not_listed() {
        let place = place();
        let folder = place.draft.parent().unwrap();
        symlink(folder, folder.join("circle")).unwrap();
        symlink("/", folder.join("out")).unwrap();
        symlink(&place.draft, folder.join("same.md")).unwrap();
        symlink("nowhere", folder.join("broken.md")).unwrap();
        fs::write(folder.join("hidden.md"), "").unwrap();
        output("chflags", &["hidden"], &folder.join("hidden.md"));
        assert_eq!(names(&place), ["post.md"]);
    }

    #[test]
    fn the_version_of_a_file_changes_with_it() {
        let place = place();
        let version = || {
            let folder = place.draft.parent().unwrap();
            place.files.list_folder(folder, usize::MAX).unwrap()
        };
        let before = version();
        assert_eq!(version(), before);
        place.files.replace_draft(&place.draft, OLD, NEW).unwrap();
        let after = version();
        assert_ne!(after, before);
        let old_time = fs::metadata(&place.draft).unwrap().modified().unwrap();
        fs::write(&place.draft, [b'x'; NEW.len()]).unwrap();
        let file = OpenOptions::new().write(true).open(&place.draft).unwrap();
        file.set_modified(old_time).unwrap();
        assert_ne!(version(), after, "the date and the size are the same");
    }

    #[test]
    fn a_save_changes_only_the_contents() {
        let place = place();
        let before = decorate(&place.draft);

        place.files.replace_draft(&place.draft, OLD, NEW).unwrap();

        assert_eq!(decorations(&place.draft), before);
        place.check(NEW);
    }

    #[test]
    fn a_group_that_cannot_be_kept_gives_nobody_more_access() {
        for (mode, expected) in [
            ("640", 0o600),
            ("604", 0o600),
            ("664", 0o644),
            ("777", 0o777),
        ] {
            // Files in this folder are in a group that only an administrator can give them.
            let place = place_in(TempDir::new_in("/private/tmp").unwrap());
            output("/bin/chmod", &[mode], &place.draft);
            let before = fs::metadata(&place.draft).unwrap();
            assert_eq!(before.gid(), 0);

            place.files.replace_draft(&place.draft, OLD, NEW).unwrap();

            place.check(NEW);
            let after = fs::metadata(&place.draft).unwrap();
            assert_ne!(after.gid(), before.gid());
            assert_eq!(after.mode() & 0o777, expected, "{mode}");
        }
    }

    #[test]
    fn a_temporary_file_goes_away() {
        let place = place();
        let temporary = TemporaryFile::beside(&place.draft).unwrap();
        let folder = temporary.folder.clone();
        fs::write(&temporary.path, NEW).unwrap();
        drop(temporary);
        assert!(!folder.exists());
    }

    #[test]
    fn a_save_through_a_link_keeps_the_link() {
        let place = place();
        let folder = place.folder.path();
        symlink("blog/post.md", folder.join("one.md")).unwrap();
        symlink(folder.join("one.md"), folder.join("two.md")).unwrap();

        let link = folder.join("two.md");
        place.files.replace_draft(&link, OLD, NEW).unwrap();

        assert_eq!(fs::read_link(&link).unwrap(), folder.join("one.md"));
        let first = fs::read_link(folder.join("one.md")).unwrap();
        assert_eq!(first, Path::new("blog/post.md"));
        place.check(NEW);
    }

    #[test]
    fn a_draft_that_cannot_be_written_stays_as_it_is() {
        for (program, lock, unlock) in [
            ("/bin/chmod", "444", "644"),
            ("/usr/bin/chflags", "uchg", "nouchg"),
        ] {
            let place = place();
            output(program, &[lock], &place.draft);
            let before = fs::metadata(&place.draft).unwrap().modified().unwrap();

            let save = || place.files.replace_draft(&place.draft, OLD, NEW);
            let result = without_writing(save);

            assert_eq!(result, Err(FileError::ReadOnly), "{program} {lock}");
            place.check(OLD);
            let after = fs::metadata(&place.draft).unwrap().modified().unwrap();
            assert_eq!(after, before);
            output(program, &[unlock], &place.draft);
            place.files.replace_draft(&place.draft, OLD, NEW).unwrap();
            place.check(NEW);
        }
    }

    #[test]
    fn a_read_only_folder_is_told_apart() {
        let place = place();
        let folder = place.draft.parent().unwrap();
        output("/bin/chmod", &["555"], folder);

        let replaced = place.files.replace_draft(&place.draft, OLD, NEW);
        let created = place.files.create_draft(&folder.join("new.md"), NEW);

        output("/bin/chmod", &["755"], folder);
        assert_eq!(replaced, Err(FileError::ReadOnly));
        assert_eq!(created, Err(FileError::ReadOnly));
        place.check(OLD);
    }

    #[test]
    fn errors_say_what_is_wrong() {
        let place = place();
        let files = &place.files;
        let missing = place.folder.path().join("gone/post.md");
        assert_eq!(files.read_draft(&missing), Err(FileError::Gone));
        let replaced = files.replace_draft(&missing, OLD, NEW);
        assert_eq!(replaced, Err(FileError::Gone));
        assert_eq!(files.create_draft(&missing, NEW), Err(FileError::Gone));

        let changed = without_writing(|| files.replace_draft(&place.draft, NEW, OLD));
        assert_eq!(changed, Err(FileError::ChangedElsewhere));
        let exists = files.create_draft(&place.draft, NEW);
        assert_eq!(exists, Err(FileError::AlreadyExists));
        output("/bin/chmod", &["200"], &place.draft);
        let unreadable = files.read_draft(&place.draft);
        assert_eq!(unreadable, Err(FileError::NoPermission));
        output("/bin/chmod", &["644"], &place.draft);
        place.check(OLD);
    }

    #[test]
    fn a_change_right_before_the_swap_stays() {
        let place = place();
        for (count, can_swap) in (0..3).flat_map(|count| [(count, true), (count, false)]) {
            CAN_SWAP.set(can_swap);
            let draft = place.draft.clone();
            at_checkpoint(count, move || fs::write(draft, "theirs").unwrap());

            let result = place.files.replace_draft(&place.draft, OLD, NEW);

            let case = (count, can_swap);
            assert_eq!(result, Err(FileError::ChangedElsewhere), "{case:?}");
            place.check(b"theirs");
            fs::write(&place.draft, OLD).unwrap();
        }
    }

    #[test]
    fn a_disk_that_cannot_swap_saves_too() {
        let place = place();
        let before = decorate(&place.draft);
        CAN_SWAP.set(false);

        place.files.replace_draft(&place.draft, OLD, NEW).unwrap();

        assert_eq!(decorations(&place.draft), before);
        place.check(NEW);
    }

    #[test]
    fn a_change_that_cannot_be_put_back_is_still_somewhere() {
        let place = place();
        let draft = place.draft.clone();
        let folder = draft.parent().unwrap().to_owned();
        let lock = |mode, folder: &Path| output("/bin/chmod", &[mode], folder);
        at_checkpoint(2, {
            let folder = folder.clone();
            move || {
                fs::write(draft, "theirs").unwrap();
                at_checkpoint(0, move || drop(lock("555", &folder)));
            }
        });

        let result = place.files.replace_draft(&place.draft, OLD, NEW);

        lock("755", &folder);
        let Err(FileError::Other(message)) = result else {
            panic!("{result:?}");
        };
        let folder = message.split_once("now at ").unwrap().1;
        let folder = Path::new(folder.split_once("/draft (").unwrap().0);
        let path = folder.join("draft");
        assert_eq!(fs::read(path).unwrap(), b"theirs");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_draft_created_in_the_meantime_stays() {
        let place = place();
        fs::remove_file(&place.draft).unwrap();
        let draft = place.draft.clone();
        at_checkpoint(1, move || fs::write(draft, "theirs").unwrap());

        let result = place.files.create_draft(&place.draft, NEW);

        assert_eq!(result, Err(FileError::AlreadyExists));
        place.check(b"theirs");
    }

    #[test]
    fn a_draft_is_the_same_under_every_name_of_its_file() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        fs::create_dir(blog.join("drafts")).unwrap();
        for name in ["one.md", "caf\u{e9}.md", "drafts/one.md", "other.md"] {
            fs::write(blog.join(name), OLD).unwrap();
        }
        symlink("one.md", blog.join("link.md")).unwrap();
        fs::hard_link(blog.join("one.md"), blog.join("hard.md")).unwrap();
        let is_same = |one: &str, other: &str| {
            let (one, other) = (blog.join(one), blog.join(other));
            let is_same = place.files.is_same_draft(&one, &other);
            assert_eq!(place.files.is_same_draft(&other, &one), is_same);
            is_same
        };
        let is_insensitive = fs::metadata(blog.join("ONE.md")).is_ok();
        let check = || {
            assert!(is_same("one.md", "drafts/../one.md"));
            assert_eq!(is_same("one.md", "One.md"), is_insensitive);
            assert!(is_same("caf\u{e9}.md", "cafe\u{301}.md"));
            assert!(!is_same("one.md", "drafts/one.md"));
            assert!(!is_same("one.md", "other.md"));
        };
        check();
        assert!(is_same("one.md", "link.md"));
        assert!(!is_same("one.md", "hard.md"));
        fs::rename(blog.join("one.md"), blog.join("One.md")).unwrap();
        assert_eq!(is_same("one.md", "One.md"), is_insensitive);

        for name in ["One.md", "caf\u{e9}.md", "drafts/one.md"] {
            fs::remove_file(blog.join(name)).unwrap();
        }
        check();
        assert!(is_same("gone/one.md", "gone/one.md"));
        assert!(!is_same("gone/one.md", "gone/other.md"));
        assert!(!is_same("gone/one.md", "one.md"));
    }

    /// Every name in the draft's folder as the disk spells it, with what a link leads to.
    fn entries(place: &Place) -> Vec<String> {
        let folder = fs::read_dir(place.draft.parent().unwrap()).unwrap();
        let entries = folder.map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            match fs::read_link(entry.path()) {
                Ok(target) => format!("{name} -> {}", target.display()),
                Err(_) if entry.path().is_dir() => format!("{name}/"),
                Err(_) => name,
            }
        });
        let mut entries: Vec<String> = entries.collect();
        entries.sort();
        entries
    }

    #[test]
    fn a_draft_gets_another_name_and_nothing_else_changes() {
        let place = place();
        let before = decorate(&place.draft);

        place.files.rename(&place.draft, "notes 日本.md").unwrap();

        assert_eq!(entries(&place), ["notes 日本.md"]);
        let renamed = place.draft.with_file_name("notes 日本.md");
        assert_eq!(decorations(&renamed), before);
        assert_eq!(fs::read(&renamed).unwrap(), OLD);
        place.files.rename(&renamed, "notes 日本.md").unwrap();
        assert_eq!(entries(&place), ["notes 日本.md"]);
    }

    #[test]
    fn a_name_that_is_taken_stays_with_what_has_it() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        fs::write(blog.join("file.md"), NEW).unwrap();
        fs::create_dir(blog.join("empty")).unwrap();
        fs::create_dir(blog.join("full")).unwrap();
        fs::write(blog.join("full/inside.md"), NEW).unwrap();
        symlink("nowhere", blog.join("broken.md")).unwrap();
        fs::hard_link(&place.draft, blog.join("hard.md")).unwrap();
        let before = entries(&place);
        for from in ["post.md", "full"] {
            for name in [
                "file.md",
                "empty",
                "full",
                "broken.md",
                "hard.md",
                "post.md",
            ] {
                if from != name {
                    let renamed = place.files.rename(&blog.join(from), name);
                    assert_eq!(renamed, Err(FileError::AlreadyExists), "{from} to {name}");
                }
            }
        }
        assert_eq!(entries(&place), before);
        assert_eq!(fs::read(&place.draft).unwrap(), OLD);
        assert_eq!(fs::read(blog.join("file.md")).unwrap(), NEW);
        assert_eq!(fs::read(blog.join("full/inside.md")).unwrap(), NEW);
    }

    #[test]
    fn a_file_that_takes_the_name_at_the_same_moment_keeps_it() {
        let place = place();
        let other = place.draft.with_file_name("notes.md");
        at_checkpoint(0, {
            let other = other.clone();
            move || fs::write(other, "theirs").unwrap()
        });

        let renamed = place.files.rename(&place.draft, "notes.md");

        assert_eq!(renamed, Err(FileError::AlreadyExists));
        assert_eq!(fs::read(other).unwrap(), b"theirs");
        assert_eq!(fs::read(&place.draft).unwrap(), OLD);
    }

    #[test]
    fn a_name_in_other_capitals_is_a_new_spelling_of_the_same_file() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        fs::create_dir(blog.join("old")).unwrap();
        fs::write(blog.join("old/inside.md"), NEW).unwrap();
        fs::write(blog.join("cafe\u{301}.md"), NEW).unwrap();
        let is_insensitive = fs::metadata(blog.join("POST.md")).is_ok();

        place.files.rename(&place.draft, "Post.md").unwrap();
        place.files.rename(&blog.join("old"), "Old").unwrap();
        let accent = place
            .files
            .rename(&blog.join("cafe\u{301}.md"), "caf\u{e9}.md");

        assert_eq!(accent, Ok(()));
        assert_eq!(entries(&place), ["Old/", "Post.md", "caf\u{e9}.md"]);
        assert_eq!(fs::read(blog.join("Post.md")).unwrap(), OLD);
        assert_eq!(fs::read(blog.join("Old/inside.md")).unwrap(), NEW);

        fs::hard_link(blog.join("Post.md"), blog.join("hard.md")).unwrap();
        place
            .files
            .rename(&blog.join("Post.md"), "POST.md")
            .unwrap();
        let capitals = place.files.rename(&blog.join("hard.md"), "Hard.md");
        assert_eq!(capitals, Ok(()));
        let taken = place.files.rename(&blog.join("Hard.md"), "post.md");
        if is_insensitive {
            assert_eq!(taken, Err(FileError::AlreadyExists));
        }
        assert!(entries(&place).contains(&"POST.md".to_string()));
    }

    #[test]
    fn a_folder_gets_another_name_with_everything_in_it() {
        let place = place();
        let folder = place.folder.path();
        fs::create_dir_all(folder.join("blog/2019/deep")).unwrap();
        fs::write(folder.join("blog/2019/deep/a.md"), NEW).unwrap();
        fs::create_dir(folder.join("blog/.pliny")).unwrap();
        fs::write(folder.join("blog/.pliny/kept"), NEW).unwrap();

        place.files.rename(&folder.join("blog"), "posts").unwrap();

        assert!(!folder.join("blog").exists());
        assert_eq!(fs::read(folder.join("posts/post.md")).unwrap(), OLD);
        assert_eq!(fs::read(folder.join("posts/2019/deep/a.md")).unwrap(), NEW);
        assert_eq!(fs::read(folder.join("posts/.pliny/kept")).unwrap(), NEW);
    }

    #[test]
    fn a_link_gets_another_name_and_leads_where_it_did() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        fs::create_dir(blog.join("old")).unwrap();
        symlink("post.md", blog.join("link.md")).unwrap();
        symlink("old", blog.join("folder")).unwrap();
        symlink("nowhere", blog.join("broken.md")).unwrap();

        place
            .files
            .rename(&blog.join("link.md"), "other.md")
            .unwrap();
        place.files.rename(&blog.join("folder"), "other").unwrap();
        place
            .files
            .rename(&blog.join("broken.md"), "still.md")
            .unwrap();

        assert_eq!(
            entries(&place),
            [
                "old/",
                "other -> old",
                "other.md -> post.md",
                "post.md",
                "still.md -> nowhere"
            ]
        );
        assert_eq!(fs::read(blog.join("other.md")).unwrap(), OLD);
    }

    #[test]
    fn a_rename_says_what_is_wrong() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        let rename = |from: &str, name: &str| place.files.rename(&blog.join(from), name);
        assert_eq!(rename("gone.md", "new.md"), Err(FileError::Gone));
        assert_eq!(rename("gone.md", "gone.md"), Err(FileError::Gone));
        assert_eq!(rename("gone/post.md", "new.md"), Err(FileError::Gone));
        for name in ["", ".", "..", "a/b", "/", "a\0b"] {
            let renamed = rename("post.md", name);
            assert!(matches!(renamed, Err(FileError::Other(_))), "{name:?}");
        }
        let long = "x".repeat(300);
        assert!(matches!(rename("post.md", &long), Err(FileError::Other(_))));
        output("/bin/chmod", &["555"], blog);
        let locked = rename("post.md", "new.md");
        output("/bin/chmod", &["755"], blog);
        assert_eq!(locked, Err(FileError::ReadOnly));
        place.check(OLD);
    }

    #[test]
    fn a_folder_is_created_empty_inside_another() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        place.files.create_folder(blog, "2026").unwrap();
        place
            .files
            .create_folder(&blog.join("2026"), "Talks 👍🏽")
            .unwrap();

        assert_eq!(entries(&place), ["2026/", "post.md"]);
        let inside = fs::read_dir(blog.join("2026")).unwrap();
        let inside: Vec<_> = inside.map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(inside, ["Talks 👍🏽"]);
        assert_eq!(fs::read_dir(blog.join("2026/Talks 👍🏽")).unwrap().count(), 0);
        let mode = output("/usr/bin/stat", &["-f", "%Lp"], &blog.join("2026"));
        let beside = output("/usr/bin/stat", &["-f", "%Lp"], blog);
        assert_eq!(mode, beside);
    }

    #[test]
    fn a_folder_never_takes_a_name_that_something_has() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        fs::create_dir(blog.join("old")).unwrap();
        fs::write(blog.join("old/inside.md"), NEW).unwrap();
        symlink("nowhere", blog.join("broken")).unwrap();
        let before = entries(&place);

        for name in ["post.md", "old", "broken"] {
            let created = place.files.create_folder(blog, name);
            assert_eq!(created, Err(FileError::AlreadyExists), "{name}");
        }

        assert_eq!(entries(&place), before);
        assert_eq!(fs::read(blog.join("old/inside.md")).unwrap(), NEW);
        assert_eq!(fs::read(&place.draft).unwrap(), OLD);
    }

    #[test]
    fn a_folder_that_cannot_be_created_says_what_is_wrong() {
        let place = place();
        let blog = place.draft.parent().unwrap();
        let create = |parent: &str, name: &str| place.files.create_folder(&blog.join(parent), name);
        assert_eq!(create("gone", "new"), Err(FileError::Gone));
        assert!(!blog.join("gone").exists(), "it creates no folder above");
        assert_eq!(create("gone/deeper", "new"), Err(FileError::Gone));
        assert_eq!(create("post.md", "new"), Err(FileError::Gone));
        for name in ["", ".", "..", "a/b", "/", "a\0b"] {
            let created = create("", name);
            assert!(matches!(created, Err(FileError::Other(_))), "{name:?}");
        }
        let long = "x".repeat(300);
        assert!(matches!(create("", &long), Err(FileError::Other(_))));
        output("/bin/chmod", &["555"], blog);
        let locked = create("", "new");
        output("/bin/chmod", &["755"], blog);
        assert_eq!(locked, Err(FileError::ReadOnly));
        assert_eq!(entries(&place), ["post.md"]);
        place.check(OLD);
    }

    #[test]
    fn only_the_writer_can_read_the_app_folder() {
        let place = place();
        let app = place.folder.path().join("app");
        assert_eq!(place.files.app_files("copies/post"), Ok(vec![]));

        let create = |contents| place.files.create_app_file("copies/post/1.md", contents);
        create(OLD).unwrap();

        assert_eq!(create(NEW), Err(FileError::AlreadyExists));
        assert_eq!(place.files.read_app_file("copies/post/1.md").unwrap(), OLD);
        let files = place.files.app_files("copies/post");
        assert_eq!(files, Ok(vec!["1.md".into()]));
        let mode = |path: &str| output("/usr/bin/stat", &["-f", "%Lp"], &app.join(path));
        assert_eq!(mode("copies/post/1.md"), "600\n");
        assert_eq!(
            mode("copies/post") + &mode("copies") + &mode(""),
            "700\n".repeat(3)
        );
        for _ in 0..2 {
            place.files.remove_app_file("copies/post/1.md").unwrap();
        }
        assert_eq!(place.files.app_files("copies/post"), Ok(vec![]));
    }

    #[test]
    fn project_data_is_in_the_project() {
        let place = place();
        let blog = place.folder.path().join("blog");
        assert_eq!(place.files.project_files(&blog, "settings"), Ok(vec![]));

        let create = |contents| {
            let path = "settings/1.settings";
            place.files.create_project_file(&blog, path, contents)
        };
        create(OLD).unwrap();

        assert_eq!(create(NEW), Err(FileError::AlreadyExists));
        let read = place.files.read_project_file(&blog, "settings/1.settings");
        assert_eq!(read.unwrap(), OLD);
        let files = place.files.project_files(&blog, "settings");
        assert_eq!(files, Ok(vec!["1.settings".into()]));
        assert!(blog.join(".pliny/settings/1.settings").exists());
        for _ in 0..2 {
            let removed = place
                .files
                .remove_project_file(&blog, "settings/1.settings");
            removed.unwrap();
        }
        assert_eq!(place.files.project_files(&blog, "settings"), Ok(vec![]));
    }

    #[test]
    fn a_folder_in_a_git_repository_is_told_apart() {
        let place = place();
        let blog = place.folder.path().join("blog");
        let drafts = blog.join("drafts");
        fs::create_dir(&drafts).unwrap();
        let is_in = |folder: &Path| place.files.is_in_git_repository(folder);
        assert_eq!(is_in(&drafts), Ok(false));
        fs::create_dir(blog.join(".git")).unwrap();
        assert_eq!(is_in(&blog), Ok(true));
        assert_eq!(is_in(&drafts), Ok(true));
        fs::remove_dir(blog.join(".git")).unwrap();
        fs::write(drafts.join(".git"), "gitdir: ../../elsewhere").unwrap();
        assert_eq!(is_in(&drafts), Ok(true));
        assert_eq!(is_in(&blog), Ok(false));
        fs::write(blog.join("file"), "").unwrap();
        let in_file = blog.join("file/inside");
        assert!(is_in(&in_file).is_err(), "a file isn't a folder");
    }

    /// Does all work that's due by then, and returns the last event.
    fn work(place: &Place, draft: &mut Draft, document: &Document, now: Instant) -> Option<Event> {
        let mut event = None;
        while let Some(work) = draft.next_work(now, document) {
            event = draft.finish(work.run(&place.files), now, document);
        }
        event
    }

    fn append(document: &mut Document, text: &str) {
        let whole = document.file_text(0).unwrap() + text;
        let start = Selection::cursor(Position {
            section: 0,
            offset: 0,
        });
        document.reload(0, &whole, start).unwrap();
    }

    #[test]
    fn a_draft_is_saved_and_recovered_on_a_real_disk() {
        let place = place();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        let file = OpenOptions::new().write(true).open(&place.draft).unwrap();
        file.set_times(FileTimes::new().set_modified(old)).unwrap();
        let open = |id| Draft::open(id, place.draft.clone(), &place.files).unwrap();
        let start = Instant::now();

        let mut opened = open(1);
        let mut document = Document::new([&*opened.text]);
        opened.draft.close();
        let event = work(&place, &mut opened.draft, &document, start);
        assert_eq!(event, Some(Event::Closed));
        let modified = fs::metadata(&place.draft).unwrap().modified().unwrap();
        assert_eq!(modified, old);
        place.check(OLD);

        let mut draft = open(2).draft;
        append(&mut document, "two");
        draft.changed(start);
        work(&place, &mut draft, &document, start + SAVE_PAUSE);
        let saved = document.file_text(0).unwrap();
        place.check(saved.as_bytes());
        assert_eq!(place.files.app_files("recovery"), Ok(vec![]));

        append(&mut document, " three");
        let mut now = start + SAVE_PAUSE;
        draft.changed(now);
        now += RECOVERY_INTERVAL;
        draft.changed(now);
        work(&place, &mut draft, &document, now);
        drop(draft);
        place.check(saved.as_bytes());

        let found = find_recoverable(&place.files);
        assert_eq!(found.problem, None);
        assert_eq!(found.drafts.len(), 1);
        let recovered = &open(3).recovered[0];
        assert_eq!(*recovered.text, document.file_text(0).unwrap());
        assert_eq!(recovered.file, FileSince::Unchanged);
    }

    const DRAFT: &str = "PLINY_TEST_DRAFT";
    const CHECKPOINT: &str = "PLINY_TEST_CHECKPOINT";

    /// `a_crash_leaves_a_whole_draft_and_nothing_else` runs this in a process of its own.
    #[test]
    #[ignore = "it ends the process"]
    fn save_and_die() {
        let draft = PathBuf::from(env::var_os(DRAFT).unwrap());
        let checkpoint = env::var(CHECKPOINT).unwrap().parse().unwrap();
        at_checkpoint(checkpoint, || {
            // SAFETY: it only ends this process.
            unsafe { libc::kill(process::id().cast_signed(), libc::SIGKILL) };
            // The process can go on for a moment before it ends.
            loop {
                thread::park();
            }
        });
        let files = MacFiles::new(draft.with_file_name("app"));
        if draft.exists() {
            files.replace_draft(&draft, OLD, NEW).unwrap();
        } else {
            files.create_draft(&draft, NEW).unwrap();
        }
    }

    /// Returns whether it got to the checkpoint.
    fn die(place: &Place, checkpoint: usize) -> bool {
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", "mac_files::tests::save_and_die", "--ignored"])
            .env(DRAFT, &place.draft)
            .env(CHECKPOINT, checkpoint.to_string())
            .env("TMPDIR", place.folder.path())
            .output()
            .unwrap()
            .status;
        assert!(status.success() || status.signal() == Some(libc::SIGKILL));
        !status.success()
    }

    #[test]
    fn a_crash_leaves_a_whole_draft_and_nothing_else() {
        let place = place();
        let before = decorate(&place.draft);
        let mut contents = Vec::new();
        while die(&place, contents.len()) {
            assert_eq!(decorations(&place.draft), before);
            contents.push(fs::read(&place.draft).unwrap());
            place.check(contents.last().unwrap());
            fs::write(&place.draft, OLD).unwrap();
        }
        assert_eq!(contents, [OLD, OLD, OLD, NEW]);
        place.check(NEW);

        for checkpoint in 0..2 {
            fs::remove_file(&place.draft).unwrap();
            assert!(die(&place, checkpoint));
            assert!(!place.draft.exists());
            fs::write(&place.draft, OLD).unwrap();
            place.check(OLD);
        }
    }
}
