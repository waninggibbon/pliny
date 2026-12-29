use std::{
    fmt,
    path::{Path, PathBuf},
};

use pliny_doc::ViewMode;
use pliny_theme::{Appearance, Column, Face, LineSpacing, Planet, Reading, Side, TextSize, Theme};

use crate::{
    FileAccess, FileError,
    numbered::{NumberedFiles, SavedFileProblem, Store, read_path, write_path},
    recovery::fingerprint,
};

const FILES: NumberedFiles = NumberedFiles {
    folder: "settings",
    extension: ".settings",
    first_words: "pliny settings ",
    version: "1",
};

/// What Pliny remembers for all drafts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    pub reading: Reading,
    /// Whether a new tab shows the markdown symbols.
    pub mode: ViewMode,
    pub window: Option<WindowPlace>,
    /// The folders whose drafts are in the sidebar, from the top down.
    pub folders: Vec<PathBuf>,
    pub is_sidebar_hidden: bool,
}

/// Where the window was. All numbers are in pixels that don't depend on the screen's scale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowPlace {
    /// From the left edge of the display.
    pub left: i32,
    /// From the top edge of the display.
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// The system's id for the display, or nothing if it has none.
    pub display: String,
}

impl WindowPlace {
    fn read(text: &str) -> Option<Self> {
        let mut parts = text.splitn(5, ' ');
        Some(Self {
            left: parts.next()?.parse().ok()?,
            top: parts.next()?.parse().ok()?,
            width: parts.next()?.parse().ok()?,
            height: parts.next()?.parse().ok()?,
            display: parts.next()?.into(),
        })
    }
}

impl fmt::Display for WindowPlace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            left,
            top,
            width,
            height,
            display,
        } = self;
        write!(formatter, "{left} {top} {width} {height} {display}")
    }
}

/// How one setting is written. One that isn't in the file keeps its default.
struct Setting {
    name: &'static str,
    /// Each value gets a line of its own. There are none if there's nothing to remember.
    write: fn(&Settings) -> Vec<String>,
    /// Returns nothing if the value isn't one that this Pliny knows.
    read: fn(&mut Settings, &str) -> Option<()>,
}

const HIDDEN: &str = "hidden";
const FADED: &str = "faded";

const SETTINGS: [Setting; 11] = [
    Setting {
        name: "appearance",
        write: |settings| vec![settings.theme.appearance.name().into()],
        read: |settings, value| {
            settings.theme.appearance = named(Appearance::ALL, Appearance::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "planet",
        write: |settings| vec![settings.theme.planet.name().into()],
        read: |settings, value| {
            settings.theme.planet = named(Planet::ALL, Planet::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "side of Terra",
        write: |settings| vec![settings.theme.side.name().into()],
        read: |settings, value| {
            settings.theme.side = named(Side::ALL, Side::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "window",
        write: |settings| settings.window.iter().map(WindowPlace::to_string).collect(),
        read: |settings, value| {
            settings.window = Some(WindowPlace::read(value)?);
            Some(())
        },
    },
    Setting {
        name: "folder",
        write: |settings| settings.folders.iter().map(|it| write_path(it)).collect(),
        read: |settings, value| {
            let folder = read_path(value)?;
            if !settings.folders.contains(&folder) {
                settings.folders.push(folder);
            }
            Some(())
        },
    },
    Setting {
        name: "sidebar",
        write: |settings| {
            settings
                .is_sidebar_hidden
                .then(|| HIDDEN.into())
                .into_iter()
                .collect()
        },
        read: |settings, value| {
            settings.is_sidebar_hidden = (value == HIDDEN).then_some(true)?;
            Some(())
        },
    },
    Setting {
        name: "reading font",
        write: |settings| unless_default(settings.reading.face, |face| face.name().into()),
        read: |settings, value| {
            settings.reading.face = named(Face::ALL, Face::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "text size",
        write: |settings| unless_default(settings.reading.size, |size| size.get().to_string()),
        read: |settings, value| {
            settings.reading.size = TextSize::new(value.parse().ok()?)?;
            Some(())
        },
    },
    Setting {
        name: "line spacing",
        write: |settings| {
            unless_default(settings.reading.line_spacing, |spacing| {
                spacing.name().into()
            })
        },
        read: |settings, value| {
            settings.reading.line_spacing = named(LineSpacing::ALL, LineSpacing::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "column",
        write: |settings| unless_default(settings.reading.column, |column| column.name().into()),
        read: |settings, value| {
            settings.reading.column = named(Column::ALL, Column::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "symbols",
        write: |settings| {
            (settings.mode == ViewMode::Faded)
                .then(|| FADED.into())
                .into_iter()
                .collect()
        },
        read: |settings, value| {
            settings.mode = (value == FADED).then_some(ViewMode::Faded)?;
            Some(())
        },
    },
];

fn unless_default<T: Default + PartialEq>(value: T, write: fn(T) -> String) -> Vec<String> {
    if value == T::default() {
        Vec::new()
    } else {
        vec![write(value)]
    }
}

fn named<T: Copy, const N: usize>(all: [T; N], name: fn(T) -> &'static str, it: &str) -> Option<T> {
    all.into_iter().find(|choice| name(*choice) == it)
}

/// The settings to start with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundSettings {
    /// The newest that can be read, or the defaults.
    pub settings: Settings,
    /// Why there are newer ones that can't be read, if there are.
    pub problem: Option<SavedFileProblem>,
}

pub fn find_settings(files: &dyn FileAccess) -> FoundSettings {
    let (found, problem) = FILES.newest(&Store::AppFolder, files, Settings::read);
    FoundSettings {
        settings: found.unwrap_or_default(),
        problem,
    }
}

impl Settings {
    /// Writes a new file and then removes the older ones. Two of these can't run at the same time.
    pub fn save(&self, files: &dyn FileAccess) -> Result<(), FileError> {
        FILES.save(&Store::AppFolder, files, &self.lines(), Self::read)
    }

    fn lines(&self) -> String {
        let lines = SETTINGS.iter().flat_map(|it| {
            let values = (it.write)(self).into_iter();
            values.map(|value| format!("{}: {value}\n", it.name))
        });
        lines.collect()
    }

    fn read(lines: &str) -> Option<Self> {
        let mut settings = Self::default();
        for line in lines.split_terminator('\n') {
            settings.read_line(line)?;
        }
        Some(settings)
    }

    fn read_line(&mut self, line: &str) -> Option<()> {
        let (name, value) = line.split_once(": ")?;
        let setting = SETTINGS.iter().find(|setting| setting.name == name)?;
        (setting.read)(self, value)
    }
}

const PROJECT_FILES: NumberedFiles = NumberedFiles {
    folder: "settings",
    extension: ".settings",
    first_words: "pliny project settings ",
    version: "1",
};

const SUBSTITUTIONS: &str = "smart quotes and text replacement: off";

/// What Pliny remembers for one project. It goes with the project's drafts, except in a git
/// repository, where Pliny keeps it in the app folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectSettings {
    /// Whether the system's smart quotes and text replacements apply to the project's drafts.
    pub substitutes_text: bool,
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            substitutes_text: true,
        }
    }
}

/// The settings of the project in a folder: the newest that can be read or else the defaults, and
/// why there are newer ones that can't be read, if there are.
pub fn find_project_settings(
    files: &dyn FileAccess,
    project: &Path,
) -> (ProjectSettings, Option<SavedFileProblem>) {
    let store = match project_store(files, project) {
        Ok(store) => store,
        Err(error) => {
            return (
                ProjectSettings::default(),
                Some(SavedFileProblem::File(error)),
            );
        }
    };
    let (found, problem) = PROJECT_FILES.newest(&store, files, ProjectSettings::read);
    (found.unwrap_or_default(), problem)
}

impl ProjectSettings {
    /// Writes a new file and then removes the older ones. Two of these can't run at the same time.
    pub fn save(&self, files: &dyn FileAccess, project: &Path) -> Result<(), FileError> {
        let store = project_store(files, project)?;
        PROJECT_FILES.save(&store, files, &self.lines(), Self::read)
    }

    fn lines(&self) -> String {
        if self.substitutes_text {
            String::new()
        } else {
            format!("{SUBSTITUTIONS}\n")
        }
    }

    fn read(lines: &str) -> Option<Self> {
        let mut settings = Self::default();
        for line in lines.split_terminator('\n') {
            if line != SUBSTITUTIONS {
                return None;
            }
            settings.substitutes_text = false;
        }
        Some(settings)
    }
}

/// A git repository must hold nothing of Pliny's, so its project's data goes in the app folder,
/// under a name that comes from the folder's path.
fn project_store<'a>(files: &dyn FileAccess, project: &'a Path) -> Result<Store<'a>, FileError> {
    Ok(if files.is_in_git_repository(project)? {
        store_outside(project)
    } else {
        Store::Project(project)
    })
}

fn store_outside(project: &Path) -> Store<'static> {
    let name = fingerprint(write_path(project).as_bytes());
    Store::InAppFolder(format!("projects/{name:016x}/"))
}

/// Gives the settings of the project that was in `from` to the one in `to`, after the folder got
/// that path. Settings in the folder itself went with it, so this is only for a git repository.
/// A crash leaves them under the old path, the new one or both.
pub(crate) fn follow_rename(
    files: &dyn FileAccess,
    from: &Path,
    to: &Path,
) -> Result<(), FileError> {
    if !files.is_in_git_repository(to)? {
        return Ok(());
    }
    let old = store_outside(from);
    // Settings that can't be read stay where they are, as they do when newer ones are saved.
    let (found, _) = PROJECT_FILES.newest(&old, files, ProjectSettings::read);
    let Some(settings) = found else {
        return Ok(());
    };
    settings.save(files, to)?;
    PROJECT_FILES.remove(&old, files, ProjectSettings::read)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::pretend::{Files, MOMENTS};

    fn every_theme() -> impl Iterator<Item = Settings> {
        Appearance::ALL.into_iter().flat_map(|appearance| {
            Planet::ALL.into_iter().flat_map(move |planet| {
                Side::ALL.into_iter().map(move |side| Settings {
                    theme: Theme {
                        appearance,
                        planet,
                        side,
                    },
                    ..Settings::default()
                })
            })
        })
    }

    fn dark_mars() -> Settings {
        Settings {
            theme: Theme {
                appearance: Appearance::Dark,
                planet: Planet::Mars,
                side: Side::Land,
            },
            ..Settings::default()
        }
    }

    fn with_window() -> Settings {
        Settings {
            window: Some(WindowPlace {
                left: -40,
                top: 25,
                width: 1080,
                height: 820,
                display: "37D8832A-2D66-02CA-B9F7-8F30A301B230".into(),
            }),
            ..dark_mars()
        }
    }

    fn with_sidebar() -> Settings {
        Settings {
            folders: vec!["/blog/two\nlines, 日本語 \r".into()],
            is_sidebar_hidden: true,
            ..dark_mars()
        }
    }

    fn with_two_folders() -> Settings {
        Settings {
            folders: vec!["/notes".into(), "/blog/two\nlines, 日本語 \r".into()],
            ..dark_mars()
        }
    }

    fn with_reading() -> Settings {
        Settings {
            reading: Reading {
                face: Face::Typewriter,
                size: TextSize::LARGEST,
                line_spacing: LineSpacing::Open,
                column: Column::Wide,
            },
            mode: ViewMode::Faded,
            ..dark_mars()
        }
    }

    fn every_reading() -> impl Iterator<Item = Settings> {
        let sizes = TextSize::SMALLEST.get()..=TextSize::LARGEST.get();
        let faces = Face::ALL.map(|face| Reading {
            face,
            ..Reading::default()
        });
        let sizes = sizes.map(|size| Reading {
            size: TextSize::new(size).unwrap(),
            ..Reading::default()
        });
        let spacings = LineSpacing::ALL.map(|line_spacing| Reading {
            line_spacing,
            ..Reading::default()
        });
        let columns = Column::ALL.map(|column| Reading {
            column,
            ..Reading::default()
        });
        let readings = faces.into_iter().chain(sizes).chain(spacings);
        readings.chain(columns).map(|reading| Settings {
            reading,
            ..Settings::default()
        })
    }

    fn found(settings: Settings, problem: Option<SavedFileProblem>) -> FoundSettings {
        FoundSettings { settings, problem }
    }

    #[test]
    fn settings_come_back_as_they_were() {
        let files = Files::default();
        assert_eq!(find_settings(&files), FoundSettings::default());
        let mut without_display = with_window();
        if let Some(window) = &mut without_display.window {
            window.display.clear();
        }
        let others = [
            with_window(),
            without_display,
            with_sidebar(),
            with_two_folders(),
            with_reading(),
        ];
        for settings in every_theme().chain(every_reading()).chain(others) {
            settings.save(&files).unwrap();
            assert_eq!(find_settings(&files), found(settings, None));
            assert_eq!(files.disk().app.len(), 1, "older ones go");
        }
    }

    /// A change to one of these words would lose what's saved.
    #[test]
    fn settings_have_the_same_words_in_every_version() {
        let words =
            |settings: Settings| String::from_utf8(FILES.encode(&settings.lines())).unwrap();
        assert_eq!(
            words(dark_mars()),
            "pliny settings 1\n44d4b14ea5301117\nappearance: Dark\nplanet: Mars\nside of Terra: Land\n"
        );
        assert_eq!(
            words(Settings::default()),
            "pliny settings 1\n84d0ee530e0b6072\nappearance: Match System\nplanet: Terra\n\
             side of Terra: Sea\n"
        );
        let with_window = words(with_window());
        let window = "\nwindow: -40 25 1080 820 37D8832A-2D66-02CA-B9F7-8F30A301B230\n";
        assert!(with_window.ends_with(window), "{with_window}");
        let with_sidebar = words(with_sidebar());
        let sidebar = "\nfolder: /blog/two\\nlines, 日本語 \r\nsidebar: hidden\n";
        assert!(with_sidebar.ends_with(sidebar), "{with_sidebar}");
        let with_two_folders = words(with_two_folders());
        let folders = "\nfolder: /notes\nfolder: /blog/two\\nlines, 日本語 \r\n";
        assert!(with_two_folders.ends_with(folders), "{with_two_folders}");
        let with_reading = words(with_reading());
        let reading = "\nreading font: Typewriter\ntext size: 26\nline spacing: Open\n\
                       column: Wide\nsymbols: faded\n";
        assert!(with_reading.ends_with(reading), "{with_reading}");
    }

    #[test]
    fn a_file_without_some_settings_leaves_them_at_their_defaults() {
        let files = Files::default();
        let lines = "planet: Pluto\n";
        let checksum = fingerprint(lines.as_bytes());
        let text = format!("pliny settings 1\n{checksum:016x}\n{lines}");
        files.disk().app.insert(FILES.path(1), text.into());
        let mut settings = Settings::default();
        settings.theme.planet = Planet::Pluto;
        assert_eq!(find_settings(&files), found(settings, None));
    }

    /// The settings of a Pliny whose sidebar had one folder.
    #[test]
    fn one_folder_from_an_older_pliny_is_a_list_of_one() {
        let files = Files::default();
        let lines = "appearance: Dark\nplanet: Mars\nside of Terra: Land\nfolder: /blog\n";
        let checksum = fingerprint(lines.as_bytes());
        let text = format!("pliny settings 1\n{checksum:016x}\n{lines}");
        files.disk().app.insert(FILES.path(1), text.into());
        let settings = Settings {
            folders: vec!["/blog".into()],
            ..dark_mars()
        };
        assert_eq!(find_settings(&files), found(settings.clone(), None));
        assert_eq!(
            String::from_utf8(FILES.encode(&settings.lines())).unwrap(),
            { format!("pliny settings 1\n{checksum:016x}\n{lines}") }
        );
    }

    #[test]
    fn a_folder_that_is_listed_twice_counts_once() {
        let files = Files::default();
        let lines = "folder: /blog\nfolder: /notes\nfolder: /blog\n";
        let checksum = fingerprint(lines.as_bytes());
        let text = format!("pliny settings 1\n{checksum:016x}\n{lines}");
        files.disk().app.insert(FILES.path(1), text.into());
        let settings = Settings {
            folders: vec!["/blog".into(), "/notes".into()],
            ..Settings::default()
        };
        assert_eq!(find_settings(&files), found(settings, None));
    }

    #[test]
    fn a_file_that_cannot_be_read_gives_defaults_and_stays() {
        let good = FILES.encode(&dark_mars().lines());
        let mut cases: Vec<(Vec<u8>, SavedFileProblem)> = Vec::new();
        for length in 0..good.len() {
            cases.push((good[..length].to_vec(), SavedFileProblem::Damaged));
        }
        let unknown = "planet: Vulcan\n";
        let unknown_name = "moon: Titan\n";
        let unknown_window = "window: 40 25 wide 820 \n";
        let unknown_sidebar = "sidebar: right\n";
        let unknown_folder = "folder: /a\\b\n";
        for lines in [
            "text size: 27\n",
            "text size: large\n",
            "reading font: Script\n",
            "line spacing: Double\n",
            "column: 620\n",
            "symbols: shown\n",
            unknown,
            unknown_name,
            unknown_window,
            unknown_sidebar,
            unknown_folder,
        ] {
            let checksum = fingerprint(lines.as_bytes());
            let text = format!("pliny settings 1\n{checksum:016x}\n{lines}");
            cases.push((text.into(), SavedFileProblem::Newer));
        }
        cases.push((
            b"pliny settings 2\nanything".into(),
            SavedFileProblem::Newer,
        ));
        cases.push((b"\xff\xfe".into(), SavedFileProblem::Damaged));
        for (contents, problem) in cases {
            let files = Files::default();
            files.disk().app.insert(FILES.path(7), contents.clone());
            let expected = found(Settings::default(), Some(problem));
            assert_eq!(find_settings(&files), expected, "{contents:?}");

            for _ in 0..2 {
                dark_mars().save(&files).unwrap();
            }
            assert_eq!(find_settings(&files), found(dark_mars(), None));
            assert_eq!(files.disk().app.get(&FILES.path(7)), Some(&contents));
            assert_eq!(files.disk().app.len(), 2);
        }
    }

    #[test]
    fn older_settings_count_if_the_newest_are_damaged() {
        let files = Files::default();
        dark_mars().save(&files).unwrap();
        files.disk().app.insert(FILES.path(2), b"pliny".into());
        let expected = found(dark_mars(), Some(SavedFileProblem::Damaged));
        assert_eq!(find_settings(&files), expected);
    }

    #[test]
    fn a_problem_with_the_folder_is_reported() {
        let files = Files::default();
        dark_mars().save(&files).unwrap();
        files.disk().app_problem = Some(FileError::DiskFull);
        let problem = SavedFileProblem::File(FileError::DiskFull);
        assert_eq!(
            find_settings(&files),
            found(Settings::default(), Some(problem))
        );
        let saved = Settings::default().save(&files);
        assert_eq!(saved, Err(FileError::DiskFull));
        files.disk().app_problem = None;
        assert_eq!(find_settings(&files), found(dark_mars(), None));
    }

    #[test]
    fn a_crash_leaves_the_old_settings_or_the_new_ones() {
        for step in 0..6 {
            for moment in MOMENTS {
                let files = Files::default();
                dark_mars().save(&files).unwrap();
                let crash = files.disk().operations + step;
                files.disk().crashes = vec![(crash, moment)];
                let new = Settings::default();
                let is_saved = new.save(&files).is_ok();
                let app = files.disk().app.clone();
                let after = Files::default();
                after.disk().app = app;
                let found = find_settings(&after).settings;
                assert!(found == dark_mars() || found == new);
                assert!(!is_saved || found == new, "{step} {moment:?}");
            }
        }
    }

    #[test]
    fn project_settings_go_in_the_project() {
        let files = Files::default();
        let project = Path::new("/blog");
        assert_eq!(
            find_project_settings(&files, project),
            (ProjectSettings::default(), None)
        );
        let off = ProjectSettings {
            substitutes_text: false,
        };
        for settings in [off, ProjectSettings::default(), off] {
            settings.save(&files, project).unwrap();
            assert_eq!(find_project_settings(&files, project), (settings, None));
            let elsewhere = find_project_settings(&files, Path::new("/notes"));
            assert_eq!(elsewhere, (ProjectSettings::default(), None));
        }
        let disk = files.disk();
        let saved: Vec<&PathBuf> = disk.project.keys().collect();
        assert_eq!(saved, [Path::new("/blog/.pliny/settings/3.settings")]);
        assert!(disk.app.is_empty());
    }

    #[test]
    fn a_git_repository_holds_no_project_settings() {
        let files = Files::default();
        files.disk().repositories.insert("/code".into());
        let project = Path::new("/code/docs");
        let off = ProjectSettings {
            substitutes_text: false,
        };
        off.save(&files, project).unwrap();
        assert_eq!(find_project_settings(&files, project), (off, None));
        assert_eq!(
            find_project_settings(&files, Path::new("/code")),
            (ProjectSettings::default(), None)
        );
        let disk = files.disk();
        assert!(disk.project.is_empty());
        let saved: Vec<&String> = disk.app.keys().collect();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].starts_with("projects/"), "{saved:?}");
        assert!(saved[0].ends_with("/settings/1.settings"), "{saved:?}");
    }

    /// A change to these words would lose what's saved.
    #[test]
    fn project_settings_have_the_same_words_in_every_version() {
        let off = ProjectSettings {
            substitutes_text: false,
        };
        let words = String::from_utf8(PROJECT_FILES.encode(&off.lines())).unwrap();
        assert!(words.starts_with("pliny project settings 1\n"), "{words}");
        assert!(
            words.ends_with("\nsmart quotes and text replacement: off\n"),
            "{words}"
        );
    }

    #[test]
    fn project_settings_that_cannot_be_read_give_defaults() {
        let files = Files::default();
        let project = Path::new("/blog");
        let lines = "smart quotes: off\n";
        let checksum = fingerprint(lines.as_bytes());
        let text = format!("pliny project settings 1\n{checksum:016x}\n{lines}");
        let path = |number| format!("settings/{number}.settings");
        files
            .create_project_file(project, &path(4), text.as_bytes())
            .unwrap();
        let expected = (ProjectSettings::default(), Some(SavedFileProblem::Newer));
        assert_eq!(find_project_settings(&files, project), expected);
        files
            .create_project_file(project, &path(5), b"pliny")
            .unwrap();
        let expected = (ProjectSettings::default(), Some(SavedFileProblem::Damaged));
        assert_eq!(find_project_settings(&files, project), expected);
    }

    #[test]
    fn a_project_whose_repository_cannot_be_looked_for_keeps_its_settings_out() {
        let files = Files::default();
        files.disk().git_problem = Some(FileError::NoPermission);
        let project = Path::new("/code/docs");
        let expected = (
            ProjectSettings::default(),
            Some(SavedFileProblem::File(FileError::NoPermission)),
        );
        assert_eq!(find_project_settings(&files, project), expected);
        let off = ProjectSettings {
            substitutes_text: false,
        };
        assert_eq!(off.save(&files, project), Err(FileError::NoPermission));
        let disk = files.disk();
        assert!(disk.project.is_empty() && disk.app.is_empty());
    }
}
