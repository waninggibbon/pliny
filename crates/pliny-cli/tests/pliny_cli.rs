#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output},
};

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
    ] {
        assert!(
            !pliny_cli(arguments).unwrap().status.success(),
            "{arguments:?}"
        );
    }
    assert!(
        pliny_cli(&["random", "--seed", "7", "--count", "2"])
            .unwrap()
            .status
            .success()
    );
}
