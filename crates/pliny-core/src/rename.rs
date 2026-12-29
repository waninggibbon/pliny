use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::{
    FileAccess, FileError, Finished, MARKDOWN_ENDINGS, Recovered, Work,
    recovery::{self, moved_path},
    settings,
};

/// Why what the writer typed can't be the name of a draft or a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    Slash,
    /// It's `.` or `..`, which the system has for the folder itself and the one around it.
    Dots,
    /// It starts with a dot, so the list of drafts would leave it out.
    Hidden,
}

impl fmt::Display for NameProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "Type a name first",
            Self::Slash => "A name can't have a slash in it",
            Self::Dots => "“.” and “..” can't be names",
            Self::Hidden => "A name can't start with a dot, because Pliny hides those",
        })
    }
}

/// The name without its markdown ending, and that ending without the dot.
fn markdown_ending(name: &str) -> Option<(&str, &str)> {
    let (title, ending) = name.rsplit_once('.')?;
    let mut known = MARKDOWN_ENDINGS.iter();
    let is_markdown = known.any(|known| ending.eq_ignore_ascii_case(known));
    (is_markdown && !title.is_empty()).then_some((title, ending))
}

/// What the writer changes to rename something. For a draft that's its name without the markdown
/// ending, and for a folder all of its name.
pub fn name_to_edit(name: &str, is_draft: bool) -> &str {
    let title = markdown_ending(name).filter(|_| is_draft);
    title.map_or(name, |(title, _)| title)
}

/// The name that a draft or a folder gets from what the writer typed for it, or nothing if that's
/// the name it has. Spaces around it don't count. A draft keeps its markdown ending, unless the
/// writer typed one.
pub fn new_name(typed: &str, old: &str, is_draft: bool) -> Result<Option<String>, NameProblem> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err(NameProblem::Empty);
    }
    if typed.contains('/') {
        return Err(NameProblem::Slash);
    }
    if typed == "." || typed == ".." {
        return Err(NameProblem::Dots);
    }
    if typed.starts_with('.') {
        return Err(NameProblem::Hidden);
    }
    let kept = markdown_ending(old).filter(|_| is_draft && markdown_ending(typed).is_none());
    let name = match kept {
        Some((_, ending)) => format!("{typed}.{ending}"),
        None => typed.into(),
    };
    Ok((name != old).then_some(name))
}

/// What a rename left behind.
#[derive(Clone, Debug)]
pub struct Renamed {
    /// The path that `from` has now.
    pub to: PathBuf,
    /// Text from before a crash whose draft isn't open and has another path now. It takes the
    /// place of what was found for the same draft before.
    pub recovered: Vec<Recovered>,
    /// Why some of what Pliny keeps for itself still has the old path. The rename itself worked.
    pub problem: Option<FileError>,
}

/// Renames a draft or a folder with `FileAccess::rename`, and gives everything that Pliny keeps
/// about it the new path: the open drafts in `held`, recovery copies, and the settings of a
/// project if `from` is one. This reads and writes, so it belongs on a background thread.
///
/// `unlinked` is `from` without links in the folders above it, which is how drafts have their
/// paths. It's nothing if `from` is a link itself, because then no draft is called anything else.
///
/// `held` has the work from `Draft::hold_for_rename` of every open draft that's at `from` or in
/// it. Each gets its result back in the same order, also if the rename fails.
pub fn rename(
    files: &dyn FileAccess,
    from: &Path,
    name: &str,
    unlinked: Option<&Path>,
    is_project: bool,
    held: Vec<Work>,
) -> (Result<Renamed, FileError>, Vec<Finished>) {
    let result = files.rename(from, name);
    let moved = unlinked.filter(|_| result.is_ok());
    let moved = moved.map(|unlinked| (unlinked, unlinked.with_file_name(name)));
    let open: Vec<u64> = held.iter().map(Work::id).collect();
    let follow = |work: Work| {
        let path = moved
            .as_ref()
            .and_then(|(from, to)| moved_path(work.path()?, from, to));
        work.follow(files, path)
    };
    let finished = held.into_iter().map(follow).collect();
    let renamed = result.map(|()| {
        let to = from.with_file_name(name);
        let (recovered, mut problem) = match &moved {
            Some((from, to)) => recovery::follow_rename(files, from, to, &open),
            None => (Vec::new(), None),
        };
        if is_project && let Err(error) = settings::follow_rename(files, from, &to) {
            problem.get_or_insert(error);
        }
        Renamed {
            to,
            recovered,
            problem,
        }
    });
    (renamed, finished)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use pliny_doc::{Document, Position, Selection};

    use super::*;
    use crate::{
        Draft, Event, FileSince, ProjectSettings, RECOVERY_INTERVAL, SAVE_PAUSE,
        find_project_settings, find_recoverable,
        tests::pretend::{Files, MOMENTS},
    };

    const POST: &str = "/blog/old/post.md";
    const OLD: &str = "# Post\n\nOne 👍🏽\n";

    /// A pretend disk with a post, which is open with some text typed that no file has. A recovery
    /// copy has that text.
    struct Desk {
        files: Files,
        draft: Draft,
        document: Document,
        now: Instant,
    }

    impl Desk {
        fn new() -> Self {
            let files = Files::default();
            files.disk().drafts.insert(POST.into(), OLD.into());
            let opened = Draft::open(1, POST.into(), &files).unwrap();
            let mut desk = Self {
                files,
                draft: opened.draft,
                document: Document::new([&*opened.text]),
                now: Instant::now(),
            };
            desk.type_text("ty");
            desk.now += RECOVERY_INTERVAL;
            desk.type_text("ped");
            desk.pass(Duration::ZERO);
            assert_eq!(desk.recoverable(), [(POST.into(), desk.text())]);
            desk
        }

        fn text(&self) -> String {
            self.document.file_text(0).unwrap()
        }

        fn type_text(&mut self, text: &str) {
            let whole = self.text() + text;
            let start = Selection::cursor(Position {
                section: 0,
                offset: 0,
            });
            self.document.reload(0, &whole, start).unwrap();
            self.draft.changed(self.now);
        }

        /// Does all work that's due after this long, and returns the events.
        fn pass(&mut self, time: Duration) -> Vec<Event> {
            self.now += time;
            let mut events = Vec::new();
            while let Some(work) = self.draft.next_work(self.now, &self.document) {
                let finished = work.run(&self.files);
                events.extend(self.draft.finish(finished, self.now, &self.document));
            }
            events
        }

        fn rename(&mut self, from: &str, name: &str) -> Result<Renamed, FileError> {
            let held = self.draft.hold_for_rename(&self.document);
            let held: Vec<Work> = held.into_iter().collect();
            let from = Path::new(from);
            let (renamed, finished) = rename(&self.files, from, name, Some(from), false, held);
            for finished in finished {
                let event = self.draft.finish(finished, self.now, &self.document);
                assert_eq!(event, None);
            }
            renamed
        }

        fn file(&self, path: &str) -> Option<String> {
            self.files.disk().text(path).map(Into::into)
        }

        /// The path and the text of everything that a crash now would leave to recover.
        fn recoverable(&self) -> Vec<(PathBuf, String)> {
            let found = find_recoverable(&self.files);
            assert_eq!(found.problem, None);
            let drafts = found.drafts.into_iter();
            drafts
                .map(|it| (it.path.unwrap(), it.text.to_string()))
                .collect()
        }

        /// Types more after the time at which unsaved text gets a recovery copy, so that it gets
        /// one and isn't saved yet.
        fn type_and_record(&mut self) {
            self.now += RECOVERY_INTERVAL;
            self.type_text("!");
            self.pass(Duration::ZERO);
        }

        /// The draft has this file and nothing to say about it, and its next save goes there.
        fn check_is_at(&mut self, path: &str) {
            assert_eq!(self.draft.path(), Some(Path::new(path)));
            assert_eq!(self.draft.save_problem(), None);
            assert_eq!(self.draft.conflict(), None);
            assert_eq!(self.pass(SAVE_PAUSE), []);
            assert!(self.draft.is_saved());
            assert_eq!(self.file(path), Some(self.text()));
            assert_eq!(self.recoverable(), []);
            assert_eq!(self.files.disk().drafts.len(), 1);
        }
    }

    #[test]
    fn a_name_is_what_the_writer_typed_with_the_ending_it_had() {
        for (typed, old, is_draft, expected) in [
            ("notes", "post.md", true, Ok(Some("notes.md"))),
            (
                "  notes \t",
                "post.markdown",
                true,
                Ok(Some("notes.markdown")),
            ),
            ("notes.md", "post.markdown", true, Ok(Some("notes.md"))),
            ("notes.MDX", "post.md", true, Ok(Some("notes.MDX"))),
            ("notes.txt", "post.md", true, Ok(Some("notes.txt.md"))),
            (
                "Why I left Next.js",
                "post.md",
                true,
                Ok(Some("Why I left Next.js.md")),
            ),
            ("post", "post.md", true, Ok(None)),
            ("post.md", "post.md", true, Ok(None)),
            ("Post", "post.md", true, Ok(Some("Post.md"))),
            ("日本語 👍🏽", "post.md", true, Ok(Some("日本語 👍🏽.md"))),
            ("notes", "list.txt", true, Ok(Some("notes"))),
            ("2020", "2019", false, Ok(Some("2020"))),
            ("old.md", "old", false, Ok(Some("old.md"))),
            ("old", "old.md", false, Ok(Some("old"))),
            ("2019", "2019", false, Ok(None)),
            ("", "post.md", true, Err(NameProblem::Empty)),
            ("   ", "2019", false, Err(NameProblem::Empty)),
            ("a/b", "post.md", true, Err(NameProblem::Slash)),
            ("/", "2019", false, Err(NameProblem::Slash)),
            (".", "post.md", true, Err(NameProblem::Dots)),
            (" .. ", "2019", false, Err(NameProblem::Dots)),
            (".notes", "post.md", true, Err(NameProblem::Hidden)),
            (".md", "post.md", true, Err(NameProblem::Hidden)),
            ("...", "2019", false, Err(NameProblem::Hidden)),
        ] {
            let name = new_name(typed, old, is_draft);
            let expected = expected.map(|name| name.map(String::from));
            assert_eq!(name, expected, "{typed:?} for {old:?}");
        }
    }

    #[test]
    fn the_writer_edits_a_name_without_its_markdown_ending() {
        for (name, is_draft, expected) in [
            ("post.md", true, "post"),
            ("post.Markdown", true, "post"),
            ("a.b.mdx", true, "a.b"),
            ("list.txt", true, "list.txt"),
            (".md", true, ".md"),
            ("old.md", false, "old.md"),
            ("2019", false, "2019"),
        ] {
            assert_eq!(name_to_edit(name, is_draft), expected);
        }
    }

    #[test]
    fn an_open_draft_follows_its_file_to_another_name() {
        let mut desk = Desk::new();
        let renamed = desk.rename(POST, "notes.md").unwrap();
        assert_eq!(renamed.to, Path::new("/blog/old/notes.md"));
        assert!(renamed.recovered.is_empty() && renamed.problem.is_none());
        assert_eq!(desk.file(POST), None);
        let path = "/blog/old/notes.md";
        assert_eq!(desk.recoverable(), [(path.into(), desk.text())]);
        desk.check_is_at(path);
    }

    #[test]
    fn an_open_draft_follows_a_folder_to_another_name() {
        for (from, name, expected) in [
            ("/blog/old", "2019", "/blog/2019/post.md"),
            ("/blog", "Blog", "/Blog/old/post.md"),
        ] {
            let mut desk = Desk::new();
            desk.rename(from, name).unwrap();
            assert_eq!(desk.recoverable(), [(expected.into(), desk.text())]);
            desk.check_is_at(expected);
        }
    }

    #[test]
    fn a_saved_draft_follows_without_writing_anything() {
        let mut desk = Desk::new();
        desk.pass(SAVE_PAUSE);
        let before = desk.files.disk().app.clone();
        let writes = desk.files.disk().writes;
        desk.rename("/blog/old", "2019").unwrap();
        assert_eq!(desk.files.disk().app, before);
        desk.type_text(" more");
        desk.check_is_at("/blog/2019/post.md");
        assert_eq!(desk.files.disk().writes, writes + 1);
    }

    #[test]
    fn a_rename_that_fails_leaves_the_draft_where_it_was() {
        let mut desk = Desk::new();
        desk.files
            .disk()
            .drafts
            .insert("/blog/old/notes.md".into(), "theirs".into());
        assert_eq!(
            desk.rename(POST, "notes.md").unwrap_err(),
            FileError::AlreadyExists
        );
        assert_eq!(desk.file("/blog/old/notes.md").unwrap(), "theirs");
        desk.files
            .disk()
            .drafts
            .remove(Path::new("/blog/old/notes.md"));
        desk.type_text(" more");
        desk.check_is_at(POST);
        assert_eq!(
            desk.rename("/blog/gone", "new").unwrap_err(),
            FileError::Gone
        );
    }

    #[test]
    fn a_draft_writes_nothing_while_it_waits_for_a_rename() {
        let mut desk = Desk::new();
        let running = desk.draft.next_work(desk.now + SAVE_PAUSE, &desk.document);
        assert!(desk.draft.hold_for_rename(&desk.document).is_none());
        let finished = running.unwrap().run(&desk.files);
        assert_eq!(desk.draft.finish(finished, desk.now, &desk.document), None);
        assert_eq!(desk.file(POST), Some(desk.text()));

        let held = desk.draft.hold_for_rename(&desk.document).unwrap();
        desk.type_text(" during");
        assert!(desk.pass(SAVE_PAUSE + RECOVERY_INTERVAL).is_empty());
        assert_eq!(desk.draft.next_due(), None);
        assert!(desk.draft.hold_for_rename(&desk.document).is_none());
        assert_eq!(
            desk.files.disk().text(POST).unwrap(),
            "# Post\n\nOne 👍🏽\ntyped"
        );
        let from = Path::new(POST);
        let (renamed, mut finished) =
            rename(&desk.files, from, "notes.md", Some(from), false, vec![held]);
        renamed.unwrap();
        let finished = finished.remove(0);
        assert_eq!(desk.draft.finish(finished, desk.now, &desk.document), None);
        assert!(!desk.draft.is_saved());
        desk.check_is_at("/blog/old/notes.md");
        assert!(Draft::new(2).hold_for_rename(&desk.document).is_none());
    }

    #[test]
    fn a_copy_written_while_quitting_gets_the_new_path_too() {
        let mut desk = Desk::new();
        let held = desk.draft.hold_for_rename(&desk.document).unwrap();
        desk.type_text(" during");
        desk.draft.record_now(&desk.document, &desk.files).unwrap();
        let from = Path::new(POST);
        let (_, mut finished) =
            rename(&desk.files, from, "notes.md", Some(from), false, vec![held]);
        let finished = finished.remove(0);
        assert_eq!(desk.draft.finish(finished, desk.now, &desk.document), None);
        assert_eq!(desk.recoverable(), [(POST.into(), desk.text())]);
        desk.type_and_record();
        let path = "/blog/old/notes.md";
        assert_eq!(desk.recoverable(), [(path.into(), desk.text())]);
        desk.check_is_at(path);
    }

    #[test]
    fn a_recovery_copy_that_cannot_be_written_is_tried_again() {
        let mut desk = Desk::new();
        desk.files.disk().app_problem = Some(FileError::DiskFull);
        let renamed = desk.rename(POST, "notes.md").unwrap();
        assert_eq!(renamed.problem, Some(FileError::DiskFull));
        assert_eq!(desk.draft.recovery_problem(), Some(&FileError::DiskFull));
        desk.files.disk().app_problem = None;
        assert_eq!(desk.recoverable(), [(POST.into(), desk.text())]);
        desk.type_and_record();
        assert_eq!(desk.draft.recovery_problem(), None);
        let path = "/blog/old/notes.md";
        assert_eq!(desk.recoverable(), [(path.into(), desk.text())]);
        desk.check_is_at(path);
    }

    #[test]
    fn text_from_before_a_crash_follows_a_rename() {
        for (from, name, expected) in [
            (POST, "notes.md", "/blog/old/notes.md"),
            ("/blog/old", "2019", "/blog/2019/post.md"),
        ] {
            let desk = Desk::new();
            let text = desk.text();
            let files = desk.files.clone();
            drop(desk);
            let other = "/blog/other.md";
            files.disk().drafts.insert(other.into(), "".into());
            let mut elsewhere = Draft::open(7, other.into(), &files).unwrap().draft;
            let document = Document::new(["elsewhere"]);
            let now = Instant::now();
            elsewhere.changed(now);
            elsewhere.changed(now + RECOVERY_INTERVAL);
            let work = elsewhere.next_work(now + RECOVERY_INTERVAL, &document);
            drop(work.unwrap().run(&files));
            let before = find_recoverable(&files).drafts;
            assert_eq!(before.len(), 2);

            let from = Path::new(from);
            let (renamed, _) = rename(&files, from, name, Some(from), false, Vec::new());
            let renamed = renamed.unwrap();
            assert_eq!(renamed.problem, None);
            let after = find_recoverable(&files).drafts;
            let described = |found: &[Recovered]| -> Vec<_> {
                let found = found.iter();
                found
                    .map(|it| {
                        (
                            it.id(),
                            it.path.clone().unwrap(),
                            it.text.clone(),
                            it.file.clone(),
                        )
                    })
                    .collect()
            };
            assert_eq!(
                described(&after),
                [
                    (7, other.into(), "elsewhere".into(), FileSince::Unchanged),
                    (
                        1,
                        expected.into(),
                        text.as_str().into(),
                        FileSince::Unchanged
                    ),
                ]
            );
            assert_eq!(described(&renamed.recovered), described(&after[1..]));
            assert_eq!(renamed.recovered[0].files, after[1].files);
            assert_eq!(
                files
                    .disk()
                    .app
                    .keys()
                    .filter(|it| it.starts_with("recovery/1 "))
                    .count(),
                1
            );

            let mut opened = Draft::open(8, expected.into(), &files).unwrap();
            assert_eq!(opened.recovered.len(), 1);
            let recovered = opened.recovered.remove(0);
            opened.draft.recover(&recovered);
            let mut document = Document::new([&*opened.text]);
            let mut reloaded = false;
            while let Some(work) = opened.draft.next_work(now, &document) {
                let finished = work.run(&files);
                if let Some(Event::Reload(text)) = opened.draft.finish(finished, now, &document) {
                    let start = Selection::cursor(Position {
                        section: 0,
                        offset: 0,
                    });
                    document.reload(0, &text, start).unwrap();
                    reloaded = true;
                }
            }
            assert!(reloaded);
            while let Some(work) = opened.draft.next_work(now + SAVE_PAUSE, &document) {
                let finished = work.run(&files);
                assert_eq!(
                    opened.draft.finish(finished, now + SAVE_PAUSE, &document),
                    None
                );
            }
            assert_eq!(files.disk().text(expected).unwrap(), text);
            assert_eq!(find_recoverable(&files).drafts.len(), 1);
        }
    }

    #[test]
    fn the_settings_of_a_project_follow_its_folder() {
        let off = ProjectSettings {
            substitutes_text: false,
        };
        for is_in_git in [false, true] {
            let files = Files::default();
            files
                .disk()
                .drafts
                .insert("/code/blog/post.md".into(), OLD.into());
            if is_in_git {
                files.disk().repositories.insert("/code".into());
            }
            let (from, to) = (Path::new("/code/blog"), Path::new("/code/posts"));
            off.save(&files, from).unwrap();
            let (renamed, _) = rename(&files, from, "posts", Some(from), true, Vec::new());
            assert_eq!(renamed.unwrap().problem, None);
            assert_eq!(find_project_settings(&files, to), (off, None));
            let expected = (ProjectSettings::default(), None);
            assert_eq!(find_project_settings(&files, from), expected);
            let disk = files.disk();
            assert_eq!(disk.app.len() + disk.project.len(), 1, "{is_in_git}");
        }
    }

    #[test]
    fn a_folder_that_is_its_own_repository_keeps_its_settings() {
        let files = Files::default();
        files
            .disk()
            .drafts
            .insert("/blog/post.md".into(), OLD.into());
        files.disk().repositories.insert("/blog".into());
        let off = ProjectSettings {
            substitutes_text: false,
        };
        let (from, to) = (Path::new("/blog"), Path::new("/posts"));
        off.save(&files, from).unwrap();
        let (renamed, _) = rename(&files, from, "posts", Some(from), true, Vec::new());
        assert_eq!(renamed.unwrap().problem, None);
        assert_eq!(find_project_settings(&files, to), (off, None));
        assert_eq!(files.disk().app.len(), 1);
    }

    #[test]
    fn a_link_that_gets_another_name_moves_no_draft() {
        let mut desk = Desk::new();
        let held = desk.draft.hold_for_rename(&desk.document).unwrap();
        let from = Path::new("/blog/old");
        let (renamed, mut finished) = rename(&desk.files, from, "2019", None, false, vec![held]);
        renamed.unwrap();
        let finished = finished.remove(0);
        assert_eq!(desk.draft.finish(finished, desk.now, &desk.document), None);
        assert_eq!(desk.draft.path(), Some(Path::new(POST)));
        assert_eq!(desk.recoverable(), [(POST.into(), desk.text())]);
    }

    /// The copy with the new path can only be written after the rename, so a crash between the
    /// two leaves text to recover for a path where there's no file.
    #[test]
    fn a_crash_during_a_rename_loses_no_text() {
        let mut crashes = 0;
        let mut strays = 0;
        for step in 0..12 {
            for moment in MOMENTS {
                let mut desk = Desk::new();
                let text = desk.text();
                let crash = desk.files.disk().operations + step;
                desk.files.disk().crashes = vec![(crash, moment)];
                let renamed = desk.rename("/blog/old", "2019");
                let did_crash = desk.files.disk().crashes.is_empty()
                    || desk
                        .files
                        .read_app_file("recovery")
                        .is_err_and(|error| error == FileError::Other("crashed".into()));
                if !did_crash {
                    continue;
                }
                crashes += 1;
                let after = Files::default();
                {
                    let mut disk = desk.files.disk();
                    let mut new = after.disk();
                    new.drafts = disk.drafts.clone();
                    new.app = std::mem::take(&mut disk.app);
                }
                let found = find_recoverable(&after);
                let offered: Vec<_> = found.drafts.iter().map(|it| &*it.text).collect();
                assert_eq!(offered, [&*text], "{step} {moment:?} {renamed:?}");
                let path = found.drafts[0].path.clone().unwrap();
                if !after.disk().drafts.contains_key(&path) {
                    strays += 1;
                    assert_eq!(found.drafts[0].file, FileSince::Gone);
                }
            }
        }
        assert!(crashes > 3, "{crashes}");
        assert!(strays <= 3, "{strays}");
    }
}
