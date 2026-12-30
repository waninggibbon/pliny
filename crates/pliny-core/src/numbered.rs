use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::{
    FileAccess, FileError,
    recovery::{fingerprint, remove},
};

/// Where Pliny keeps some of its own files.
pub(crate) enum Store<'a> {
    AppFolder,
    /// A folder of the app folder, with `/` at the end of its path.
    InAppFolder(String),
    /// The data of the project in this folder, in its `.pliny` folder.
    Project(&'a Path),
}

impl Store<'_> {
    fn list(&self, files: &dyn FileAccess, folder: &str) -> Result<Vec<String>, FileError> {
        match self {
            Self::AppFolder => files.app_files(folder),
            Self::InAppFolder(above) => files.app_files(&format!("{above}{folder}")),
            Self::Project(project) => files.project_files(project, folder),
        }
    }

    fn read(&self, files: &dyn FileAccess, path: &str) -> Result<Vec<u8>, FileError> {
        match self {
            Self::AppFolder => files.read_app_file(path),
            Self::InAppFolder(above) => files.read_app_file(&format!("{above}{path}")),
            Self::Project(project) => files.read_project_file(project, path),
        }
    }

    fn create(&self, files: &dyn FileAccess, path: &str, contents: &[u8]) -> Result<(), FileError> {
        match self {
            Self::AppFolder => files.create_app_file(path, contents),
            Self::InAppFolder(above) => files.create_app_file(&format!("{above}{path}"), contents),
            Self::Project(project) => files.create_project_file(project, path, contents),
        }
    }

    /// Stops at the first file that can't be removed, and returns that one and the rest.
    fn remove(&self, files: &dyn FileAccess, paths: Vec<String>) -> Vec<String> {
        match self {
            Self::AppFolder => remove(files, paths),
            Self::InAppFolder(above) => {
                let paths = paths.into_iter().map(|path| format!("{above}{path}"));
                remove(files, paths.collect())
            }
            Self::Project(project) => {
                let is_left = |path: &String| files.remove_project_file(project, path).is_err();
                paths
                    .into_iter()
                    .skip_while(|path| !is_left(path))
                    .collect()
            }
        }
    }
}

/// Something Pliny remembers in a folder of its own. Each save is a new file with a higher number
/// and a checksum, because Pliny's own files are created and never changed.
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
        store: &Store<'_>,
        files: &dyn FileAccess,
        read: fn(&str) -> Option<T>,
    ) -> (Option<T>, Option<SavedFileProblem>) {
        let mut newest_problem = None;
        let numbers = match self.numbers(store, files) {
            Ok(numbers) => numbers,
            Err(error) => return (None, Some(SavedFileProblem::File(error))),
        };
        for number in numbers.into_iter().rev() {
            match self.read(store, files, &self.path(number), read) {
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
        store: &Store<'_>,
        files: &dyn FileAccess,
        lines: &str,
        read: fn(&str) -> Option<T>,
    ) -> Result<(), FileError> {
        let numbers = self.numbers(store, files)?;
        let next = numbers.last().map_or(1, |last| last.saturating_add(1));
        store.create(files, &self.path(next), &self.encode(lines))?;
        let old = numbers.into_iter().map(|number| self.path(number));
        let old = old.filter(|old| self.read(store, files, old, read).is_ok());
        // One that can't be removed now goes after the next save, and until then the newest counts.
        store.remove(files, old.collect());
        Ok(())
    }

    /// Removes the files that can be read, from the oldest on. The others stay.
    pub fn remove<T>(
        &self,
        store: &Store<'_>,
        files: &dyn FileAccess,
        read: fn(&str) -> Option<T>,
    ) -> Result<(), FileError> {
        let numbers = self.numbers(store, files)?;
        let old = numbers.into_iter().map(|number| self.path(number));
        let old = old.filter(|old| self.read(store, files, old, read).is_ok());
        store.remove(files, old.collect());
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
        store: &Store<'_>,
        files: &dyn FileAccess,
        path: &str,
        read: fn(&str) -> Option<T>,
    ) -> Result<T, SavedFileProblem> {
        let bytes = store.read(files, path).map_err(SavedFileProblem::File)?;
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
    fn numbers(&self, store: &Store<'_>, files: &dyn FileAccess) -> Result<Vec<u64>, FileError> {
        let names = store.list(files, self.folder)?;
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
