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
    path::Path,
    process::{Command, Output},
};

const PASSING: &str = "typing

⟦⟧
> edit.type \"a\"
a⟦⟧
";

fn error_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// This has to stay the only test in the file. On macOS a new pipe is open to programs that another
// thread starts at that moment, and one that gets the reader keeps the output from being closed.
#[test]
fn closed_output_is_an_error_and_not_a_panic() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("closed-output");
    fs::create_dir_all(&folder).unwrap();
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
