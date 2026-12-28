use std::path::PathBuf;

use pliny_doc::ViewMode;

use crate::{
    FileAccess, FileError,
    numbered::{NumberedFiles, SavedFileProblem},
};

const FILES: NumberedFiles = NumberedFiles {
    folder: "tabs",
    extension: ".tabs",
    first_words: "pliny tabs ",
    version: "1",
};
const ACTIVE: &str = "active";
const TAB: &str = "tab";
const HIDDEN: &str = "hidden";
const FADED: &str = "faded";

/// The tabs that come back when Pliny opens again. This never holds text, and a draft without a
/// file can't be in it.
///
/// It isn't part of the settings. It changes all the time, and an older Pliny that can't read it
/// should still have its settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastTabs {
    /// From left to right.
    pub tabs: Vec<LastTab>,
    /// An index into the tabs.
    pub active: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastTab {
    pub path: PathBuf,
    pub mode: ViewMode,
    pub place: DraftPlace,
}

/// Where the writer was in a draft. The offsets are in bytes, and another app can have changed the
/// file since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DraftPlace {
    /// Where the selection started.
    pub anchor: usize,
    /// The end of the selection that moves, or the cursor.
    pub head: usize,
    /// The first text that could be seen.
    pub page: usize,
    /// How far that was below the top of the page, in pixels. It's less than zero if its start was
    /// scrolled away.
    pub page_top: i32,
}

/// The last tabs, or none, and why the newest ones can't be used if that's so.
pub fn find_last_tabs(files: &dyn FileAccess) -> (LastTabs, Option<SavedFileProblem>) {
    let (found, problem) = FILES.newest(files, LastTabs::read);
    (found.unwrap_or_default(), problem)
}

impl LastTabs {
    /// Writes a new file and then removes the older ones. Two of these can't run at the same time.
    pub fn save(&self, files: &dyn FileAccess) -> Result<(), FileError> {
        FILES.save(files, &self.lines(), Self::read)
    }

    fn lines(&self) -> String {
        let mut lines = format!("{ACTIVE}: {}\n", self.active);
        for LastTab { path, mode, place } in &self.tabs {
            let mode = match mode {
                ViewMode::Hidden => HIDDEN,
                ViewMode::Faded => FADED,
            };
            let DraftPlace {
                anchor,
                head,
                page,
                page_top,
            } = place;
            let path = escape(&path.to_string_lossy());
            lines.push_str(&format!(
                "{TAB}: {mode} {anchor} {head} {page} {page_top} {path}\n"
            ));
        }
        lines
    }

    fn read(lines: &str) -> Option<Self> {
        let mut last = Self::default();
        for line in lines.split_terminator('\n') {
            match line.split_once(": ")? {
                (ACTIVE, active) => last.active = active.parse().ok()?,
                (TAB, tab) => last.tabs.push(LastTab::read(tab)?),
                _ => return None,
            }
        }
        Some(last)
    }
}

impl LastTab {
    fn read(tab: &str) -> Option<Self> {
        let mut parts = tab.splitn(6, ' ');
        let mode = match parts.next()? {
            HIDDEN => ViewMode::Hidden,
            FADED => ViewMode::Faded,
            _ => return None,
        };
        let place = DraftPlace {
            anchor: parts.next()?.parse().ok()?,
            head: parts.next()?.parse().ok()?,
            page: parts.next()?.parse().ok()?,
            page_top: parts.next()?.parse().ok()?,
        };
        let path = unescape(parts.next()?)?.into();
        Some(Self { path, mode, place })
    }
}

/// A name on a Mac can have line breaks in it.
fn escape(path: &str) -> String {
    path.replace('\\', "\\\\").replace('\n', "\\n")
}

fn unescape(path: &str) -> Option<String> {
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
    Some(unescaped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::pretend::{Files, MOMENTS};

    fn two_tabs() -> LastTabs {
        LastTabs {
            tabs: vec![
                LastTab {
                    path: "/blog/two\nlines\\n, 日本語 .md".into(),
                    mode: ViewMode::Faded,
                    place: DraftPlace {
                        anchor: 12,
                        head: 3,
                        page: 40,
                        page_top: -25,
                    },
                },
                LastTab {
                    path: "/blog/post.md\r".into(),
                    mode: ViewMode::Hidden,
                    place: DraftPlace::default(),
                },
            ],
            active: 1,
        }
    }

    #[test]
    fn tabs_come_back_as_they_were() {
        let files = Files::default();
        assert_eq!(find_last_tabs(&files), (LastTabs::default(), None));
        for tabs in [two_tabs(), LastTabs::default(), two_tabs()] {
            tabs.save(&files).unwrap();
            assert_eq!(find_last_tabs(&files), (tabs, None));
            assert_eq!(files.disk().app.len(), 1, "older ones go");
        }
    }

    /// A change to one of these words would lose what's saved.
    #[test]
    fn tabs_have_the_same_words_in_every_version() {
        assert_eq!(
            two_tabs().lines(),
            "active: 1\ntab: faded 12 3 40 -25 /blog/two\\nlines\\\\n, 日本語 .md\n\
             tab: hidden 0 0 0 0 /blog/post.md\r\n"
        );
    }

    #[test]
    fn tabs_that_cannot_be_read_are_none_and_stay() {
        let lines = |lines: &str| FILES.encode(lines);
        let good = lines(&two_tabs().lines());
        let cut = good.len() - 1;
        for (contents, problem) in [
            (good[..cut].to_vec(), SavedFileProblem::Damaged),
            (b"pliny tabs 2\n".into(), SavedFileProblem::Newer),
            (lines("pane: 2\n"), SavedFileProblem::Newer),
            (lines("tab: hidden 0 0 0 /a.md\n"), SavedFileProblem::Newer),
            (
                lines("tab: hidden 0 0 0 0 /a\\b.md\n"),
                SavedFileProblem::Newer,
            ),
        ] {
            let files = Files::default();
            files.disk().app.insert(FILES.path(3), contents.clone());
            assert_eq!(
                find_last_tabs(&files),
                (LastTabs::default(), Some(problem)),
                "{contents:?}"
            );
            two_tabs().save(&files).unwrap();
            assert_eq!(find_last_tabs(&files), (two_tabs(), None));
            assert_eq!(files.disk().app.get(&FILES.path(3)), Some(&contents));
        }
    }

    #[test]
    fn a_crash_leaves_the_old_tabs_or_the_new_ones() {
        for step in 0..6 {
            for moment in MOMENTS {
                let files = Files::default();
                two_tabs().save(&files).unwrap();
                let crash = files.disk().operations + step;
                files.disk().crashes = vec![(crash, moment)];
                let new = LastTabs::default();
                let is_saved = new.save(&files).is_ok();
                let app = files.disk().app.clone();
                let after = Files::default();
                after.disk().app = app;
                let (found, _) = find_last_tabs(&after);
                assert!(found == two_tabs() || found == new);
                assert!(!is_saved || found == new, "{step} {moment:?}");
            }
        }
    }
}
