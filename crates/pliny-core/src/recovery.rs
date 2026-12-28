use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    FileAccess, FileError,
    copies::{self, Owner, Reason},
};

const FOLDER: &str = "recovery";
const EXTENSION: &str = ".recovery";
const FIRST_LINE: &str = "pliny recovery 1";
const NONE: &str = "none";

/// Text that isn't in its draft's file, found after a crash.
#[derive(Clone, Debug)]
pub struct Recovered {
    /// The file the draft had. A new draft that was never saved has none.
    pub path: Option<PathBuf>,
    pub text: Arc<str>,
    pub file: FileSince,
    pub(crate) id: u64,
    /// Oldest first.
    pub(crate) files: Vec<String>,
}

/// What happened to a draft's file since its text was put away for recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileSince {
    /// The recovered text is newer than the file.
    Unchanged,
    /// The file has other text now, which can be newer than what's recovered.
    Changed,
    Gone,
    /// It never had one.
    NoFile,
    /// It's there, but Pliny can't read it.
    Unreadable(FileError),
}

#[derive(Clone, Debug, Default)]
pub struct Recoverable {
    /// The newest draft first.
    pub drafts: Vec<Recovered>,
    /// Why some of the recovery copies can't be read, if that happened.
    pub problem: Option<FileError>,
}

/// Everything that can be recovered. Call it at launch, before any draft is open, because the text
/// of an open draft would show up here too.
///
/// Open one that still has its file with `Draft::open`, which finds the same text again. If it has
/// none or that fails, make a draft with `Draft::from_recovered`. Whatever the app does nothing
/// about is still here the next time.
pub fn find_recoverable(files: &dyn FileAccess) -> Recoverable {
    find(files, |_| true, |path| files.read_draft(path))
}

/// The same for one draft with these contents.
pub(crate) fn find_for(files: &dyn FileAccess, draft: &Path, contents: &[u8]) -> Recoverable {
    find(files, |path| path == Some(draft), |_| Ok(contents.to_vec()))
}

fn find(
    files: &dyn FileAccess,
    is_wanted: impl Fn(Option<&Path>) -> bool,
    read: impl Fn(&Path) -> Result<Vec<u8>, FileError>,
) -> Recoverable {
    let mut recoverable = Recoverable::default();
    let names = match files.app_files(FOLDER) {
        Ok(names) => names,
        Err(error) => {
            recoverable.problem = Some(error);
            return recoverable;
        }
    };
    let mut numbers = BTreeMap::<u64, Vec<u64>>::new();
    for (id, number) in names.iter().filter_map(|name| parse_name(name)) {
        numbers.entry(id).or_default().push(number);
    }
    for (id, mut numbers) in numbers.into_iter().rev() {
        numbers.sort_unstable();
        let mut paths: Vec<String> = numbers.iter().map(|number| name(id, *number)).collect();
        // A damaged copy stays, because only the ones up to the newest good one are removed.
        let newest = loop {
            let Some(path) = paths.last() else {
                break None;
            };
            match files.read_app_file(path) {
                Ok(bytes) => {
                    if let Some(copy) = Copy::decode(&bytes) {
                        break Some(copy);
                    }
                }
                // An open draft can remove its older copies at any time.
                Err(FileError::Gone) => {}
                // An older copy could pass for the newest text now.
                Err(error) => {
                    recoverable.problem = Some(error);
                    break None;
                }
            }
            paths.pop();
        };
        let Some(newest) = newest.filter(|copy| is_wanted(copy.path.as_deref())) else {
            continue;
        };
        let file = match newest.path.as_deref().map(&read) {
            None => FileSince::NoFile,
            Some(Ok(contents)) if contents == newest.text.as_bytes() => {
                remove(files, paths);
                continue;
            }
            Some(Ok(contents)) if newest.file == Some(fingerprint(&contents)) => {
                FileSince::Unchanged
            }
            Some(Ok(_)) => FileSince::Changed,
            Some(Err(FileError::Gone)) => FileSince::Gone,
            Some(Err(error)) => FileSince::Unreadable(error),
        };
        recoverable.drafts.push(Recovered {
            path: newest.path,
            text: newest.text,
            file,
            id,
            files: paths,
        });
    }
    recoverable
}

impl Recovered {
    /// The id of the draft it's from. The same text has the same one whenever it's found.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Keeps the text as a copy instead of using it. If this fails, the text can still be
    /// recovered.
    pub fn decline(&self, files: &dyn FileAccess) -> Result<(), FileError> {
        let owner = Owner::new(self.path.as_deref(), self.id);
        copies::keep(files, owner, self.text.as_bytes(), Reason::RecoveryDeclined)?;
        self.files
            .iter()
            .try_for_each(|path| files.remove_app_file(path))
    }
}

/// Removes recovery copies from the oldest on, and returns the ones that are left. It stops at the
/// first that it can't remove, so that an older one never stays behind without the newest.
pub(crate) fn remove(files: &dyn FileAccess, paths: Vec<String>) -> Vec<String> {
    let is_left = |path: &String| files.remove_app_file(path).is_err();
    paths
        .into_iter()
        .skip_while(|path| !is_left(path))
        .collect()
}

/// The path of a recovery copy in the app folder. Each one gets a higher number than the last.
pub(crate) fn name(id: u64, number: u64) -> String {
    format!("{FOLDER}/{id} {number}{EXTENSION}")
}

pub(crate) fn parse_name(name: &str) -> Option<(u64, u64)> {
    let (id, number) = name.strip_suffix(EXTENSION)?.split_once(' ')?;
    Some((id.parse().ok()?, number.parse().ok()?))
}

/// What a recovery copy holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Copy {
    pub path: Option<PathBuf>,
    /// The fingerprint of what the draft's file held when Pliny last saw it.
    pub file: Option<u64>,
    pub text: Arc<str>,
}

impl Copy {
    /// The first line, a fingerprint of all that follows, the one of the file, the length of the
    /// draft's path, and then that path and the text without anything in between.
    pub fn encode(&self) -> Vec<u8> {
        let path = self.path.as_deref().map(Path::to_string_lossy);
        let file = self.file.map(|file| format!("{file:016x}"));
        let length = path.as_ref().map(|path| path.len().to_string());
        let rest = format!(
            "{}\n{}\n{}{}",
            file.as_deref().unwrap_or(NONE),
            length.as_deref().unwrap_or(NONE),
            path.as_deref().unwrap_or_default(),
            self.text
        );
        format!(
            "{FIRST_LINE}\n{:016x}\n{rest}",
            fingerprint(rest.as_bytes())
        )
        .into_bytes()
    }

    /// Returns nothing if the copy is damaged or was only partly written.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let rest = str::from_utf8(bytes).ok()?.strip_prefix(FIRST_LINE)?;
        let (checksum, rest) = rest.strip_prefix('\n')?.split_once('\n')?;
        if u64::from_str_radix(checksum, 16).ok()? != fingerprint(rest.as_bytes()) {
            return None;
        }
        let (file, rest) = rest.split_once('\n')?;
        let (length, rest) = rest.split_once('\n')?;
        let file = match file {
            NONE => None,
            file => Some(u64::from_str_radix(file, 16).ok()?),
        };
        let (path, text) = match length {
            NONE => (None, rest),
            length => {
                let (path, text) = rest.split_at_checked(length.parse().ok()?)?;
                (Some(path.into()), text)
            }
        };
        Some(Self {
            path,
            file,
            text: text.into(),
        })
    }
}

/// The FNV-1a hash. The standard library's own can change with every version of Rust, and these are
/// compared with ones from an older Pliny.
pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_is_the_one_that_others_calculate() {
        assert_eq!(fingerprint(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fingerprint(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn a_recovery_copy_reads_back_only_if_all_of_it_is_there() {
        for (path, file) in [
            (Some("/posts/two\nlines, 日本語.md"), Some(7)),
            (Some("/a.md"), None),
            (None, None),
        ] {
            for text in ["", "\u{feff}one\r\ntwo\r👍🏽\n", "none\nnone\n"] {
                let copy = Copy {
                    path: path.map(PathBuf::from),
                    file,
                    text: text.into(),
                };
                let bytes = copy.encode();
                assert_eq!(Copy::decode(&bytes), Some(copy));
                for length in 0..bytes.len() {
                    assert_eq!(Copy::decode(&bytes[..length]), None);
                    let mut damaged = bytes.clone();
                    damaged[length] ^= 1;
                    assert_eq!(Copy::decode(&damaged), None, "byte {length}");
                }
            }
        }
    }
}
