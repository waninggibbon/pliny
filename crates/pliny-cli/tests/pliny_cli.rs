#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pliny_doc::{Command as Edit, Document, Outcome, Position, Selection, ViewMode, Viewpoint};

const PASSING: &str = "typing

⟦⟧
> edit.type \"a\"
a⟦⟧
";

fn pliny_cli(arguments: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_pliny-cli"))
        .args(arguments)
        .output()
}

fn error_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn empty_folder(name: &str) -> io::Result<PathBuf> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if folder.exists() {
        fs::remove_dir_all(&folder)?;
    }
    fs::create_dir_all(&folder)?;
    Ok(folder)
}

#[test]
fn every_script_passes() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/scripts");
    let output = pliny_cli(&["scripts", folder]).unwrap();

    assert!(output.status.success(), "{}", error_text(&output));
}

#[test]
fn a_wrong_script_fails() {
    let folder = empty_folder("wrong-scripts").unwrap();
    let file = folder.join("script.txt");
    let path = file.to_str().unwrap();
    fs::write(&file, PASSING).unwrap();
    assert!(pliny_cli(&["scripts", path]).unwrap().status.success());

    for (script, message) in [
        (
            PASSING.replace("a⟦⟧", "b⟦⟧"),
            "line 4: edit.type \"a\" should give",
        ),
        (
            PASSING.replace("a⟦⟧", "⟦⟧a"),
            "line 4: edit.type \"a\" should give",
        ),
        (
            PASSING.replace("a⟦⟧", "⟦a⟧"),
            "line 4: edit.type \"a\" should give",
        ),
        (
            PASSING.replace("edit.type", "edit.typo"),
            "there is no command with this name",
        ),
        (
            format!("{PASSING}> edit.type \"b\"\nac⟦⟧\n"),
            "line 6: edit.type \"b\" should give",
        ),
        (PASSING.replace("a⟦⟧", "a"), "a text needs ⟦ and ⟧"),
        (
            PASSING.replace("a⟦⟧", "a⟦⟧\r"),
            "the file has a carriage return in it",
        ),
        (String::new(), "a script is empty"),
        (
            format!("{PASSING}⟨script⟩\n{}", PASSING.replace("a⟦⟧", "b⟦⟧")),
            "1 failed and 1 passed",
        ),
    ] {
        fs::write(&file, &script).unwrap();
        for path in [path, folder.to_str().unwrap()] {
            let output = pliny_cli(&["scripts", path]).unwrap();
            let error = error_text(&output);
            assert!(!output.status.success(), "this passed:\n{script}");
            assert!(error.contains(message), "{error}\n{script}");
        }
    }
}

#[test]
fn one_wrong_file_fails_the_folder() {
    let folder = empty_folder("one-wrong-file").unwrap();
    fs::write(folder.join("a.txt"), PASSING.replace("a⟦⟧", "b⟦⟧")).unwrap();
    fs::write(folder.join("b.txt"), PASSING).unwrap();

    let output = pliny_cli(&["scripts", folder.to_str().unwrap()]).unwrap();

    assert!(!output.status.success());
    assert!(error_text(&output).contains("1 failed and 1 passed"));
}

#[test]
fn a_folder_without_scripts_fails() {
    let folder = empty_folder("no-scripts").unwrap();
    fs::write(folder.join(".hidden"), PASSING).unwrap();
    let scripts = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/scripts");

    let output = pliny_cli(&["scripts", scripts, folder.to_str().unwrap()]).unwrap();

    assert!(!output.status.success());
    assert!(error_text(&output).contains("has no scripts in it"));
}

#[test]
fn arguments_that_run_nothing_fail() {
    for arguments in [
        &[][..],
        &["scripts"],
        &["scripts", "no-such-file.txt"],
        &["random", "--count", "0"],
        &["random", "--count"],
        &["random", "--seeds", "1"],
        &["random", "--text", "poetry"],
        &["random", "--seed", "18446744073709551615", "--count", "2"],
    ] {
        assert!(
            !pliny_cli(arguments).unwrap().status.success(),
            "{arguments:?}"
        );
    }
    for (text, seed, count) in [
        ("hard", "7", "2"),
        ("prose", "7", "2"),
        ("japanese", "18446744073709551615", "1"),
    ] {
        let arguments = ["random", "--text", text, "--seed", seed, "--count", count];
        let output = pliny_cli(&arguments).unwrap();
        assert!(output.status.success(), "{}", error_text(&output));
        let printed = String::from_utf8(output.stdout).unwrap();
        let passed = format!("{count} sequences of random edits passed.\n");
        assert!(printed.starts_with(&passed), "{printed}");
    }
}

#[test]
fn closed_output_is_an_error_and_not_a_panic() {
    let folder = empty_folder("closed-output").unwrap();
    let passing = folder.join("passing.txt");
    let wrong = folder.join("wrong.txt");
    fs::write(&passing, PASSING).unwrap();
    fs::write(&wrong, PASSING.replace("a⟦⟧", "b⟦⟧")).unwrap();
    let command = |arguments: &[&OsStr]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pliny-cli"));
        command.args(arguments);
        command
    };
    let scripts = OsStr::new("scripts");
    let random = ["random", "--count", "1"].map(OsStr::new);

    for arguments in [&[scripts, passing.as_os_str()][..], &random] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let output = command(arguments).stdout(writer).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(error_text(&output).contains("couldn't print"));
    }
    for arguments in [&[scripts, wrong.as_os_str()][..], &[scripts]] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let output = command(arguments).stderr(writer).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
}

#[cfg(unix)]
#[test]
fn arguments_that_are_not_unicode_are_an_error_and_not_a_panic() {
    use std::os::unix::ffi::OsStrExt as _;

    let invalid = OsStr::from_bytes(b"\xff");
    for arguments in [
        &[invalid][..],
        &[OsStr::new("scripts"), invalid],
        &[OsStr::new("random"), OsStr::new("--seed"), invalid],
        &[OsStr::new("random"), invalid, OsStr::new("1")],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pliny-cli"))
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{}", error_text(&output));
    }
}

/// The difficult markdown files, with their names.
fn markdown_files() -> io::Result<Vec<(String, String)>> {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/markdown");
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        files.push((name, fs::read_to_string(entry.path())?));
    }
    files.sort();
    Ok(files)
}

#[test]
fn git_left_the_markdown_files_alone() {
    for (name, text) in markdown_files().unwrap() {
        let windows = text.matches("\r\n").count();
        let other = text.matches('\n').count() - windows;
        match name.as_str() {
            "empty.md" => assert!(text.is_empty()),
            "mixed-line-endings.md" => {
                assert!(windows > 0 && other > 0);
                assert!(text.matches('\r').count() > windows);
            }
            "byte-order-mark.md" => {
                assert!(text.starts_with('\u{feff}'));
                assert!(windows > 0 && other == 0);
            }
            "windows-line-endings.md" => assert!(windows > 0 && other == 0),
            _ => assert!(windows == 0 && other > 0, "{name}"),
        }
        assert_eq!(
            name == "no-final-newline.md",
            name != "empty.md" && !text.ends_with(['\r', '\n', ' ']),
            "{name}"
        );
    }
}

#[test]
fn markdown_files_come_back_the_same() {
    let files = markdown_files().unwrap();
    assert_eq!(files.len(), 8);
    let texts = || files.iter().map(|(_, text)| text.as_str());
    let mut document = Document::new(texts());
    let saved = |document: &Document| -> Vec<String> {
        (0..files.len())
            .map(|section| document.file_text(section).unwrap())
            .collect()
    };
    assert!(texts().eq(saved(&document)));

    for (section, (name, text)) in files.iter().enumerate() {
        let start = Position { section, offset: 0 };
        let end = Position {
            section,
            offset: document.section_text(section).unwrap().len(),
        };
        let middle = document.next_character(Position {
            section,
            offset: text.floor_char_boundary(end.offset / 2),
        });
        for position in [start, middle.unwrap(), end] {
            let cursor = Selection::cursor(position);
            let mut viewpoint = Viewpoint::new(&document, cursor, ViewMode::Faded);
            let outcome = Edit::Type("typed".into())
                .run(&mut document, &mut viewpoint)
                .unwrap();
            assert_eq!(outcome, Outcome::Done);
            let edited = document.file_text(section).unwrap();
            assert_eq!(edited.replacen("typed", "", 1), *text, "{name}");
            document.undo().unwrap();
            assert!(texts().eq(saved(&document)), "{name}");
        }
    }

    let everything = Selection {
        anchor: Position {
            section: 0,
            offset: 0,
        },
        head: Position {
            section: files.len() - 1,
            offset: document.section_text(files.len() - 1).unwrap().len(),
        },
    };
    let mut viewpoint = Viewpoint::new(&document, everything, ViewMode::Hidden);
    let outcome = Edit::Backspace.run(&mut document, &mut viewpoint).unwrap();
    assert_eq!(outcome, Outcome::Done);
    assert!((0..files.len()).all(|section| document.section_text(section).unwrap().is_empty()));
    document.undo().unwrap();
    assert!(texts().eq(saved(&document)));
}
