use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::{
    FileAccess, FileError,
    recovery::{fingerprint, remove},
};

/// Something Pliny remembers in a folder of its own in the app folder. Each save is a new file with
/// a higher number and a checksum, because app files are created and never changed.
pub(crate) struct NumberedFiles {
    pub folder: &'static str,
    pub extension: &'static str,
    /// What the first line has before the version.
    pub first_words: &'static str,
    pub version: &'static str,
}

/// Why something that Pliny saved for itself can't be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedFileProblem {
    File(FileError),
    Damaged,
    /// It has something in it that this Pliny doesn't know.
    Newer,
}

impl fmt::Display for SavedFileProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => error.fmt(formatter),
            Self::Damaged => formatter.write_str("the file is damaged"),
            Self::Newer => formatter.write_str("they're from a newer Pliny"),
        }
    }
}

impl NumberedFiles {
    /// The newest one that can be read, and why there are newer ones that can't, if there are.
    /// `read` gets the lines after the checksum, and returns nothing if this Pliny doesn't know
    /// what they say.
    pub fn newest<T>(
        &self,
        files: &dyn FileAccess,
        read: fn(&str) -> Option<T>,
    ) -> (Option<T>, Option<SavedFileProblem>) {
        let mut newest_problem = None;
        let numbers = match self.numbers(files) {
            Ok(numbers) => numbers,
            Err(error) => return (None, Some(SavedFileProblem::File(error))),
        };
        for number in numbers.into_iter().rev() {
            match self.read(files, &self.path(number), read) {
                Ok(saved) => return (Some(saved), newest_problem),
                Err(problem) => {
                    newest_problem.get_or_insert(problem);
                }
            }
        }
        (None, newest_problem)
    }

    /// Writes a new file and then removes the older ones, so a crash always leaves one that's
    /// whole. Files that can't be read stay. Two of these can't run at the same time.
    pub fn save<T>(
        &self,
        files: &dyn FileAccess,
        lines: &str,
        read: fn(&str) -> Option<T>,
    ) -> Result<(), FileError> {
        let numbers = self.numbers(files)?;
        let next = numbers.last().map_or(1, |last| last.saturating_add(1));
        files.create_app_file(&self.path(next), &self.encode(lines))?;
        let old = numbers.into_iter().map(|number| self.path(number));
        let old = old.filter(|old| self.read(files, old, read).is_ok());
        // One that can't be removed now goes after the next save, and until then the newest counts.
        remove(files, old.collect());
        Ok(())
    }

    /// The first line, a fingerprint of all that follows, and the lines.
    pub fn encode(&self, lines: &str) -> Vec<u8> {
        let checksum = fingerprint(lines.as_bytes());
        let (first_words, version) = (self.first_words, self.version);
        format!("{first_words}{version}\n{checksum:016x}\n{lines}").into_bytes()
    }

    fn read<T>(
        &self,
        files: &dyn FileAccess,
        path: &str,
        read: fn(&str) -> Option<T>,
    ) -> Result<T, SavedFileProblem> {
        let bytes = files.read_app_file(path).map_err(SavedFileProblem::File)?;
        let lines = self.decode(&bytes)?;
        read(lines).ok_or(SavedFileProblem::Newer)
    }

    fn decode<'a>(&self, bytes: &'a [u8]) -> Result<&'a str, SavedFileProblem> {
        let damaged = SavedFileProblem::Damaged;
        let text = str::from_utf8(bytes).map_err(|_| damaged.clone())?;
        let rest = text.strip_prefix(self.first_words).ok_or(damaged.clone())?;
        let (version, rest) = rest.split_once('\n').ok_or(damaged.clone())?;
        if version != self.version {
            let is_number = version.parse::<u64>().is_ok();
            return Err(if is_number {
                SavedFileProblem::Newer
            } else {
                damaged
            });
        }
        let (checksum, lines) = rest.split_once('\n').ok_or(damaged.clone())?;
        if checksum != format!("{:016x}", fingerprint(lines.as_bytes())) {
            return Err(damaged);
        }
        Ok(lines)
    }

    pub fn path(&self, number: u64) -> String {
        format!("{}/{number}{}", self.folder, self.extension)
    }

    /// The numbers of the files there are, from the oldest on.
    fn numbers(&self, files: &dyn FileAccess) -> Result<Vec<u64>, FileError> {
        let names = files.app_files(self.folder)?;
        let numbers = names.iter();
        let numbers = numbers.filter_map(|name| name.strip_suffix(self.extension)?.parse().ok());
        let mut numbers: Vec<u64> = numbers.collect();
        numbers.sort_unstable();
        Ok(numbers)
    }
}

/// Writes a path on one line, because a name on a Mac can have line breaks in it.
pub(crate) fn write_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    path.replace('\\', "\\\\").replace('\n', "\\n")
}

pub(crate) fn read_path(path: &str) -> Option<PathBuf> {
    let mut unescaped = String::new();
    let mut characters = path.chars();
    while let Some(character) = characters.next() {
        unescaped.push(match character {
            '\\' => match characters.next()? {
                'n' => '\n',
                '\\' => '\\',
                _ => return None,
            },
            character => character,
        });
    }
    Some(unescaped.into())
}
