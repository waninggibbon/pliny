use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::endings::{self, Ending};
use crate::files::{read_if_present, write_atomic};
use crate::{Error, normalize_newlines};

const BOM: &str = "\u{feff}";

/// A markdown file, as it was when last opened or saved.
///
/// The document doesn't follow the editor's changes. The editor owns the live text and hands all of
/// it to [`save`](Self::save), which works out what changed. That way, undoing every edit gives
/// back the original bytes.
#[derive(Debug, Clone)]
pub struct Document {
    /// The path the caller gave, made absolute. May be a symlink.
    path: PathBuf,
    /// The real file behind `path`.
    target: PathBuf,
    disk: Vec<u8>,
    text: String,
    endings: Vec<Ending>,
    has_bom: bool,
}

/// How the file on disk compares with what we last read or wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskState {
    Unchanged,
    /// The contents differ, or a symlink now points somewhere else.
    Changed,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Written,
    /// The file already had these exact bytes, so nothing was written.
    Unchanged,
}

impl Document {
    /// Opens a UTF-8 file. Refuses anything else with [`Error::NotUtf8`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let target = fs::canonicalize(path).map_err(Error::io(path))?;
        let path = std::path::absolute(path).map_err(Error::io(path))?;
        let disk = fs::read(&target).map_err(Error::io(&path))?;
        let raw = str::from_utf8(&disk).map_err(|e| Error::NotUtf8 {
            path: path.clone(),
            valid_up_to: e.valid_up_to(),
        })?;
        let body = raw.strip_prefix(BOM);
        let has_bom = body.is_some();
        let (text, endings) = endings::split(body.unwrap_or(raw));
        Ok(Self {
            path,
            target,
            disk,
            text,
            endings,
            has_bom,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The text to give the editor: no BOM, and every line break is `\n`. Lone CRs count as line
    /// breaks because CodeMirror treats them that way.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Where this document's comments live: `.pliny/<file name>.comments.json`, beside the real
    /// file when `path` is a symlink.
    pub fn comments_path(&self) -> PathBuf {
        let mut name = self.target.file_name().unwrap_or_default().to_owned();
        name.push(".comments.json");
        self.target.with_file_name(".pliny").join(name)
    }

    /// Checks whether the file changed outside the editor. Compares contents, not timestamps.
    pub fn disk_state(&self) -> Result<DiskState, Error> {
        Ok(match self.read_disk()? {
            Disk::Missing => DiskState::Missing,
            Disk::Bytes(bytes) if bytes == self.disk => DiskState::Unchanged,
            Disk::Bytes(_) | Disk::OtherFile => DiskState::Changed,
        })
    }

    /// Saves the editor's whole text.
    ///
    /// Lines the editor didn't touch keep their exact bytes. New lines copy the ending of the line
    /// before them. Returns [`Error::Conflict`] if the file changed on disk, even when the editor
    /// has no edits, so the caller knows to reload. If the disk already has exactly what we would
    /// write, that counts as saved.
    pub fn save(&mut self, text: &str) -> Result<SaveOutcome, Error> {
        let text = normalize_newlines(text);
        let endings = endings::carry_over(&self.text, &self.endings, &text);
        let mut raw = endings::join(&text, &endings);
        if self.has_bom {
            raw.insert_str(0, BOM);
        }
        let bytes = raw.into_bytes();

        let outcome = match self.read_disk()? {
            Disk::Bytes(disk) if disk == bytes => SaveOutcome::Unchanged,
            Disk::Bytes(disk) if disk == self.disk => {
                self.write(&bytes)?;
                SaveOutcome::Written
            }
            Disk::Bytes(_) | Disk::OtherFile => return Err(self.conflict(DiskState::Changed)),
            Disk::Missing => return Err(self.conflict(DiskState::Missing)),
        };
        // `join` may have adjusted an ending, so take them from the bytes we now have on disk.
        let body = &bytes[if self.has_bom { BOM.len() } else { 0 }..];
        self.endings = endings::split(&String::from_utf8_lossy(body)).1;
        self.text = text.into_owned();
        self.disk = bytes;
        Ok(outcome)
    }

    fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        let permissions = fs::metadata(&self.target)
            .map_err(Error::io(&self.path))?
            .permissions();
        if permissions.readonly() {
            let path = self.path.clone();
            return Err(Error::ReadOnly { path });
        }
        write_atomic(&self.target, bytes, Some(permissions)).map_err(Error::io(&self.path))
    }

    fn read_disk(&self) -> Result<Disk, Error> {
        match fs::canonicalize(&self.path) {
            Ok(target) if target != self.target => return Ok(Disk::OtherFile),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Disk::Missing),
            Err(e) => return Err(Error::io(&self.path)(e)),
        }
        let bytes = read_if_present(&self.target).map_err(Error::io(&self.path))?;
        Ok(bytes.map_or(Disk::Missing, Disk::Bytes))
    }

    fn conflict(&self, state: DiskState) -> Error {
        let path = self.path.clone();
        Error::Conflict { path, state }
    }
}

enum Disk {
    Bytes(Vec<u8>),
    /// The symlink now leads to a different file.
    OtherFile,
    Missing,
}
