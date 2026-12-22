#![allow(dead_code)] // Each test file uses a different part of this.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

pub const PHRASE: &str = "A printer isn't broken in the sense that a lamp is broken.";

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures")
}

/// A temporary folder with one file in it.
pub fn file(contents: impl AsRef<[u8]>) -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("draft.md");
    fs::write(&path, contents).unwrap();
    (folder, path)
}

/// A copy of a fixture, with its comments if it has any.
pub fn fixture(name: &str) -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(name);
    fs::copy(fixtures().join(name), &path).unwrap();
    let comments = format!(".pliny/{name}.comments.json");
    if fixtures().join(&comments).exists() {
        fs::create_dir(folder.path().join(".pliny")).unwrap();
        fs::copy(fixtures().join(&comments), folder.path().join(&comments)).unwrap();
    }
    (folder, path)
}

/// Small seeded generator (SplitMix64), so that a failure can be replayed from its seed.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % limit as u64) as usize
    }

    pub fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }

    /// A random character boundary in `text`.
    pub fn boundary(&mut self, text: &str) -> usize {
        text.floor_char_boundary(self.below(text.len() + 1))
    }
}
