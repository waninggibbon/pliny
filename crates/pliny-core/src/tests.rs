mod pretend;

use std::{fs, panic, path::Path, time::Duration};

use fastrand::Rng;
use pliny_doc::Document;

use crate::{
    Draft, Event, FileAccess as _, FileError, FileSince, Problem, find_recoverable, recovery,
};
use pretend::{ANSWERS, Answer, App, Crashed, Files, MOMENTS, Moment, POST, Step};

const OLD: &str = "\u{feff}# Post\r\n\r\nOne 👍🏽\r\n";
const THEIRS: &str = "# Post\n\nOne and two\n";

const RANDOM_SESSIONS: u64 = 10_000;

/// Writing sessions that start with an open post, or with a new draft.
fn sessions() -> Vec<(&'static str, bool, Vec<Step>)> {
    use Step::{
        Check, KeepMine, KeepTheirs, Other, OtherDuring, Reopen, Save, SaveAs, Type, Undo, Wait,
    };
    vec![
        ("typing without a pause", true, vec![Type(80), Wait(3000)]),
        (
            "typing in bursts, and while a save is running",
            true,
            vec![
                Type(5),
                Wait(1000),
                Type(20),
                Wait(1200),
                Type(3),
                Save,
                Type(4),
                Save,
                Type(1),
                Wait(3000),
            ],
        ),
        (
            "undoing back to the file",
            true,
            vec![Type(20), Undo(20), Wait(3000), Type(2), Wait(3000)],
        ),
        (
            "another app's change with nothing unsaved",
            true,
            vec![
                Type(3),
                Wait(3000),
                Other(Some(THEIRS)),
                Check,
                Wait(100),
                Type(9),
                Wait(2000),
            ],
        ),
        (
            "typing while another app's change is read",
            true,
            vec![
                Type(3),
                Wait(3000),
                Other(Some(THEIRS)),
                Check,
                Type(9),
                KeepMine,
                Wait(3000),
            ],
        ),
        (
            "keeping the writer's own text",
            true,
            vec![
                Type(3),
                Other(Some(THEIRS)),
                Check,
                Type(20),
                KeepMine,
                Type(9),
                Wait(3000),
            ],
        ),
        (
            "keeping the other app's text",
            true,
            vec![
                Type(3),
                Other(Some(THEIRS)),
                Wait(2000),
                Type(9),
                KeepTheirs,
                Type(5),
                Wait(3000),
            ],
        ),
        (
            "another app's change right before a save writes",
            true,
            vec![
                Type(3),
                OtherDuring(1, Some(THEIRS)),
                Wait(3000),
                KeepMine,
                Wait(3000),
            ],
        ),
        (
            "a file that goes and is saved again",
            true,
            vec![
                Type(3),
                Wait(2000),
                Other(None),
                Check,
                Type(9),
                Wait(2000),
                SaveAs(POST, false),
                Wait(3000),
            ],
        ),
        (
            "closing and opening again",
            true,
            vec![
                Type(3),
                Reopen,
                Type(9),
                Wait(2000),
                Reopen,
                Type(2),
                Wait(3000),
            ],
        ),
        (
            "a new draft",
            false,
            vec![
                Type(30),
                Wait(2000),
                Type(4),
                SaveAs(POST, false),
                Type(9),
                Wait(3000),
            ],
        ),
        (
            "a new draft over another app's file",
            false,
            vec![
                Other(Some(THEIRS)),
                Type(9),
                SaveAs(POST, false),
                Type(9),
                SaveAs(POST, true),
                Type(9),
                Wait(3000),
            ],
        ),
        (
            "saving a post as another file",
            true,
            vec![
                Type(9),
                SaveAs("/blog/other.md", false),
                Type(9),
                Wait(3000),
            ],
        ),
    ]
}

fn start(is_open: bool) -> App {
    if is_open {
        App::open(OLD)
    } else {
        App::new_draft()
    }
}

/// Launches until it doesn't crash any more, writes a little and answers what the app asks.
fn go_on(app: &mut App) {
    while app.launch().and_then(|()| write_more(app)).is_err() {}
    app.check_is_saved();
}

fn write_more(app: &mut App) -> Result<(), Crashed> {
    app.run(&[Step::Type(3), Step::Wait(8000), Step::KeepMine])?;
    if app.path.is_none() {
        app.step(&Step::SaveAs("/blog/new.md", false))?;
    }
    if app.draft.save_problem() == Some(&Problem::File(FileError::Gone)) {
        app.step(&Step::SaveAs(POST, false))?;
    }
    app.step(&Step::Wait(4000))
}

fn play(is_open: bool, steps: &[Step], answer: Answer, crashes: Vec<(usize, Moment)>) -> usize {
    let mut app = start(is_open);
    app.answer = answer;
    app.files.disk().crashes = crashes;
    if app.launch().is_ok() && app.run(steps).is_ok() {
        app.check_is_saved();
    }
    let operations = app.files.disk().operations;
    go_on(&mut app);
    operations
}

/// Says which case went wrong, since the failure itself can't.
fn named(name: impl std::fmt::Debug, test: impl FnOnce() + panic::UnwindSafe) {
    if let Err(failure) = panic::catch_unwind(test) {
        eprintln!("in {name:?}");
        panic::resume_unwind(failure);
    }
}

#[test]
fn a_crash_at_any_step_loses_at_most_two_seconds() {
    for (name, is_open, steps) in sessions() {
        let operations = play(is_open, &steps, Answer::Recover, vec![]);
        for answer in ANSWERS {
            for operation in 0..operations {
                for moment in MOMENTS {
                    let crashes = vec![(operation, moment)];
                    named((name, answer, &crashes), || {
                        play(is_open, &steps, answer, crashes.clone());
                    });
                }
            }
        }
    }
}

#[test]
fn a_crash_while_recovering_from_one_loses_nothing_more() {
    for (name, is_open, steps) in sessions() {
        let operations = play(is_open, &steps, Answer::Recover, vec![]);
        for answer in ANSWERS {
            for operation in 0..operations {
                for later in 1..16 {
                    for moment in [Moment::Middle, Moment::After] {
                        let crashes = vec![(operation, Moment::After), (operation + later, moment)];
                        named((name, answer, &crashes), || {
                            play(is_open, &steps, answer, crashes.clone());
                        });
                    }
                }
            }
        }
    }
}

fn random_step(random: &mut Rng, can_fail: bool) -> Step {
    let problem = |random: &mut Rng| {
        let problems = [FileError::DiskFull, FileError::ReadOnly, FileError::Gone];
        random.bool().then(|| random.choice(problems)).flatten()
    };
    let other = |random: &mut Rng| random.choice([None, Some(OLD), Some(THEIRS), Some("")])?;
    match random.u32(0..if can_fail { 24 } else { 21 }) {
        0..=5 => Step::Type(random.usize(1..30)),
        6 => Step::Undo(random.usize(1..12)),
        7..=10 => Step::Wait(random.u64(0..3000)),
        11 => Step::Save,
        12 => {
            let path = random.choice([POST, "/blog/other.md"]).unwrap_or(POST);
            Step::SaveAs(path, random.bool())
        }
        13 | 14 => Step::Other(other(random)),
        15 => Step::OtherDuring(random.usize(0..5), other(random)),
        16 | 17 => Step::Check,
        18 => Step::KeepMine,
        19 => Step::KeepTheirs,
        20 => Step::Reopen,
        21 | 22 => Step::DraftProblem(problem(random)),
        _ => Step::AppProblem(problem(random)),
    }
}

fn play_at_random(seed: u64) {
    let mut random = Rng::with_seed(seed);
    let mut app = start(random.u32(0..4) > 0);
    let can_fail = random.bool();
    if can_fail && random.bool() {
        let one_in = random.u32(5..40);
        app.files.disk().random_failures = Some((random.fork(), one_in));
    }
    let mut operation = 0;
    for _ in 0..random.usize(0..5) {
        operation += random.usize(1..40);
        let moment = random.choice(MOMENTS).unwrap_or(Moment::Before);
        app.files.disk().crashes.push((operation, moment));
    }
    let mut result = app.launch();
    for _ in 0..25 {
        result = match result {
            Ok(()) => app.step(&random_step(&mut random, can_fail)),
            Err(Crashed) => {
                app.answer = random.choice(ANSWERS).unwrap_or(Answer::Later);
                app.launch()
            }
        };
    }
    {
        let mut disk = app.files.disk();
        disk.draft_problem = None;
        disk.app_problem = None;
        disk.random_failures = None;
        disk.other_app = None;
    }
    if result.is_ok() && write_more(&mut app).is_ok() {
        assert_eq!(app.draft.save_problem(), None);
    }
    // Only a launch finds what couldn't be removed while the app folder had a problem.
    go_on(&mut app);
}

#[test]
fn random_sessions_lose_nothing() {
    for seed in 0..RANDOM_SESSIONS {
        named(seed, || play_at_random(seed));
    }
}

fn opened(text: &str) -> App {
    let mut app = App::open(text);
    app.launch().unwrap();
    app
}

/// Opens a post, types in it and lets another app write it before the text is saved.
fn conflicted() -> App {
    let mut app = opened(OLD);
    let steps = [Step::Type(2), Step::Other(Some(THEIRS)), Step::Wait(2000)];
    app.run(&steps).unwrap();
    assert_eq!(app.draft.conflict().map(|text| &**text), Some(THEIRS));
    app
}

/// Everything in the fixed drafts, and text that those files can't have.
fn difficult_texts() -> Vec<String> {
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../pliny-cli/tests")];
    let mut texts: Vec<String> = [
        "",
        "\u{feff}",
        "\u{feff}\u{feff}one",
        "one\r\ntwo\r\n",
        "one\rtwo\r",
        "one\ntwo\r\nthree\rfour",
        "no line break at the end",
        "\0",
    ]
    .map(String::from)
    .into();
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                texts.push(fs::read_to_string(path).unwrap());
            }
        }
    }
    assert!(texts.len() > 60);
    texts
}

#[test]
fn a_draft_without_edits_is_never_written() {
    for text in difficult_texts() {
        let mut app = opened(&text);
        assert_eq!(app.text(), text);
        app.run(&[Step::Check, Step::Save, Step::Wait(1000)])
            .unwrap();
        app.run(&[Step::Type(3), Step::Undo(3), Step::Wait(3000)])
            .unwrap();
        app.run(&[Step::Save, Step::Reopen, Step::Wait(3000)])
            .unwrap();

        assert_eq!(app.file().unwrap(), text);
        let disk = app.files.disk();
        assert_eq!(disk.writes, 0);
        assert!(disk.recovery_copies().is_empty());
        assert_eq!(disk.copies().count(), 1);
    }
}

#[test]
fn a_save_changes_only_what_was_typed() {
    for text in difficult_texts() {
        let mut app = opened(&text);
        app.run(&[Step::Type(1), Step::Wait(3000)]).unwrap();
        assert_eq!(app.file().unwrap(), format!("{text}\u{4e00}"));
    }
}

#[test]
fn a_file_that_is_not_text_is_refused() {
    let app = App::new_draft();
    let latin = b"caf\xe9".to_vec();
    app.files.disk().drafts.insert(POST.into(), latin.clone());

    let result = Draft::open(1, POST.into(), &app.files);

    assert_eq!(result.err(), Some(FileError::NotText));
    assert_eq!(app.files.disk().drafts[Path::new(POST)], latin);
}

#[test]
fn a_save_starts_a_second_after_the_last_change_or_at_once() {
    let mut app = opened("");
    app.type_key();
    app.pass(Duration::from_millis(300)).unwrap();
    app.type_key();
    app.pass(Duration::from_millis(999)).unwrap();
    assert_eq!(app.files.disk().writes, 0);
    app.pass(Duration::from_millis(1)).unwrap();
    assert_eq!(app.files.disk().writes, 1);
    app.step(&Step::Wait(1000)).unwrap();
    app.check_is_saved();

    app.type_key();
    app.step(&Step::Save).unwrap();
    assert_eq!(app.files.disk().writes, 2);
}

#[test]
fn a_problem_with_the_file_is_told_and_goes_away() {
    for error in [
        FileError::DiskFull,
        FileError::ReadOnly,
        FileError::NoPermission,
        FileError::Gone,
        FileError::Other("the disk was ejected".into()),
    ] {
        let mut app = opened(OLD);
        app.files.disk().draft_problem = Some(error.clone());
        for _ in 0..2 {
            app.run(&[Step::Type(5), Step::Wait(2000)]).unwrap();
            assert_eq!(
                app.draft.save_problem(),
                Some(&Problem::File(error.clone()))
            );
            assert_eq!(app.file().unwrap(), OLD);
            assert_eq!(app.files.disk().recovery_copies(), [app.text()]);
        }

        app.files.disk().draft_problem = None;
        app.run(&[Step::Type(1), Step::Wait(4000)]).unwrap();
        app.check_is_saved();
    }
}

#[test]
fn a_problem_with_the_app_folder_is_one_of_its_own() {
    let mut app = opened(OLD);
    app.files.disk().app_problem = Some(FileError::DiskFull);
    app.run(&[Step::Type(30)]).unwrap();
    assert_eq!(app.draft.recovery_problem(), Some(&FileError::DiskFull));
    assert_eq!(app.draft.save_problem(), None);
    app.step(&Step::Wait(3000)).unwrap();
    assert_eq!(app.file().unwrap(), app.text());

    app.files.disk().app_problem = None;
    app.run(&[Step::Type(30)]).unwrap();
    assert_eq!(app.draft.recovery_problem(), None);
    app.step(&Step::Wait(3000)).unwrap();
    app.check_is_saved();

    app.files.disk().app_problem = Some(FileError::ReadOnly);
    app.launch().unwrap();
    assert_eq!(app.draft.recovery_problem(), Some(&FileError::ReadOnly));
}

#[test]
fn a_recovery_copy_that_failed_is_tried_again_without_typing() {
    let mut app = opened(OLD);
    app.files.disk().app_problem = Some(FileError::DiskFull);
    app.files.disk().draft_problem = Some(FileError::DiskFull);
    app.run(&[Step::Type(5), Step::Wait(5000)]).unwrap();
    assert!(app.files.disk().recovery_copies().is_empty());

    app.files.disk().app_problem = None;
    app.step(&Step::Wait(2000)).unwrap();
    assert_eq!(app.files.disk().recovery_copies(), [app.text()]);
    assert_eq!(app.draft.recovery_problem(), None);
}

#[test]
fn both_problems_together_keep_the_text_in_the_document() {
    let mut app = opened(OLD);
    app.files.disk().app_problem = Some(FileError::DiskFull);
    app.files.disk().draft_problem = Some(FileError::DiskFull);
    app.run(&[Step::Type(5), Step::Wait(3000)]).unwrap();
    app.draft.close();
    app.step(&Step::Wait(1000)).unwrap();
    app.draft.close_without_saving();
    app.step(&Step::Wait(1000)).unwrap();
    let refused = [Problem::File, Problem::Copy].map(|it| Event::Refused(it(FileError::DiskFull)));
    assert_eq!(app.events, refused);

    app.files.disk().app_problem = None;
    app.files.disk().draft_problem = None;
    app.run(&[Step::Type(1), Step::Wait(3000)]).unwrap();
    app.check_is_saved();
}

#[test]
fn a_file_that_is_gone_is_created_again_only_when_asked() {
    let mut app = opened(OLD);
    app.run(&[Step::Type(1), Step::Other(None), Step::Wait(3000)])
        .unwrap();
    assert_eq!(app.file(), None);

    let mut app = opened(OLD);
    app.run(&[Step::Other(None), Step::Check, Step::Wait(2000)])
        .unwrap();
    let gone = Problem::File(FileError::Gone);
    assert_eq!(app.draft.save_problem(), Some(&gone));
    assert_eq!(app.files.disk().recovery_copies(), [OLD]);

    app.run(&[
        Step::Type(5),
        Step::Wait(3000),
        Step::Save,
        Step::Wait(1000),
    ])
    .unwrap();
    assert_eq!(app.file(), None);

    app.run(&[Step::SaveAs(POST, false), Step::Wait(1000)])
        .unwrap();
    app.check_is_saved();
}

#[test]
fn another_apps_change_is_reloaded_as_one_undo_step() {
    for theirs in [
        THEIRS,
        "",
        &OLD.replace('\u{feff}', ""),
        &OLD.replace("One", "Two"),
    ] {
        let mut app = opened(OLD);
        app.files.disk().write_as_other(Some(theirs));
        app.run(&[Step::Check, Step::Wait(100)]).unwrap();
        assert_eq!(app.events, [Event::Reload(theirs.into())]);
        assert_eq!(app.text(), theirs);

        // Neither Pliny's own save nor the same contents again are a change.
        app.run(&[
            Step::Type(1),
            Step::Wait(3000),
            Step::Check,
            Step::Wait(100),
        ])
        .unwrap();
        assert_eq!(app.events.len(), 1);
        app.check_is_saved();

        app.document.undo().unwrap();
        app.document.undo().unwrap();
        let without_mark = |text: &str| text.trim_start_matches('\u{feff}').to_owned();
        assert_eq!(without_mark(&app.text()), without_mark(OLD));
    }
}

#[test]
fn a_conflict_waits_for_an_answer() {
    let mut app = conflicted();
    app.run(&[Step::Type(30), Step::Save, Step::Wait(3000)])
        .unwrap();
    assert_eq!(app.file().unwrap(), THEIRS);
    assert_eq!(app.files.disk().recovery_copies(), [app.text()]);

    app.draft.close();
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [Event::Refused(Problem::Conflict)]);
}

#[test]
fn a_conflict_keeps_the_text_that_goes_as_a_copy() {
    let mut app = conflicted();
    let mine = app.text();
    app.run(&[Step::KeepMine, Step::Wait(3000)]).unwrap();
    assert_eq!(app.text(), mine);
    assert!(app.files.disk().has_copy(THEIRS));
    app.check_is_saved();

    let mut app = conflicted();
    app.run(&[Step::KeepTheirs, Step::Wait(3000)]).unwrap();
    assert_eq!(app.text(), THEIRS);
    assert!(app.files.disk().has_copy(&mine));
    app.check_is_saved();
}

#[test]
fn a_conflict_without_a_copy_stays_one() {
    for step in [Step::KeepMine, Step::KeepTheirs] {
        let mut app = conflicted();
        let mine = app.text();
        app.files.disk().app_problem = Some(FileError::DiskFull);
        app.run(&[step.clone(), Step::Wait(3000)]).unwrap();

        let problem = Problem::Copy(FileError::DiskFull);
        assert_eq!(app.events, [Event::Refused(problem)], "{step:?}");
        assert_eq!((app.text(), app.file().unwrap()), (mine, THEIRS.into()));
        assert!(app.draft.conflict().is_some());
    }
}

#[test]
fn a_conflict_ends_when_both_texts_are_the_same_again() {
    let mut app = conflicted();
    let mine = app.text();
    app.files.disk().write_as_other(Some(&mine));
    app.run(&[Step::Check, Step::Wait(1000)]).unwrap();
    assert_eq!(app.draft.conflict(), None);
    app.check_is_saved();

    let mut app = conflicted();
    app.run(&[Step::Other(Some(OLD)), Step::Check, Step::Wait(3000)])
        .unwrap();
    assert_eq!(app.draft.conflict(), None);
    app.check_is_saved();
}

#[test]
fn text_typed_while_the_file_is_read_is_a_conflict() {
    let mut app = opened(OLD);
    app.files.disk().write_as_other(Some(THEIRS));
    app.draft.check_file();
    app.pass(Duration::ZERO).unwrap();
    app.type_key();
    app.step(&Step::Wait(500)).unwrap();
    assert_eq!(app.events, []);
    assert!(app.draft.conflict().is_some());
    assert_eq!(app.text(), format!("{OLD}\u{4e00}"));
}

#[test]
fn closing_saves_first() {
    let mut app = opened(OLD);
    app.step(&Step::Type(2)).unwrap();
    app.draft.close();
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [Event::Closed]);
    app.check_is_saved();

    let mut app = App::new_draft();
    app.launch().unwrap();
    app.step(&Step::Type(2)).unwrap();
    app.draft.close();
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [Event::Refused(Problem::NoFile)]);
    app.draft.close_without_saving();
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events.last(), Some(&Event::Closed));
    let disk = app.files.disk();
    assert!(disk.has_copy(&app.text()));
    assert!(disk.recovery_copies().is_empty());
}

#[test]
fn an_untouched_new_draft_leaves_nothing() {
    let mut app = App::new_draft();
    app.launch().unwrap();
    app.run(&[Step::Type(2), Step::Undo(2), Step::Wait(3000)])
        .unwrap();
    app.draft.close();
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [Event::Closed]);
    assert!(app.files.disk().app.is_empty());
}

#[test]
fn saving_over_a_file_needs_the_writers_word() {
    let mut app = App::new_draft();
    app.launch().unwrap();
    app.files.disk().write_as_other(Some(THEIRS));
    app.run(&[Step::Type(5), Step::SaveAs(POST, false), Step::Wait(3000)])
        .unwrap();
    let exists = Problem::File(FileError::AlreadyExists);
    assert_eq!(app.events, [Event::Refused(exists)]);
    assert_eq!(app.draft.path(), None);
    assert_eq!(app.file().unwrap(), THEIRS);

    app.run(&[Step::SaveAs(POST, true), Step::Wait(3000)])
        .unwrap();
    assert!(app.files.disk().has_copy(THEIRS));
    app.check_is_saved();
}

#[test]
fn everything_unsaved_can_be_recovered_at_launch() {
    let mut app = opened(OLD);
    app.run(&[Step::Type(30)]).unwrap();
    let post = app.files.disk().recovery_copies().remove(0);
    let files = app.files.clone();
    let found = |problem: Option<FileError>| {
        files.disk().draft_problem = problem;
        let mut drafts = find_recoverable(&files).drafts;
        assert_eq!(drafts.len(), 1);
        let recovered = drafts.remove(0);
        assert_eq!(
            (recovered.path.as_deref(), &*recovered.text),
            (Some(Path::new(POST)), &*post)
        );
        recovered.file
    };
    assert_eq!(found(None), FileSince::Unchanged);
    assert_eq!(found(Some(FileError::Gone)), FileSince::Gone);
    let unreadable = FileSince::Unreadable(FileError::NoPermission);
    assert_eq!(found(Some(FileError::NoPermission)), unreadable);
    files.disk().write_as_other(Some(THEIRS));
    assert_eq!(found(None), FileSince::Changed);

    let mut app = App::new_draft();
    app.launch().unwrap();
    app.run(&[Step::Type(30)]).unwrap();
    let recovered = find_recoverable(&app.files).drafts.remove(0);
    assert_eq!((recovered.path, recovered.file), (None, FileSince::NoFile));
}

#[test]
fn an_older_recovery_copy_never_stays_without_the_newest() {
    for (crash, is_declined) in (0..6).flat_map(|crash| [(crash, false), (crash, true)]) {
        let files = Files::default();
        let paths = [1, 2].map(|number| recovery::name(7, number));
        for (path, text) in paths.iter().zip(["older", "newest"]) {
            let copy = recovery::Copy {
                path: None,
                file: None,
                text: text.into(),
            };
            files.create_app_file(path, &copy.encode()).unwrap();
        }
        let found = find_recoverable(&files).drafts.remove(0);
        let next = files.disk().operations;
        files.disk().crashes = vec![(next + crash, Moment::After)];

        if is_declined {
            let is_done = found.decline(&files).is_ok();
            assert_eq!(is_done, crash > 3);
        } else {
            recovery::remove(&files, paths.into());
        }

        let left = files.disk().recovery_copies();
        assert!(left.is_empty() || left == ["newest"], "{crash}: {left:?}");
        assert!(!is_declined || !left.is_empty() || files.disk().has_copy("newest"));
    }
}

#[test]
fn copies_have_names_a_writer_can_read() {
    let long = "long ".repeat(60);
    for (path, folder, name) in [
        ("/blog/post.md", "blog, post ", "post 1 (when opened).md"),
        (
            "/blog/a trip/index.md",
            "a trip, index ",
            "index 1 (when opened).md",
        ),
        ("/post.markdown", "post ", "post 1 (when opened).md"),
        (
            "/blog/.draft.md",
            "blog, draft ",
            "draft 1 (when opened).md",
        ),
        (
            "/blog/旅行 2.md",
            "blog, 旅行 2 ",
            "旅行 2 1 (when opened).md",
        ),
        (
            &format!("/{long}/{}.md", "日本".repeat(80)),
            "long long ",
            "日本",
        ),
    ] {
        let app = App::new_draft();
        app.files.disk().drafts.insert(path.into(), OLD.into());
        for id in [1, 2] {
            Draft::open(id, path.into(), &app.files).unwrap();
        }

        let disk = app.files.disk();
        let copies: Vec<&str> = disk.copies().map(|(path, _)| path).collect();
        let [copy] = copies[..] else {
            panic!("{copies:?}");
        };
        let parts: Vec<&str> = copy.split('/').collect();
        assert!(parts[1].starts_with(folder), "{copy}");
        assert!(parts[2].starts_with(name), "{copy}");
        assert!(parts.iter().all(|part| part.len() < 255), "{copy}");
    }
}

#[test]
fn copies_are_numbered_and_never_removed() {
    let mut app = opened(OLD);
    let step = || [Step::Type(1), Step::Reopen];
    for _ in 0..11 {
        app.run(&step()).unwrap();
    }
    let disk = app.files.disk();
    assert_eq!(disk.copies().count(), 12);
    let newest = disk.copies().find(|(path, _)| path.contains("post 12 "));
    assert_eq!(newest.unwrap().1, app.text().as_bytes());
}

#[test]
fn a_draft_is_due_only_when_there_is_something_to_do() {
    let mut app = opened(OLD);
    assert_eq!(app.draft.next_due(), None);
    app.type_key();
    assert_eq!(app.draft.next_due(), Some(app.now + crate::SAVE_PAUSE));
    app.pass(crate::SAVE_PAUSE).unwrap();
    assert_eq!(app.draft.next_due(), None);
    app.step(&Step::Wait(3000)).unwrap();
    assert_eq!(app.draft.next_due(), None);
    assert!(app.draft.next_work(app.now, &Document::new([])).is_none());
}
