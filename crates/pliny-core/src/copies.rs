use std::path::Path;

use crate::{FileAccess, FileError, recovery::fingerprint};

const FOLDER: &str = "copies";
/// How many bytes of a name go in another one, which can have two of them. The limit for a whole
/// name is 255.
const NAME_LENGTH: usize = 100;

/// Which draft a copy belongs to.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Owner<'a> {
    File(&'a Path),
    /// A draft without a file, by its id.
    New(u64),
}

impl<'a> Owner<'a> {
    pub fn new(path: Option<&'a Path>, id: u64) -> Self {
        path.map_or(Self::New(id), Self::File)
    }

    fn name(self) -> String {
        let stem = match self {
            Self::File(path) => path.file_stem().map(|stem| stem.to_string_lossy()),
            Self::New(_) => None,
        };
        let stem = stem.as_deref().map(shorten).unwrap_or_default();
        if stem.is_empty() {
            "Untitled".into()
        } else {
            stem
        }
    }

    /// Many blogs call every post `index.md`, so this also has the name of the folder it's in. The
    /// number at the end keeps two drafts apart that have the same names.
    fn folder(self) -> String {
        let name = self.name();
        let (parent, key) = match self {
            Self::File(path) => (
                path.parent().and_then(Path::file_name),
                fingerprint(path.as_os_str().as_encoded_bytes()),
            ),
            Self::New(id) => (None, fingerprint(&id.to_le_bytes())),
        };
        let parent = parent.map(|parent| shorten(&parent.to_string_lossy()));
        let parent = parent.map_or(String::new(), |parent| format!("{parent}, "));
        format!("{FOLDER}/{parent}{name} {key:016x}")
    }
}

/// Finder hides names that start with a dot.
fn shorten(name: &str) -> String {
    let name = name.trim_start_matches('.');
    let characters = name.char_indices();
    let short = characters.take_while(|(start, it)| start + it.len_utf8() <= NAME_LENGTH);
    short.map(|(_, character)| character).collect()
}

/// Why a copy is there, which is part of its name.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reason {
    Opened,
    /// The writer agreed to replace the file, or kept their own text over another app's.
    Replaced,
    /// The writer took other text instead.
    NotKept,
    /// The document's text, before what another app wrote took its place.
    Reloaded,
    FromAnotherApp,
    Recovered,
    RecoveryDeclined,
    ClosedWithoutSaving,
}

impl Reason {
    fn words(self) -> &'static str {
        match self {
            Self::Opened => "when opened",
            Self::Replaced => "replaced",
            Self::NotKept => "not kept",
            Self::Reloaded => "before a reload",
            Self::FromAnotherApp => "from another app",
            Self::Recovered => "recovered",
            Self::RecoveryDeclined => "recovered but not used",
            Self::ClosedWithoutSaving => "closed without saving",
        }
    }
}

/// Writes a copy, unless the newest one of the same draft already has these contents.
pub(crate) fn keep(
    files: &dyn FileAccess,
    owner: Owner,
    contents: &[u8],
    reason: Reason,
) -> Result<(), FileError> {
    let folder = owner.folder();
    let name = owner.name();
    let number = |file: &str| -> Option<u64> {
        let rest = file.strip_prefix(&name)?.strip_prefix(' ')?;
        rest.split(' ').next()?.parse().ok()
    };
    let copies = files.app_files(&folder)?;
    let newest = copies
        .iter()
        .filter_map(|file| Some((number(file)?, file)))
        .max();
    if let Some((_, file)) = newest {
        let newest = files.read_app_file(&format!("{folder}/{file}"));
        if newest.is_ok_and(|newest| newest == contents) {
            return Ok(());
        }
    }
    let next = newest.map_or(1, |(number, _)| number.saturating_add(1));
    let path = format!("{folder}/{name} {next} ({}).md", reason.words());
    files.create_app_file(&path, contents)
}
