#![cfg_attr(
    test,
    allow(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::string_slice
    )
)]

use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    ffi::OsStr,
    fs,
    process::{Command, ExitCode},
};

use anyhow::{Context as _, Result, bail};
use cargo_metadata::{DependencyKind, Metadata, MetadataCommand};
use spdx::{Expression, ParseMode};

/// Each crate, and the packages it can't depend on, directly or through another package.
///
/// Most async libraries depend on `tokio` or `futures-core`, so those two stand for the rest.
const FORBIDDEN_DEPENDENCIES: &[(&str, &[&str])] = &[
    (
        "pliny-doc",
        &["gpui", "uniffi", "tokio", "futures-core", "pliny-core"],
    ),
    (
        "pliny-theme",
        &["gpui", "uniffi", "pliny-doc", "pliny-core"],
    ),
    ("pliny-core", &["gpui", "uniffi"]),
    ("pliny-editor", &["pliny-core", "pliny-app"]),
    ("pliny-cli", &["gpui"]),
    ("pliny-ffi", &["gpui"]),
    ("pliny-app", &[]),
    ("xtask", &[]),
];

const APPROVED_LICENSES: &[&str] = &[
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "CC0-1.0",
    "ISC",
    "MIT",
    "MPL-2.0",
    "NCSA",
    "Unicode-3.0",
    "Zlib",
];

/// The oldest macOS that the Swift build runs on.
const OLDEST_MACOS: &str = "26.0";

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match arguments.as_slice() {
        ["check"] => check(),
        ["swift"] => build_swift(),
        _ => {
            eprintln!("Usage: cargo xtask <check | swift>");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("\nerror: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn check() -> Result<()> {
    let metadata = MetadataCommand::new()
        .other_options(["--locked", "--all-features"].map(String::from))
        .exec()?;
    let cargo = |arguments: &[&str]| run_cargo(&metadata, arguments);

    let failed: Vec<&str> = [
        run("formatting", || cargo(&["fmt", "--all", "--check"])),
        run("lint settings", || check_lint_settings(&metadata)),
        run("dependency rules", || check_dependency_rules(&metadata)),
        run("licenses", || check_licenses(&metadata)),
        run("lints", || {
            cargo(&[
                "clippy",
                "--locked",
                "--workspace",
                "--all-targets",
                "--all-features",
                "--",
                "--deny=warnings",
            ])
        }),
        run("tests", || {
            cargo(&[
                "test",
                "--locked",
                "--workspace",
                "--all-features",
                "--no-fail-fast",
            ])
        }),
        run("example tests", || {
            cargo(&[
                "test",
                "--locked",
                "--workspace",
                "--examples",
                "--all-features",
                "--no-fail-fast",
            ])
        }),
        run("separate builds", || check_separate_builds(&metadata)),
        run("editor example", || {
            cargo(&[
                "test",
                "--locked",
                "--package=pliny-editor",
                "--example=window",
            ])
        }),
    ]
    .into_iter()
    .flatten()
    .collect();

    if !failed.is_empty() {
        bail!("these checks failed: {}", failed.join(", "));
    }
    println!("\nEvery check passed.");
    Ok(())
}

/// Builds `pliny-ffi` for this Mac, with the Swift that calls it, into `target/swift`.
fn build_swift() -> Result<()> {
    let metadata = MetadataCommand::new()
        .other_options(["--locked".to_string()])
        .exec()?;
    let mut build = cargo(&metadata);
    build
        .args(["rustc", "--locked", "--release", "--package=pliny-ffi"])
        .args(["--lib", "--crate-type=staticlib"])
        .env("MACOSX_DEPLOYMENT_TARGET", OLDEST_MACOS);
    run_command(&mut build)?;

    let library = metadata.target_directory.join("release/libpliny_ffi.a");
    let folder = metadata.target_directory.join("swift");
    uniffi::generate_swift_bindings(uniffi::SwiftBindingsOptions {
        generate_swift_sources: true,
        generate_headers: true,
        generate_modulemap: true,
        source: library.clone(),
        out_dir: folder.clone(),
        xcframework: false,
        module_name: Some("PlinyBridgeFFI".into()),
        modulemap_filename: Some("module.modulemap".into()),
        metadata_no_deps: false,
        link_frameworks: Vec::new(),
        config: None,
    })?;
    fs::copy(&library, folder.join("libpliny_ffi.a"))?;
    println!("{folder}");
    Ok(())
}

/// Returns the name of the check if it fails.
fn run(name: &str, check: impl FnOnce() -> Result<()>) -> Option<&str> {
    println!("\n==> {name}");
    let error = check().err()?;
    eprintln!("{name} failed: {error:#}");
    Some(name)
}

fn cargo(metadata: &Metadata) -> Command {
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.current_dir(&metadata.workspace_root);
    cargo
}

fn run_cargo(metadata: &Metadata, arguments: &[&str]) -> Result<()> {
    run_command(cargo(metadata).args(arguments))
}

fn run_command(command: &mut Command) -> Result<()> {
    let status = command.status().context("couldn't start cargo")?;
    if !status.success() {
        let arguments: Vec<_> = command.get_args().map(OsStr::to_string_lossy).collect();
        bail!("`cargo {}` ended with {status}", arguments.join(" "));
    }
    Ok(())
}

fn fail_on(problems: Vec<String>) -> Result<()> {
    if !problems.is_empty() {
        bail!("\n  {}", problems.join("\n  "));
    }
    Ok(())
}

fn check_lint_settings(metadata: &Metadata) -> Result<()> {
    let mut problems = Vec::new();
    for package in metadata.workspace_packages() {
        let manifest: toml::Table = fs::read_to_string(&package.manifest_path)?.parse()?;
        let uses_workspace_lints = manifest
            .get("lints")
            .and_then(|lints| lints.get("workspace"))
            .and_then(toml::Value::as_bool);
        if uses_workspace_lints != Some(true) {
            problems.push(format!(
                "{} needs `workspace = true` under `[lints]` in its Cargo.toml",
                package.name
            ));
        }
    }
    fail_on(problems)
}

struct Package<'a> {
    name: &'a str,
    dependencies: Vec<Dependency<'a>>,
}

struct Dependency<'a> {
    id: &'a str,
    development_only: bool,
}

type PackagesById<'a> = HashMap<&'a str, Package<'a>>;

fn check_dependency_rules(metadata: &Metadata) -> Result<()> {
    let resolve = metadata
        .resolve
        .as_ref()
        .context("cargo metadata has no dependency graph")?;
    let names: HashMap<_, _> = metadata
        .packages
        .iter()
        .map(|package| (&package.id, package.name.as_str()))
        .collect();
    let mut packages = PackagesById::new();
    for node in &resolve.nodes {
        let dependencies = node.deps.iter().map(|dependency| Dependency {
            id: &dependency.pkg.repr,
            development_only: dependency
                .dep_kinds
                .iter()
                .all(|info| info.kind == DependencyKind::Development),
        });
        packages.insert(
            &node.id.repr,
            Package {
                name: names
                    .get(&node.id)
                    .with_context(|| format!("cargo metadata doesn't describe {}", node.id))?,
                dependencies: dependencies.collect(),
            },
        );
    }

    let mut problems = Vec::new();
    for package in metadata.workspace_packages() {
        if !FORBIDDEN_DEPENDENCIES
            .iter()
            .any(|(name, _)| package.name == *name)
        {
            problems.push(format!(
                "{} needs an entry in FORBIDDEN_DEPENDENCIES in xtask/src/main.rs",
                package.name
            ));
        }
    }
    for (name, forbidden) in FORBIDDEN_DEPENDENCIES {
        let package = metadata
            .workspace_packages()
            .into_iter()
            .find(|package| package.name == *name)
            .with_context(|| format!("there is a rule for {name}, but no crate"))?;
        for forbidden in *forbidden {
            if let Some(path) = path_to(&packages, &package.id.repr, forbidden)? {
                problems.push(format!(
                    "{name} can't depend on {forbidden}: {}",
                    path.join(" -> ")
                ));
            }
        }
    }
    fail_on(problems)
}

/// Finds the shortest chain of dependencies from one package to another, as package names.
///
/// Development dependencies count only for the package at the start, because Cargo ignores
/// everyone else's.
fn path_to<'a>(
    packages: &PackagesById<'a>,
    start: &'a str,
    target: &str,
) -> Result<Option<Vec<&'a str>>> {
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([(start, Vec::new())]);
    while let Some((id, mut path)) = queue.pop_front() {
        let package = packages
            .get(id)
            .with_context(|| format!("the dependency graph has no package {id}"))?;
        path.push(package.name);
        if id != start && package.name == target {
            return Ok(Some(path));
        }
        for dependency in &package.dependencies {
            if dependency.development_only && id != start {
                continue;
            }
            if seen.insert(dependency.id) {
                queue.push_back((dependency.id, path.clone()));
            }
        }
    }
    Ok(None)
}

fn check_licenses(metadata: &Metadata) -> Result<()> {
    let problems = metadata.packages.iter().filter_map(|package| {
        let problem = license_problem(package.license.as_deref())?;
        Some(format!("{} {}: {problem}", package.name, package.version))
    });
    fail_on(problems.collect())
}

fn license_problem(license: Option<&str>) -> Option<String> {
    let Some(license) = license else {
        return Some("doesn't name its license".into());
    };
    // Older packages write "MIT/Apache-2.0", which strict parsing rejects.
    match Expression::parse_mode(license, ParseMode::LAX) {
        Ok(expression) => {
            let approved = expression.evaluate(|requirement| {
                APPROVED_LICENSES.contains(&requirement.to_string().as_str())
            });
            (!approved).then(|| format!("{license} isn't approved"))
        }
        Err(error) => Some(format!("can't read the license {license:?}: {error}")),
    }
}

/// Checks each crate by itself, without development dependencies.
///
/// A build of the whole workspace gives every crate the features that any of them asks for, so
/// it can't show that one of them is missing a feature.
fn check_separate_builds(metadata: &Metadata) -> Result<()> {
    let mut problems = Vec::new();
    for package in metadata.workspace_packages() {
        let argument = format!("--package={}", package.name);
        if let Err(error) = run_cargo(metadata, &["check", "--locked", &argument]) {
            problems.push(error.to_string());
        }
    }
    fail_on(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package<'a>(name: &'a str, dependencies: &[(&'a str, bool)]) -> (&'a str, Package<'a>) {
        let dependencies = dependencies
            .iter()
            .map(|&(id, development_only)| Dependency {
                id,
                development_only,
            })
            .collect();
        (name, Package { name, dependencies })
    }

    #[test]
    fn finds_indirect_dependencies() {
        let packages = PackagesById::from([
            package("start", &[("middle", false)]),
            package("middle", &[("start", true), ("target", false)]),
            package("target", &[]),
        ]);

        assert_eq!(
            path_to(&packages, "start", "target").unwrap(),
            Some(vec!["start", "middle", "target"])
        );
        assert_eq!(path_to(&packages, "target", "start").unwrap(), None);
    }

    #[test]
    fn counts_development_dependencies_only_at_the_start() {
        let packages = PackagesById::from([
            package("start", &[("middle", false)]),
            package("middle", &[("target", true)]),
            package("target", &[]),
        ]);

        assert_eq!(path_to(&packages, "start", "target").unwrap(), None);
        assert_eq!(
            path_to(&packages, "middle", "target").unwrap(),
            Some(vec!["middle", "target"])
        );
    }

    #[test]
    fn reports_a_package_missing_from_the_graph() {
        let packages = PackagesById::from([package("start", &[("missing", false)])]);

        assert!(path_to(&packages, "start", "target").is_err());
        assert!(path_to(&packages, "missing", "target").is_err());
    }

    #[test]
    fn approves_a_license_only_if_an_approved_choice_covers_it() {
        for license in [
            "MIT",
            "MIT/Apache-2.0",
            "Apache-2.0 OR GPL-2.0-only",
            "(MIT OR Apache-2.0) AND NCSA",
        ] {
            assert_eq!(license_problem(Some(license)), None, "{license}");
        }
        for license in [
            "GPL-3.0-only",
            "GPL-3.0-or-later",
            "GPL-3.0",
            "LGPL-2.1-or-later",
            "AGPL-3.0-only",
            "MIT AND GPL-2.0-only",
            "Something else",
        ] {
            assert!(license_problem(Some(license)).is_some(), "{license}");
        }
        assert!(license_problem(None).is_some());
    }
}
