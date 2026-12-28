use std::{
    collections::VecDeque,
    ffi::OsStr,
    path::{Path, PathBuf},
};

use pliny_doc::Words;

use crate::{EntryKind, FileAccess, FileError, FileVersion};

/// How the names of markdown files end.
pub const MARKDOWN_ENDINGS: [&str; 5] = ["md", "markdown", "mdown", "mkd", "mdx"];

/// Folders that programs fill, sometimes with thousands of other people's markdown files.
const SKIPPED_FOLDERS: [&str; 3] = ["node_modules", "bower_components", "__pycache__"];

/// Build tools put a file with this name in folders that they can make again.
const CACHE_TAG: &str = "CACHEDIR.TAG";

const MOST_DRAFTS: usize = 5_000;
/// Files and folders of any kind, so that looking through a whole disk ends.
const MOST_ENTRIES: usize = 100_000;

/// The drafts in a folder and in the folders inside it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraftList {
    /// The folder's own drafts are the first group. The others come in the order of their folders,
    /// each followed by the ones inside it.
    pub groups: Vec<DraftGroup>,
    /// Whether some are left out because there are too many. Those are the ones deepest in folders.
    pub is_cut: bool,
}

/// The drafts right inside one folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftGroup {
    pub folder: PathBuf,
    pub drafts: Vec<ListedDraft>,
    /// Why the folder can't be read. A folder without drafts is listed only then.
    pub problem: Option<FileError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedDraft {
    pub path: PathBuf,
    /// Without one, reading the draft would download it first.
    pub version: Option<FileVersion>,
}

/// A folder that's still to be read.
struct Waiting {
    path: PathBuf,
    /// Its place among the folders beside it, and before that the same for each folder it's in.
    order: Vec<usize>,
}

/// Looks through a folder for markdown files. It only reads, and fails only if the folder itself
/// can't be read.
///
/// It leaves out links, hidden files and folders, and folders that programs fill.
pub fn list_drafts(files: &dyn FileAccess, folder: &Path) -> Result<DraftList, FileError> {
    let mut found = Vec::new();
    let mut is_cut = false;
    let mut drafts_left = MOST_DRAFTS;
    let mut entries_left = MOST_ENTRIES;
    let mut waiting = VecDeque::from([Waiting {
        path: folder.into(),
        order: Vec::new(),
    }]);
    // The folders nearest to the top come first, so a cut leaves out the deepest ones.
    while let Some(Waiting { path, order }) = waiting.pop_front() {
        let is_top = order.is_empty();
        let mut group = DraftGroup {
            folder: path.clone(),
            drafts: Vec::new(),
            problem: None,
        };
        let entries = match files.list_folder(&path, entries_left.saturating_add(1)) {
            Ok(entries) => entries,
            Err(error) if is_top => return Err(error),
            // It went away since the folder around it was read.
            Err(FileError::Gone) => continue,
            Err(error) => {
                group.problem = Some(error);
                found.push((order, group));
                continue;
            }
        };
        is_cut |= entries.len() > entries_left;
        entries_left = entries_left.saturating_sub(entries.len());
        if !is_top && entries.iter().any(|entry| entry.name == CACHE_TAG) {
            continue;
        }
        for (index, entry) in entries.into_iter().enumerate() {
            let path = path.join(&entry.name);
            match entry.kind {
                _ if is_hidden(&entry.name) => {}
                EntryKind::Folder => {
                    if !SKIPPED_FOLDERS.iter().any(|skipped| entry.name == *skipped) {
                        let mut order = order.clone();
                        order.push(index);
                        waiting.push_back(Waiting { path, order });
                    }
                }
                EntryKind::File(version) if is_markdown(&path) => {
                    if drafts_left == 0 {
                        is_cut = true;
                        break;
                    }
                    drafts_left -= 1;
                    group.drafts.push(ListedDraft { path, version });
                }
                EntryKind::File(_) => {}
            }
        }
        if is_top || !group.drafts.is_empty() {
            found.push((order, group));
        }
        if is_cut {
            break;
        }
    }
    found.sort_by(|(one, _), (other, _)| one.cmp(other));
    Ok(DraftList {
        groups: found.into_iter().map(|(_, group)| group).collect(),
        is_cut,
    })
}

fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|ending| {
        MARKDOWN_ENDINGS
            .iter()
            .any(|known| ending.eq_ignore_ascii_case(known))
    })
}

/// Counts the words in a file, as `Words` does.
pub fn count_words(files: &dyn FileAccess, draft: &Path) -> Result<usize, FileError> {
    let contents = files.read_draft(draft)?;
    let text = str::from_utf8(&contents).map_err(|_| FileError::NotText)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    Ok(Words::of_sections([text]).count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::pretend::Files;

    fn with(paths: &[&str]) -> Files {
        let files = Files::default();
        for path in paths {
            files.disk().drafts.insert(path.into(), b"a b".into());
        }
        files
    }

    /// Each group's folder with its drafts.
    fn listed(files: &Files) -> Vec<String> {
        let list = list_drafts(files, Path::new("/blog")).unwrap();
        let groups = list.groups.iter().map(|group| {
            let folder = group.folder.strip_prefix("/blog").unwrap().display();
            let names = group.drafts.iter().map(|draft| {
                assert_eq!(draft.path.parent(), Some(group.folder.as_path()));
                draft.path.file_name().unwrap().to_str().unwrap()
            });
            let names: Vec<_> = names.collect();
            let problem = group.problem.as_ref().map(|problem| format!("{problem}"));
            format!(
                "{folder}: {}{}",
                names.join(" "),
                problem.unwrap_or_default()
            )
        });
        groups.collect()
    }

    #[test]
    fn a_folders_own_drafts_come_first_and_then_each_folder() {
        let files = with(&[
            "/blog/b.md",
            "/blog/a.md",
            "/blog/old/2019/x.md",
            "/blog/old/z.md",
            "/blog/new/y.markdown",
            "/blog/pictures/loaf.png",
            "/blog/z/deep/er/one.MDX",
            "/elsewhere/c.md",
        ]);
        assert_eq!(
            listed(&files),
            [
                ": a.md b.md",
                "new: y.markdown",
                "old: z.md",
                "old/2019: x.md",
                "z/deep/er: one.MDX",
            ]
        );
    }

    #[test]
    fn a_folder_without_drafts_has_one_empty_group() {
        assert_eq!(listed(&with(&["/blog/loaf.png"])), [": "]);
    }

    #[test]
    fn hidden_files_and_folders_of_programs_are_left_out() {
        let files = with(&[
            "/blog/.draft.md",
            "/blog/.git/a.md",
            "/blog/.pliny/a.md",
            "/blog/node_modules/x/README.md",
            "/blog/target/CACHEDIR.TAG",
            "/blog/target/doc/a.md",
            "/blog/target/a.md",
            "/blog/notes.txt",
            "/blog/md",
            "/blog/build/a.md",
            "/blog/post.md",
        ]);
        assert_eq!(listed(&files), [": post.md", "build: a.md"]);
        files
            .disk()
            .drafts
            .insert("/blog/CACHEDIR.TAG".into(), b"".into());
        assert_eq!(listed(&files), [": post.md", "build: a.md"]);
    }

    #[test]
    fn a_folder_that_cannot_be_read_does_not_stop_the_others() {
        let files = with(&["/blog/a/x.md", "/blog/b/x.md", "/blog/c/x.md", "/blog/x.md"]);
        let unreadable = [("a", FileError::NoPermission), ("b", FileError::Gone)];
        for (name, problem) in unreadable {
            let folder = Path::new("/blog").join(name);
            files.disk().unreadable.insert(folder, problem);
        }
        assert_eq!(
            listed(&files),
            [": x.md", "a: your account can't read the file", "c: x.md"]
        );
        files
            .disk()
            .unreadable
            .insert("/blog".into(), FileError::Gone);
        let list = list_drafts(&files, Path::new("/blog"));
        assert_eq!(list, Err(FileError::Gone));
    }

    #[test]
    fn enormous_folders_are_cut_from_the_deepest_on() {
        let files = with(&["/blog/a/deep/x.md", "/blog/b/x.md"]);
        let list = |files: &Files| list_drafts(files, Path::new("/blog")).unwrap();
        let count = |list: &DraftList| -> usize {
            list.groups.iter().map(|group| group.drafts.len()).sum()
        };
        let add = |range: std::ops::Range<usize>, ending: &str| {
            for index in range {
                let path = format!("/blog/{index}.{ending}");
                files.disk().drafts.insert(path.into(), b"".into());
            }
        };
        add(0..MOST_DRAFTS - 2, "md");
        assert_eq!(
            (count(&list(&files)), list(&files).is_cut),
            (MOST_DRAFTS, false)
        );
        add(MOST_DRAFTS..MOST_DRAFTS + 1, "md");
        let cut = list(&files);
        assert_eq!((count(&cut), cut.is_cut), (MOST_DRAFTS, true));
        let last = cut.groups.last().unwrap();
        assert_eq!(last.folder, Path::new("/blog/b"));

        let files = with(&["/blog/a/x.md"]);
        for index in 0..MOST_ENTRIES {
            let path = format!("/blog/{index}.png");
            files.disk().drafts.insert(path.into(), b"".into());
        }
        assert!(list(&files).is_cut);
    }

    #[test]
    fn only_text_has_words() {
        let files = with(&["/a.md"]);
        let count = |path| count_words(&files, Path::new(path));
        assert_eq!(count("/a.md"), Ok(2));
        files
            .disk()
            .drafts
            .insert("/a.md".into(), b"\xef\xbb\xbf# One\r\n".into());
        assert_eq!(count("/a.md"), Ok(1));
        files
            .disk()
            .drafts
            .insert("/a.md".into(), b"caf\xe9".into());
        assert_eq!(count("/a.md"), Err(FileError::NotText));
        assert_eq!(count("/b.md"), Err(FileError::Gone));
    }
}
