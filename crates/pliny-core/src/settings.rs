use std::fmt;

use pliny_theme::{Appearance, Planet, Side, Theme};

use crate::{
    FileAccess, FileError,
    recovery::{fingerprint, remove},
};

const FOLDER: &str = "settings";
const EXTENSION: &str = ".settings";
const FIRST_WORDS: &str = "pliny settings ";
const VERSION: &str = "1";

/// What Pliny remembers for all drafts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    pub window: Option<WindowPlace>,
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
    /// Returns nothing if there's nothing to remember.
    write: fn(&Settings) -> Option<String>,
    /// Returns nothing if the value isn't one that this Pliny knows.
    read: fn(&mut Settings, &str) -> Option<()>,
}

const SETTINGS: [Setting; 4] = [
    Setting {
        name: "appearance",
        write: |settings| Some(settings.theme.appearance.name().into()),
        read: |settings, value| {
            settings.theme.appearance = named(Appearance::ALL, Appearance::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "planet",
        write: |settings| Some(settings.theme.planet.name().into()),
        read: |settings, value| {
            settings.theme.planet = named(Planet::ALL, Planet::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "side of Terra",
        write: |settings| Some(settings.theme.side.name().into()),
        read: |settings, value| {
            settings.theme.side = named(Side::ALL, Side::name, value)?;
            Some(())
        },
    },
    Setting {
        name: "window",
        write: |settings| settings.window.as_ref().map(WindowPlace::to_string),
        read: |settings, value| {
            settings.window = Some(WindowPlace::read(value)?);
            Some(())
        },
    },
];

fn named<T: Copy, const N: usize>(all: [T; N], name: fn(T) -> &'static str, it: &str) -> Option<T> {
    all.into_iter().find(|choice| name(*choice) == it)
}

/// Why some saved settings can't be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsProblem {
    File(FileError),
    Damaged,
    /// They have something in them that this Pliny doesn't know.
    Newer,
}

impl fmt::Display for SettingsProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => error.fmt(formatter),
            Self::Damaged => formatter.write_str("the file is damaged"),
            Self::Newer => formatter.write_str("they're from a newer Pliny"),
        }
    }
}

/// The settings to start with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundSettings {
    /// The newest that can be read, or the defaults.
    pub settings: Settings,
    /// Why there are newer ones that can't be read, if there are.
    pub problem: Option<SettingsProblem>,
}

pub fn find_settings(files: &dyn FileAccess) -> FoundSettings {
    let mut found = FoundSettings::default();
    let numbers = match numbers(files) {
        Ok(numbers) => numbers,
        Err(error) => {
            found.problem = Some(SettingsProblem::File(error));
            return found;
        }
    };
    for number in numbers.into_iter().rev() {
        match read(files, &path(number)) {
            Ok(settings) => {
                found.settings = settings;
                break;
            }
            Err(problem) => {
                found.problem.get_or_insert(problem);
            }
        }
    }
    found
}

impl Settings {
    /// Writes a new file and then removes the older ones, so a crash always leaves one that's
    /// whole. Files that can't be read stay. Two of these can't run at the same time.
    pub fn save(&self, files: &dyn FileAccess) -> Result<(), FileError> {
        let numbers = numbers(files)?;
        let next = numbers.last().map_or(1, |last| last.saturating_add(1));
        files.create_app_file(&path(next), &self.encode())?;
        let old = numbers.into_iter().map(path);
        // One that can't be removed now goes after the next save, and until then the newest counts.
        remove(files, old.filter(|old| read(files, old).is_ok()).collect());
        Ok(())
    }

    /// The first line, a fingerprint of all that follows, and a line for each setting.
    fn encode(&self) -> Vec<u8> {
        let lines = SETTINGS.iter();
        let lines = lines.filter_map(|it| Some(format!("{}: {}\n", it.name, (it.write)(self)?)));
        let lines: String = lines.collect();
        let checksum = fingerprint(lines.as_bytes());
        format!("{FIRST_WORDS}{VERSION}\n{checksum:016x}\n{lines}").into_bytes()
    }

    fn decode(bytes: &[u8]) -> Result<Self, SettingsProblem> {
        let damaged = SettingsProblem::Damaged;
        let text = str::from_utf8(bytes).map_err(|_| damaged.clone())?;
        let rest = text.strip_prefix(FIRST_WORDS).ok_or(damaged.clone())?;
        let (version, rest) = rest.split_once('\n').ok_or(damaged.clone())?;
        if version != VERSION {
            let is_number = version.parse::<u64>().is_ok();
            return Err(if is_number {
                SettingsProblem::Newer
            } else {
                damaged
            });
        }
        let (checksum, lines) = rest.split_once('\n').ok_or(damaged.clone())?;
        if checksum != format!("{:016x}", fingerprint(lines.as_bytes())) {
            return Err(damaged);
        }
        let mut settings = Self::default();
        for line in lines.lines() {
            settings.read_line(line).ok_or(SettingsProblem::Newer)?;
        }
        Ok(settings)
    }

    fn read_line(&mut self, line: &str) -> Option<()> {
        let (name, value) = line.split_once(": ")?;
        let setting = SETTINGS.iter().find(|setting| setting.name == name)?;
        (setting.read)(self, value)
    }
}

fn read(files: &dyn FileAccess, path: &str) -> Result<Settings, SettingsProblem> {
    let bytes = files.read_app_file(path).map_err(SettingsProblem::File)?;
    Settings::decode(&bytes)
}

fn path(number: u64) -> String {
    format!("{FOLDER}/{number}{EXTENSION}")
}

/// The numbers of the files there are, from the oldest on.
fn numbers(files: &dyn FileAccess) -> Result<Vec<u64>, FileError> {
    let names = files.app_files(FOLDER)?;
    let numbers = names.iter();
    let numbers = numbers.filter_map(|name| name.strip_suffix(EXTENSION)?.parse().ok());
    let mut numbers: Vec<u64> = numbers.collect();
    numbers.sort_unstable();
    Ok(numbers)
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
                    window: None,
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
            window: None,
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

    fn found(settings: Settings, problem: Option<SettingsProblem>) -> FoundSettings {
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
        for settings in every_theme().chain([with_window(), without_display]) {
            settings.save(&files).unwrap();
            assert_eq!(find_settings(&files), found(settings, None));
            assert_eq!(files.disk().app.len(), 1, "older ones go");
        }
    }

    /// A change to one of these words would lose what's saved.
    #[test]
    fn settings_have_the_same_words_in_every_version() {
        let words = |settings: Settings| String::from_utf8(settings.encode()).unwrap();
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
    }

    #[test]
    fn a_file_without_some_settings_leaves_them_at_their_defaults() {
        let files = Files::default();
        let lines = "planet: Pluto\n";
        let checksum = fingerprint(lines.as_bytes());
        let text = format!("pliny settings 1\n{checksum:016x}\n{lines}");
        files.disk().app.insert(path(1), text.into());
        let mut settings = Settings::default();
        settings.theme.planet = Planet::Pluto;
        assert_eq!(find_settings(&files), found(settings, None));
    }

    #[test]
    fn a_file_that_cannot_be_read_gives_defaults_and_stays() {
        let good = dark_mars().encode();
        let mut cases: Vec<(Vec<u8>, SettingsProblem)> = Vec::new();
        for length in 0..good.len() {
            cases.push((good[..length].to_vec(), SettingsProblem::Damaged));
        }
        let unknown = "planet: Vulcan\n";
        let unknown_name = "moon: Titan\n";
        let unknown_window = "window: 40 25 wide 820 \n";
        for lines in [unknown, unknown_name, unknown_window] {
            let checksum = fingerprint(lines.as_bytes());
            let text = format!("pliny settings 1\n{checksum:016x}\n{lines}");
            cases.push((text.into(), SettingsProblem::Newer));
        }
        cases.push((b"pliny settings 2\nanything".into(), SettingsProblem::Newer));
        cases.push((b"\xff\xfe".into(), SettingsProblem::Damaged));
        for (contents, problem) in cases {
            let files = Files::default();
            files.disk().app.insert(path(7), contents.clone());
            let expected = found(Settings::default(), Some(problem));
            assert_eq!(find_settings(&files), expected, "{contents:?}");

            for _ in 0..2 {
                dark_mars().save(&files).unwrap();
            }
            assert_eq!(find_settings(&files), found(dark_mars(), None));
            assert_eq!(files.disk().app.get(&path(7)), Some(&contents));
            assert_eq!(files.disk().app.len(), 2);
        }
    }

    #[test]
    fn older_settings_count_if_the_newest_are_damaged() {
        let files = Files::default();
        dark_mars().save(&files).unwrap();
        files.disk().app.insert(path(2), b"pliny".into());
        let expected = found(dark_mars(), Some(SettingsProblem::Damaged));
        assert_eq!(find_settings(&files), expected);
    }

    #[test]
    fn a_problem_with_the_folder_is_reported() {
        let files = Files::default();
        dark_mars().save(&files).unwrap();
        files.disk().app_problem = Some(FileError::DiskFull);
        let problem = SettingsProblem::File(FileError::DiskFull);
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
}
