#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

mod check;
mod lines;
mod random;
mod screen;
mod script;
mod search;
mod sweep;

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
};

use anyhow::{Context as _, Result, bail, ensure};
use pliny_core as _;

use crate::{
    check::Tally,
    random::Text,
    script::Script,
    sweep::{Extent, KnownBugs},
};

const USAGE: &str = "\
Usage:
  pliny-cli scripts <file or folder>...
      Run test scripts. In a folder, every file is a script unless its name starts with a dot.
  pliny-cli random [--text hard|prose|japanese] [--seed <number>] [--count <number>]
      Run sequences of random edits, one for each seed counting up from the first. The text is
      hard unless you say otherwise.
      A failure prints a script that repeats it.
  pliny-cli sweep [--part] [--known <file>] [--threads <number>] <file or folder>...
      Try every edit at every place in some drafts, over every selection, and one after another.
      In a folder, every file is a draft, and every folder is a draft with a section for each file.
      With --part, do only the edits that `cargo xtask check` does.
      With --known, leave out the failures of the bugs in a file of scripts, and fail if one of
      those bugs no longer happens.
      Failures print as scripts that repeat them, one for each group that comes down to the same.";

fn main() -> ExitCode {
    let arguments: Vec<OsString> = env::args_os().skip(1).collect();
    let Err(error) = run(&arguments) else {
        return ExitCode::SUCCESS;
    };
    match writeln!(io::stderr(), "error: {error:#}") {
        Ok(()) => ExitCode::from(1),
        Err(_) => ExitCode::from(2),
    }
}

fn run(arguments: &[OsString]) -> Result<()> {
    match arguments.split_first() {
        Some((command, paths)) if command == "scripts" && !paths.is_empty() => run_scripts(paths),
        Some((command, options)) if command == "random" => run_random(options, Script::run),
        Some((command, options)) if command == "sweep" => run_sweep(options),
        _ => bail!("can't read the arguments\n\n{USAGE}"),
    }
}

fn run_scripts(paths: &[OsString]) -> Result<()> {
    let mut passed: usize = 0;
    let mut failed: usize = 0;
    for path in paths {
        let files = find_scripts(Path::new(path))?;
        ensure!(!files.is_empty(), "{} has no scripts in it", path.display());
        for file in files {
            let text = fs::read_to_string(&file)
                .with_context(|| format!("couldn't read {}", file.display()))?;
            let scripts = match script::parse(&text) {
                Ok(scripts) => scripts,
                Err(error) => {
                    writeln!(io::stderr(), "{}: {error:#}\n", file.display())?;
                    failed = failed.saturating_add(1);
                    continue;
                }
            };
            for script in scripts {
                match script.run() {
                    Ok(_) => passed = passed.saturating_add(1),
                    Err(error) => {
                        writeln!(
                            io::stderr(),
                            "{}: {}\n{error:#}\n",
                            file.display(),
                            script.title
                        )?;
                        failed = failed.saturating_add(1);
                    }
                }
            }
        }
    }
    ensure!(failed == 0, "{failed} failed and {passed} passed");
    writeln!(io::stdout(), "{passed} scripts passed.").context("couldn't print the result")
}

fn find_scripts(path: &Path) -> Result<Vec<PathBuf>> {
    let context = || format!("couldn't open {}", path.display());
    if !fs::metadata(path).with_context(context)?.is_dir() {
        return Ok(vec![path.into()]);
    }
    let mut entries = fs::read_dir(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .with_context(context)?;
    entries.sort_by_key(fs::DirEntry::file_name);
    let mut files = Vec::new();
    for entry in entries {
        if !entry.file_name().as_encoded_bytes().starts_with(b".") {
            files.extend(find_scripts(&entry.path())?);
        }
    }
    Ok(files)
}

fn run_random(options: &[OsString], run_script: impl Fn(&Script) -> Result<Tally>) -> Result<()> {
    let mut text = Text::Hard;
    let mut seed: u64 = 0;
    let mut count: u64 = 1000;
    for option in options.chunks(2) {
        match option {
            [name, value] if name == "--text" && value == "hard" => text = Text::Hard,
            [name, value] if name == "--text" && value == "prose" => text = Text::Prose,
            [name, value] if name == "--text" && value == "japanese" => text = Text::Japanese,
            [name, value] if name == "--seed" => seed = parse_number(value)?,
            [name, value] if name == "--count" => count = parse_number(value)?,
            _ => bail!("can't read the arguments\n\n{USAGE}"),
        }
    }
    let after_first = count.checked_sub(1).context("--count must be at least 1")?;
    let last = seed
        .checked_add(after_first)
        .with_context(|| format!("there aren't {count} seeds from {seed} up"))?;
    let tally = match random::run(text, seed..=last, run_script) {
        Ok(tally) => tally,
        Err(failure) => {
            let summary = format!("random edits from seed {} failed", failure.seed);
            write!(io::stdout(), "{}", failure.script).with_context(|| {
                format!("{summary}, and couldn't print the script that repeats it")
            })?;
            return Err(failure
                .error
                .context(format!("{summary}, and the script above repeats it")));
        }
    };
    writeln!(
        io::stdout(),
        "{count} sequences of random edits passed.\n{tally}"
    )
    .context("couldn't print the result")
}

fn run_sweep(options: &[OsString]) -> Result<()> {
    let mut extent = Extent::All;
    let mut known_bugs = KnownBugs::default();
    let mut threads = thread::available_parallelism()?.get();
    let mut paths = Vec::new();
    let mut options = options.iter();
    while let Some(option) = options.next() {
        if option == "--part" {
            extent = Extent::Part;
        } else if option == "--known" {
            let file = options.next().context("--known needs a file")?;
            known_bugs = KnownBugs::read(Path::new(file))?;
        } else if option == "--threads" {
            let number = options.next().context("--threads needs a number")?;
            threads = parse_number(number)?.try_into()?;
        } else {
            paths.extend(find_drafts(Path::new(option))?);
        }
    }
    ensure!(!paths.is_empty(), "there are no drafts\n\n{USAGE}");
    let drafts = paths.iter().map(|path| sweep::read_draft(path));
    let drafts = drafts.collect::<Result<Vec<_>>>()?;
    let report = sweep::run(&drafts, extent, &known_bugs, threads)?;
    if report.has_failures() {
        write!(io::stdout(), "{}", report.scripts()).context("couldn't print the scripts")?;
        bail!("{report}");
    }
    writeln!(io::stdout(), "{report}").context("couldn't print the result")
}

fn find_drafts(path: &Path) -> Result<Vec<PathBuf>> {
    let context = || format!("couldn't open {}", path.display());
    if !fs::metadata(path).with_context(context)?.is_dir() {
        return Ok(vec![path.into()]);
    }
    let entries = fs::read_dir(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .with_context(context)?;
    let paths = entries.iter().map(fs::DirEntry::path);
    let is_draft = |path: &PathBuf| {
        path.file_name()
            .is_some_and(|name| !name.as_encoded_bytes().starts_with(b"."))
    };
    let mut paths: Vec<PathBuf> = paths.filter(is_draft).collect();
    paths.sort();
    Ok(paths)
}

fn parse_number(value: &OsStr) -> Result<u64> {
    value
        .to_str()
        .and_then(|value| value.parse().ok())
        .with_context(|| format!("{} isn't a whole number", value.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_random_failure_is_an_error() {
        let options = ["--seed", "3", "--count", "2"].map(OsString::from);

        let error = run_random(&options, |_| bail!("broken")).unwrap_err();

        let error = format!("{error:#}");
        assert!(error.contains("seed 3 failed"), "{error}");
        assert!(error.contains("broken"), "{error}");
    }
}
