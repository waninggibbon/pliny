#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

mod random;
mod script;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context as _, Result, bail, ensure};
use pliny_core as _;

const USAGE: &str = "\
Usage:
  pliny-cli scripts <file or folder>...
      Run test scripts. In a folder, every file is a script unless its name starts with a dot.
  pliny-cli random [--seed <number>] [--count <number>]
      Run sequences of random edits, one for each seed counting up from the first.
      A failure prints a script that repeats it.";

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[String]) -> Result<()> {
    match arguments.split_first() {
        Some((command, paths)) if command == "scripts" && !paths.is_empty() => run_scripts(paths),
        Some((command, options)) if command == "random" => run_random(options),
        _ => bail!("can't read the arguments\n\n{USAGE}"),
    }
}

fn run_scripts(paths: &[String]) -> Result<()> {
    let mut passed: usize = 0;
    let mut failed: usize = 0;
    for path in paths {
        let files = find_scripts(Path::new(path))?;
        ensure!(!files.is_empty(), "{path} has no scripts in it");
        for file in files {
            let text = fs::read_to_string(&file)
                .with_context(|| format!("couldn't read {}", file.display()))?;
            let scripts = match script::parse(&text) {
                Ok(scripts) => scripts,
                Err(error) => {
                    eprintln!("{}: {error:#}\n", file.display());
                    failed = failed.saturating_add(1);
                    continue;
                }
            };
            for script in scripts {
                match script.run() {
                    Ok(()) => passed = passed.saturating_add(1),
                    Err(error) => {
                        eprintln!("{}: {}\n{error:#}\n", file.display(), script.title);
                        failed = failed.saturating_add(1);
                    }
                }
            }
        }
    }
    ensure!(failed == 0, "{failed} failed and {passed} passed");
    println!("{passed} scripts passed.");
    Ok(())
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

fn run_random(options: &[String]) -> Result<()> {
    let mut seed: u64 = 0;
    let mut count: usize = 1000;
    for option in options.chunks(2) {
        match option {
            [name, value] if name == "--seed" => {
                seed = value
                    .parse()
                    .with_context(|| format!("{value} isn't a seed"))?;
            }
            [name, value] if name == "--count" => {
                count = value
                    .parse()
                    .with_context(|| format!("{value} isn't a count"))?;
            }
            _ => bail!("can't read the arguments\n\n{USAGE}"),
        }
    }
    ensure!(count > 0, "--count must be at least 1");
    if let Err(failure) = random::run((seed..=u64::MAX).take(count)) {
        print!("{}", failure.script);
        return Err(failure.error.context(format!(
            "random edits from seed {} failed, and the script above repeats it",
            failure.seed
        )));
    }
    println!("{count} sequences of random edits passed.");
    Ok(())
}
