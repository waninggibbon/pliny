pub(crate) mod pretend;

use std::{
    fs, panic,
    path::Path,
    time::{Duration, Instant},
};

use fastrand::Rng;
use pliny_doc::Document;

use crate::{
    Asked, Draft, Event, FileAccess as _, FileError, FileSince, Finished, Problem, Recovered,
    SAVE_PAUSE, Theirs, find_recoverable, recovery,
};
use pretend::{ANSWERS, Answer, App, Ask, Crashed, Files, MOMENTS, Moment, POST, Step};

const OLD: &str = "\u{feff}# Post\r\n\r\nOne 👍🏽\r\n";
const THEIRS: &str = "# Post\n\nOne and two\n";
/// The same as bytes, and more that another app writes.
const THEIR_BYTES: Option<&[u8]> = Some(THEIRS.as_bytes());
const OLD_BYTES: Option<&[u8]> = Some(OLD.as_bytes());
const PUT_BACK: Option<&[u8]> = Some(b"# Put back\n");
const NOT_TEXT: Option<&[u8]> = Some(b"caf\xe9\n");

const RANDOM_SESSIONS: u64 = 10_000;

/// Writing sessions that start with an open post, or with a new draft.
fn sessions() -> Vec<(&'static str, bool, Vec<Step>)> {
    use Step::{
        Check, DropEvent, KeepMine, KeepTheirs, Other, OtherDuring, Redo, Reopen, Save, SaveAs,
        Type, Undo, Wait,
    };
    let mut sessions = vec![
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
                Other(THEIR_BYTES),
                Check,
                Wait(1000),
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
                Other(THEIR_BYTES),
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
                Other(THEIR_BYTES),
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
                Other(THEIR_BYTES),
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
                OtherDuring(1, THEIR_BYTES),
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
                Other(THEIR_BYTES),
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
    ];
    let undone_conflict = [
        Type(9),
        Wait(3000),
        Type(1),
        Other(THEIR_BYTES),
        Wait(2000),
        Undo(1),
    ];
    for (name, rest) in [
        ("closing after undoing in a conflict", vec![Reopen]),
        ("undoing in a conflict", vec![KeepTheirs]),
        (
            "undoing in a conflict and looking again",
            vec![Check, Wait(1000), KeepTheirs],
        ),
    ] {
        let steps = undone_conflict.iter().cloned().chain(rest);
        sessions.push((name, true, steps.chain([Type(2), Wait(3000)]).collect()));
    }
    for (name, theirs, rest) in [
        ("a reload over saved text", THEIR_BYTES, vec![Reopen]),
        ("undoing a reload", THEIR_BYTES, vec![Undo(1)]),
        (
            "undoing and redoing a reload",
            THEIR_BYTES,
            vec![Undo(1), Wait(2000), Redo(1)],
        ),
        (
            "a reload that the window drops",
            THEIR_BYTES,
            vec![Type(5), Wait(2000), KeepMine],
        ),
        (
            "a file that comes back with other text",
            None,
            vec![Other(PUT_BACK), Check, Wait(1000), KeepMine],
        ),
        (
            "a file that isn't text any more",
            NOT_TEXT,
            vec![Type(3), Wait(2000), KeepMine],
        ),
    ] {
        let mut steps = vec![Type(9), Wait(3000), Other(theirs)];
        if name.ends_with("drops") {
            steps.push(DropEvent);
        }
        steps.extend([Check, Wait(1000)]);
        steps.extend(rest);
        steps.extend([Type(2), Wait(3000)]);
        sessions.push((name, true, steps));
    }
    sessions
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
    let other = |random: &mut Rng| {
        let texts = [OLD_BYTES, THEIR_BYTES, PUT_BACK, Some(b""), NOT_TEXT, None];
        random.choice(texts).flatten()
    };
    match random.u32(0..if can_fail { 26 } else { 23 }) {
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
        21 => Step::Redo(random.usize(1..12)),
        22 => Step::DropEvent,
        23 | 24 => Step::DraftProblem(problem(random)),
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

fn refused(asked: Asked, problem: Problem) -> Event {
    Event::Refused { asked, problem }
}

fn opened(text: &str) -> App {
    let mut app = App::open(text);
    app.launch().unwrap();
    app
}

/// Opens a post, types in it and lets another app write it before the text is saved.
fn conflicted() -> App {
    let mut app = opened(OLD);
    let steps = [Step::Type(2), Step::Other(THEIR_BYTES), Step::Wait(2000)];
    app.run(&steps).unwrap();
    assert_eq!(app.draft.conflict(), Some(&Theirs::Text(THEIRS.into())));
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
    app.ask(Asked::Close, Draft::close);
    app.step(&Step::Wait(1000)).unwrap();
    app.ask(Asked::CloseWithoutSaving, Draft::close_without_saving);
    app.step(&Step::Wait(1000)).unwrap();
    let full = FileError::DiskFull;
    let events = [
        refused(Asked::Close, Problem::File(full.clone())),
        refused(Asked::CloseWithoutSaving, Problem::Copy(full)),
    ];
    assert_eq!(app.events, events);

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
        app.files.disk().write_as_other(Some(theirs.as_bytes()));
        app.run(&[Step::Check, Step::Wait(1000)]).unwrap();
        assert_eq!(app.events, [Event::Reload(theirs.into())]);
        assert_eq!(app.text(), theirs);

        // Neither Pliny's own save nor the same contents again are a change.
        app.run(&[
            Step::Type(1),
            Step::Wait(3000),
            Step::Check,
            Step::Wait(1000),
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

    app.ask(Asked::Close, Draft::close);
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [refused(Asked::Close, Problem::Conflict)]);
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
    for (step, asked) in [
        (Step::KeepMine, Asked::KeepMine),
        (Step::KeepTheirs, Asked::KeepTheirs),
    ] {
        let mut app = conflicted();
        let mine = app.text();
        app.files.disk().app_problem = Some(FileError::DiskFull);
        app.run(&[step.clone(), Step::Wait(3000)]).unwrap();

        let problem = Problem::Copy(FileError::DiskFull);
        assert_eq!(app.events, [refused(asked, problem)], "{step:?}");
        assert_eq!((app.text(), app.file().unwrap()), (mine, THEIRS.into()));
        assert!(app.draft.conflict().is_some());
    }
}

#[test]
fn a_choice_after_the_conflict_is_over_gets_an_answer() {
    for step in [Step::KeepMine, Step::KeepTheirs] {
        for theirs in [None, OLD_BYTES] {
            // The conflict ends before the choice is made, or while it waits.
            for wait in [1000, 0] {
                let mut app = conflicted();
                app.run(&[Step::Other(theirs), Step::Check, Step::Wait(wait)])
                    .unwrap();
                app.run(&[step.clone(), Step::Wait(3000)]).unwrap();
                assert!(
                    matches!(
                        app.events[..],
                        [Event::Refused {
                            problem: Problem::NoConflict,
                            ..
                        }]
                    ),
                    "{step:?}, {theirs:?}, {wait}: {:?}",
                    app.events
                );
            }
        }
    }
}

#[test]
fn a_conflict_ends_when_both_texts_are_the_same_again() {
    let mut app = conflicted();
    let mine = app.text();
    app.files.disk().write_as_other(Some(mine.as_bytes()));
    app.run(&[Step::Check, Step::Wait(1000)]).unwrap();
    assert_eq!(app.draft.conflict(), None);
    app.check_is_saved();

    let mut app = conflicted();
    app.run(&[Step::Other(OLD_BYTES), Step::Check, Step::Wait(3000)])
        .unwrap();
    assert_eq!(app.draft.conflict(), None);
    app.check_is_saved();
}

#[test]
fn undoing_in_a_conflict_leaves_the_last_save_unsaved() {
    for step in [Step::Check, Step::Reopen, Step::KeepTheirs] {
        let mut app = opened(OLD);
        app.run(&[Step::Type(9), Step::Wait(3000), Step::Type(1)])
            .unwrap();
        app.run(&[Step::Other(THEIR_BYTES), Step::Wait(2000), Step::Undo(1)])
            .unwrap();
        let mine = app.text();
        app.run(&[step.clone(), Step::Wait(1000)]).unwrap();
        let is_kept = app.files.disk().has_copy(&mine);
        assert!(is_kept || app.draft.conflict().is_some(), "{step:?}");
        assert!(is_kept || app.text() == mine, "{step:?}");
    }
}

#[test]
fn a_reload_waits_for_copies_of_both_texts() {
    let mut app = opened(OLD);
    app.run(&[Step::Type(9), Step::Wait(3000)]).unwrap();
    let mine = app.text();
    app.files.disk().app_problem = Some(FileError::DiskFull);
    app.run(&[Step::Other(THEIR_BYTES), Step::Check, Step::Wait(1000)])
        .unwrap();
    assert_eq!((app.text(), app.events.len()), (mine.clone(), 0));
    let problem = Problem::Copy(FileError::DiskFull);
    assert_eq!(app.draft.save_problem(), Some(&problem));

    app.files.disk().app_problem = None;
    app.run(&[Step::KeepTheirs, Step::Wait(1000)]).unwrap();
    assert_eq!(app.text(), THEIRS);
    let disk = app.files.disk();
    assert!(disk.has_copy(&mine) && disk.has_copy(THEIRS));
}

#[test]
fn a_file_that_comes_back_with_other_text_is_a_conflict() {
    let mut app = opened(OLD);
    let steps = [Step::Other(None), Step::Check, Step::Wait(1000)];
    app.run(&steps).unwrap();
    app.run(&[Step::Other(PUT_BACK), Step::Check, Step::Wait(1000)])
        .unwrap();
    assert!(app.draft.conflict().is_some());
    assert_eq!((app.text(), app.events.len()), (OLD.into(), 0));

    let mut app = opened(OLD);
    app.run(&steps).unwrap();
    app.run(&[Step::Other(OLD_BYTES), Step::Check, Step::Wait(1000)])
        .unwrap();
    assert_eq!(app.draft.conflict(), None);
    app.check_is_saved();
}

#[test]
fn the_copy_of_the_opened_draft_is_tried_again_at_every_save() {
    let mut app = App::open(OLD);
    app.files.disk().app_problem = Some(FileError::DiskFull);
    app.launch().unwrap();
    assert_eq!(app.draft.copy_problem(), Some(&FileError::DiskFull));
    app.run(&[Step::Type(1), Step::Wait(3000)]).unwrap();
    assert_eq!(app.file().unwrap(), app.text());

    app.files.disk().app_problem = None;
    app.type_key();
    app.step(&Step::Wait(500)).unwrap();
    app.type_key();
    app.step(&Step::Wait(950)).unwrap();
    app.type_key();
    app.step(&Step::Wait(500)).unwrap();
    assert_eq!(app.draft.recovery_problem(), None);
    assert_eq!(app.draft.copy_problem(), Some(&FileError::DiskFull));

    app.step(&Step::Wait(3000)).unwrap();
    assert_eq!(app.draft.copy_problem(), None);
    assert!(app.files.disk().has_copy(OLD));
}

#[test]
fn a_refused_request_leaves_the_save_due() {
    let asking: [(Asked, Ask); 3] = [
        (Asked::SaveAs, |draft| {
            draft.save_as("/blog/other.md".into(), false);
        }),
        (Asked::Recover, |draft| {
            let recovered = Recovered {
                path: None,
                text: "recovered".into(),
                file: FileSince::NoFile,
                id: 0,
                files: vec![],
            };
            draft.recover(&recovered);
        }),
        (Asked::CloseWithoutSaving, Draft::close_without_saving),
    ];
    for (asked, ask) in asking {
        let mut app = opened(OLD);
        let other = Path::new("/blog/other.md");
        app.files.disk().drafts.insert(other.into(), vec![]);
        app.type_key();
        app.files.disk().app_problem = Some(FileError::DiskFull);
        app.now += SAVE_PAUSE;
        app.ask(asked, ask);
        app.step(&Step::Wait(1500)).unwrap();

        assert!(
            matches!(&app.events[..], [Event::Refused { asked: it, .. }] if *it == asked),
            "{asked:?}: {:?}",
            app.events
        );
        assert_eq!(app.file().unwrap(), app.text(), "{asked:?}");
    }
}

#[test]
fn a_file_that_stops_being_text_can_be_replaced_but_not_taken() {
    for is_unsaved in [false, true] {
        let mut app = opened(OLD);
        app.step(&Step::Type(usize::from(is_unsaved))).unwrap();
        app.run(&[Step::Other(NOT_TEXT), Step::Check, Step::Wait(1000)])
            .unwrap();
        assert_eq!(app.draft.conflict(), Some(&Theirs::NotText));
        assert!(!app.draft.is_saved());
        let mine = app.text();

        app.ask(Asked::Close, Draft::close);
        app.run(&[Step::Wait(1000), Step::KeepTheirs, Step::Wait(1000)])
            .unwrap();
        let not_text = Problem::File(FileError::NotText);
        let events = [
            refused(Asked::Close, Problem::Conflict),
            refused(Asked::KeepTheirs, not_text),
        ];
        assert_eq!(app.events, events);

        app.run(&[Step::KeepMine, Step::Wait(1000)]).unwrap();
        assert_eq!(app.events.last(), Some(&Event::SavedAs));
        assert_eq!(app.text(), mine);
        app.check_is_saved();
        let disk = app.files.disk();
        assert!(disk.copies().any(|(_, bytes)| Some(bytes) == NOT_TEXT));
    }
}

#[test]
fn a_reload_that_the_window_drops_is_a_conflict() {
    for typed in [0, 1] {
        let mut app = opened(OLD);
        let steps = [Step::Other(THEIR_BYTES), Step::DropEvent, Step::Check];
        app.run(&steps).unwrap();
        app.run(&[Step::Wait(1000), Step::Type(typed), Step::Wait(3000)])
            .unwrap();
        assert_eq!(app.events, [Event::Reload(THEIRS.into())]);
        assert_eq!(app.file().unwrap(), THEIRS);
        assert!(app.draft.conflict().is_some());
        assert!(!app.draft.is_saved());
    }
}

#[test]
fn a_draft_says_whether_it_is_saved() {
    let mut app = opened(OLD);
    assert!(app.draft.is_saved());
    app.type_key();
    assert!(!app.draft.is_saved());
    app.step(&Step::Wait(3000)).unwrap();
    assert!(app.draft.is_saved());
    assert!(!conflicted().draft.is_saved());
}

#[test]
fn a_crash_right_after_save_as_has_nothing_to_recover() {
    let mut saved = 0;
    for crash in 0..8 {
        let mut app = App::new_draft();
        app.launch().unwrap();
        app.run(&[Step::Type(5)]).unwrap();
        app.ask(Asked::SaveAs, |draft| draft.save_as(POST.into(), false));
        let next = app.files.disk().operations;
        app.files.disk().crashes = vec![(next + crash, Moment::After)];
        if app.step(&Step::Wait(3000)).is_err() && app.file().is_some() {
            saved += 1;
            let found = find_recoverable(&app.files).drafts;
            assert!(found.is_empty(), "{crash}: {found:?}");
        }
    }
    assert!(saved > 0);
}

#[test]
fn a_refused_save_over_the_own_file_shows_what_changed_there() {
    let mut app = opened(OLD);
    app.files.disk().write_as_other(THEIR_BYTES);
    app.files.disk().app_problem = Some(FileError::DiskFull);
    app.run(&[Step::SaveAs(POST, true), Step::Wait(1000)])
        .unwrap();
    let problem = Problem::Copy(FileError::DiskFull);
    assert_eq!(app.events, [refused(Asked::SaveAs, problem)]);
    assert!(app.draft.conflict().is_some());
    assert!(!app.draft.is_saved());
}

#[test]
fn a_failed_cleanup_waits_for_the_next_change() {
    let mut app = opened(OLD);
    app.run(&[Step::Type(20)]).unwrap();
    assert!(!app.files.disk().recovery_copies().is_empty());
    app.files.disk().app_problem = Some(FileError::ReadOnly);
    app.step(&Step::Wait(3000)).unwrap();
    assert_eq!(app.file().unwrap(), app.text());
    let operations = app.files.disk().operations;
    app.step(&Step::Wait(60_000)).unwrap();
    assert_eq!(app.files.disk().operations, operations);

    app.files.disk().app_problem = None;
    app.run(&[Step::Type(1), Step::Wait(3000)]).unwrap();
    app.check_is_saved();
}

#[test]
fn text_typed_while_the_file_is_read_is_a_conflict() {
    let mut app = opened(OLD);
    app.files.disk().write_as_other(THEIR_BYTES);
    app.draft.check_file();
    app.pass(Duration::ZERO).unwrap();
    app.type_key();
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, []);
    assert!(app.draft.conflict().is_some());
    assert_eq!(app.text(), format!("{OLD}\u{4e00}"));
}

#[test]
fn closing_saves_first() {
    let mut app = opened(OLD);
    app.step(&Step::Type(2)).unwrap();
    app.ask(Asked::Close, Draft::close);
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [Event::Closed]);
    app.check_is_saved();

    let mut app = App::new_draft();
    app.launch().unwrap();
    app.step(&Step::Type(2)).unwrap();
    app.ask(Asked::Close, Draft::close);
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [refused(Asked::Close, Problem::NoFile)]);
    app.ask(Asked::CloseWithoutSaving, Draft::close_without_saving);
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
    app.ask(Asked::Close, Draft::close);
    app.step(&Step::Wait(1000)).unwrap();
    assert_eq!(app.events, [Event::Closed]);
    assert!(app.files.disk().app.is_empty());
}

#[test]
fn saving_over_a_file_needs_the_writers_word() {
    let mut app = App::new_draft();
    app.launch().unwrap();
    app.files.disk().write_as_other(THEIR_BYTES);
    app.run(&[Step::Type(5), Step::SaveAs(POST, false), Step::Wait(3000)])
        .unwrap();
    let exists = Problem::File(FileError::AlreadyExists);
    assert_eq!(app.events, [refused(Asked::SaveAs, exists)]);
    assert_eq!(app.draft.path(), None);
    assert_eq!(app.file().unwrap(), THEIRS);

    app.run(&[Step::SaveAs(POST, true), Step::Wait(3000)])
        .unwrap();
    assert_eq!(app.events.last(), Some(&Event::SavedAs));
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
    files.disk().write_as_other(THEIR_BYTES);
    assert_eq!(found(None), FileSince::Changed);

    let mut app = App::new_draft();
    app.launch().unwrap();
    app.run(&[Step::Type(30)]).unwrap();
    let recovered = find_recoverable(&app.files).drafts.remove(0);
    assert_eq!((recovered.path, recovered.file), (None, FileSince::NoFile));
}

#[test]
fn a_copy_can_be_written_right_before_quitting() {
    use Step::{Save, Type, Undo, Wait};
    let sessions: [(&[Step], bool); 5] = [
        (&[Type(2)], true),
        (&[Type(2), Save, Type(1)], true),
        (&[Type(1), Save, Undo(1)], true),
        (&[Type(2), Wait(3000)], false),
        (&[], false),
    ];
    for is_new in [false, true] {
        for (steps, is_recoverable) in sessions {
            let mut app = App::new_draft();
            if !is_new {
                app = App::open(OLD);
            }
            app.launch().unwrap();
            app.run(steps).unwrap();
            app.draft.record_now(&app.document, &app.files).unwrap();
            let found = find_recoverable(&app.files).drafts;
            let is_expected = !app.text().is_empty() && (is_recoverable || is_new);
            let text = is_expected.then(|| app.text());
            assert_eq!(
                found.first().map(|it| &*it.text),
                text.as_deref(),
                "{steps:?}"
            );
        }
    }

    let mut app = opened(OLD);
    app.step(&Step::Type(1)).unwrap();
    app.files.disk().app_problem = Some(FileError::DiskFull);
    let result = app.draft.record_now(&app.document, &app.files);
    assert_eq!(result, Err(FileError::DiskFull));
}

#[test]
fn a_copy_from_right_before_quitting_goes_once_the_text_is_saved() {
    /// Does work until the draft says whether it could close.
    fn close(app: &mut App, running: Option<Finished>) {
        app.draft.close();
        let mut finished = running;
        loop {
            let event = finished.and_then(|it| app.draft.finish(it, app.now, &app.document));
            if matches!(event, Some(Event::Closed | Event::Refused { .. })) {
                break;
            }
            let work = app.draft.next_work(app.now, &app.document).unwrap();
            finished = Some(work.run(&app.files));
        }
    }

    for (is_saving, types_on, is_changed_elsewhere) in (0..8).map(|it| {
        let is_set = |bit: usize| it & bit != 0;
        (is_set(1), is_set(2), is_set(4))
    }) {
        let mut app = opened(OLD);
        app.type_key();
        let mut running = None;
        if is_saving {
            app.draft.save();
            let work = app.draft.next_work(app.now, &app.document).unwrap();
            running = Some(work.run(&app.files));
        }
        if types_on {
            app.type_key();
        }
        if is_changed_elsewhere {
            app.files.disk().write_as_other(Some(b"theirs"));
        }
        app.draft.record_now(&app.document, &app.files).unwrap();
        let recorded = app.files.disk().recovery_copies();
        assert_eq!(recorded.last(), Some(&app.text()), "a kill now loses it");

        close(&mut app, running);
        let is_in_file = app.file().unwrap() == app.text();
        let recorded = app.files.disk().recovery_copies();
        let was_saved = is_saving && !types_on;
        assert_eq!(is_in_file, !is_changed_elsewhere);
        if is_in_file || was_saved {
            assert_eq!(recorded, [""; 0], "{is_saving} {types_on}");
        } else {
            assert_eq!(recorded.last(), Some(&app.text()));
        }
    }
}

#[test]
fn recovered_text_has_one_copy_after_quitting_again() {
    let recovered_before = |crash: Option<(usize, Moment)>, can_remove: bool| {
        let files = Files::default();
        let copy = recovery::Copy {
            path: None,
            file: None,
            text: "Bread".into(),
        };
        let path = recovery::name(7, 1);
        files.create_app_file(&path, &copy.encode()).unwrap();
        let recovered = find_recoverable(&files).drafts.remove(0);
        let now = Instant::now();
        let mut draft = Draft::from_recovered(8, &recovered, now);
        let document = Document::new(["Bread and salt"]);
        draft.changed(now);
        let next = files.disk().operations;
        files.disk().crashes = Vec::from_iter(crash.map(|(at, moment)| (next + at, moment)));
        files.disk().keeps_app_files = !can_remove;
        let recorded = draft.record_now(&document, &files);
        (recorded, files, draft, document, now)
    };
    for (at, moment) in (0..2).flat_map(|at| MOMENTS.map(|moment| (at, moment))) {
        let (_, files, ..) = recovered_before(Some((at, moment)), true);
        let copies = files.disk().recovery_copies();
        let is_written = (at, moment) >= (0, Moment::After);
        let newest = if is_written {
            "Bread and salt"
        } else {
            "Bread"
        };
        assert_eq!(copies.last().unwrap(), newest, "{at} {moment:?}");
        let is_removed = (at, moment) == (1, Moment::After);
        let count = if is_written && !is_removed { 2 } else { 1 };
        assert_eq!(copies.len(), count, "{at} {moment:?}");
    }

    let (recorded, files, ..) = recovered_before(None, true);
    assert_eq!(recorded, Ok(()));
    assert_eq!(files.disk().recovery_copies(), ["Bread and salt"]);

    let (recorded, files, mut draft, document, now) = recovered_before(None, false);
    assert_eq!(recorded, Ok(()), "the new copy is there");
    assert_eq!(files.disk().recovery_copies().len(), 2);
    files.disk().keeps_app_files = false;
    draft.save_as(POST.into(), false);
    let work = draft.next_work(now, &document).unwrap();
    let event = draft.finish(work.run(&files), now, &document);
    assert_eq!(event, Some(Event::SavedAs));
    assert_eq!(files.disk().recovery_copies(), [""; 0]);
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
