use std::{sync::Arc, time::Duration};

use futures_util::{FutureExt as _, future::Shared};
use gpui::{
    Action, App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task,
    TaskExt as _, WindowAppearance, actions,
};
use pliny_core::{FileAccess, FileError, FoundSettings, LastTabs, Settings, WindowPlace};
use pliny_theme::{Appearance, Column, Face, LineSpacing, Planet, Shade, Side, TextSize};

use crate::launch::menus;

/// How long the window has to stay where it is before its place is saved.
const SETTLE_TIME: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetAppearance(pub Appearance);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetPlanet(pub Planet);

/// Chooses Terra too, because no other planet has sides.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetSide(pub Side);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetReadingFont(pub Face);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetLineSpacing(pub LineSpacing);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetColumn(pub Column);

actions!(pliny, [LargerText, SmallerText, UsualTextSize]);

/// The settings of the Pliny that's open. It saves every change, and whoever shows them observes
/// it.
pub(crate) struct OpenSettings {
    files: Arc<dyn FileAccess>,
    settings: Settings,
    saved: Settings,
    saving: Option<Saving>,
    /// Saves the window's place once it stops moving.
    settling: Option<Task<()>>,
    /// Whether there are settings that can't be read and the writer hasn't chosen any since. A save
    /// would go before those, so the window's place alone isn't worth one.
    is_unreadable: bool,
    problem: Option<SharedString>,
    _quitting: Subscription,
}

/// The settings that are being written, and how that went.
type Saving = Shared<Task<(Settings, Result<(), FileError>)>>;

/// Keeps the settings until Pliny quits, which is after its window is gone.
struct Keeper(Entity<OpenSettings>);

impl Global for Keeper {}

impl OpenSettings {
    pub fn start(files: Arc<dyn FileAccess>, found: FoundSettings, cx: &mut App) -> Entity<Self> {
        let problem = found
            .problem
            .as_ref()
            .map(|problem| format!("Your last settings can't be used: {problem}").into());
        let settings = cx.new(|cx| Self {
            files,
            saved: found.settings.clone(),
            settings: found.settings,
            saving: None,
            settling: None,
            is_unreadable: found.problem.is_some(),
            problem,
            _quitting: cx.on_app_quit(Self::finish_saving),
        });
        cx.set_global(Keeper(settings.clone()));
        settings.read(cx).show_outside_window(cx);
        on_change(cx, |settings, SetAppearance(appearance)| {
            settings.theme.appearance = *appearance;
        });
        on_change(cx, |settings, SetPlanet(planet)| {
            settings.theme.planet = *planet;
        });
        on_change(cx, |settings, SetSide(side)| {
            settings.theme.planet = Planet::Terra;
            settings.theme.side = *side;
        });
        on_change(cx, |settings, SetReadingFont(face)| {
            settings.reading.face = *face;
        });
        on_change(cx, |settings, SetLineSpacing(line_spacing)| {
            settings.reading.line_spacing = *line_spacing;
        });
        on_change(cx, |settings, SetColumn(column)| {
            settings.reading.column = *column;
        });
        on_change(cx, |settings, _: &LargerText| {
            settings.reading.size = settings.reading.size.larger();
        });
        on_change(cx, |settings, _: &SmallerText| {
            settings.reading.size = settings.reading.size.smaller();
        });
        on_change(cx, |settings, _: &UsualTextSize| {
            settings.reading.size = TextSize::default();
        });
        settings
    }

    pub fn get(&self) -> &Settings {
        &self.settings
    }

    /// Why the settings couldn't be read or saved.
    pub fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
    }

    pub fn change(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let before = self.settings.clone();
        change(&mut self.settings);
        // Choosing the same again is a way to retry a save that failed.
        if self.settings == before && self.saved == before {
            return;
        }
        self.is_unreadable = false;
        self.show_outside_window(cx);
        self.save(cx);
        cx.notify();
    }

    pub fn window_moved(&mut self, place: WindowPlace, cx: &mut Context<Self>) {
        if self.settings.window.as_ref() == Some(&place) {
            return;
        }
        self.settings.window = Some(place);
        if self.is_unreadable {
            return;
        }
        self.settling = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE_TIME).await;
            let saving = this.update(cx, |this, cx| {
                this.settling = None;
                this.save(cx);
            });
            if let Err(error) = saving {
                eprintln!("Pliny's settings are gone: {error:#}");
            }
        }));
    }

    /// The menus, the title bar and the system's own panels.
    fn show_outside_window(&self, cx: &App) {
        let theme = self.settings.theme;
        cx.set_menus(menus(theme));
        let shade = theme.appearance.fixed_shade();
        cx.set_window_appearance(shade.map(|shade| match shade {
            Shade::Light => WindowAppearance::Light,
            Shade::Dark => WindowAppearance::Dark,
        }));
    }

    /// Only one save can run at a time. A change during one is saved after it.
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving.is_some() {
            return;
        }
        let settings = self.settings.clone();
        let files = self.files.clone();
        let saving = cx
            .background_spawn(async move {
                let result = settings.save(&*files);
                (settings, result)
            })
            .shared();
        self.saving = Some(saving.clone());
        cx.spawn(async move |this, cx| {
            let (settings, result) = saving.await;
            this.update(cx, |this, cx| this.saved(settings, result, cx))
        })
        .detach_and_log_err(cx);
    }

    fn saved(&mut self, settings: Settings, result: Result<(), FileError>, cx: &mut Context<Self>) {
        self.saving = None;
        let has_changed = settings != self.settings && self.settling.is_none();
        self.problem = match result {
            Ok(()) => {
                self.saved = settings;
                None
            }
            Err(error) => Some(format!("Your settings can't be saved: {error}").into()),
        };
        if has_changed {
            self.save(cx);
        }
        cx.notify();
    }

    fn finish_saving(&mut self, cx: &mut Context<Self>) -> Task<()> {
        if self.is_unreadable {
            return Task::ready(());
        }
        let saving = self.saving.take();
        let files = self.files.clone();
        let settings = self.settings.clone();
        let mut saved = self.saved.clone();
        cx.background_spawn(async move {
            if let Some(saving) = saving
                && let (settings, Ok(())) = saving.await
            {
                saved = settings;
            }
            if settings != saved
                && let Err(error) = settings.save(&*files)
            {
                eprintln!("Pliny couldn't save its settings before it quit: {error}");
            }
        })
    }
}

pub(crate) struct TabMemory {
    files: Arc<dyn FileAccess>,
    /// What's saved or being saved, unless the last save failed.
    last: Option<LastTabs>,
    /// The last save. It waits for the one before.
    saving: Option<SavingTabs>,
    problem: Option<SharedString>,
    _quitting: Subscription,
}

pub(crate) type SavingTabs = Shared<Task<Option<FileError>>>;

/// Keeps the memory until Pliny quits, which is after its window is gone.
struct TabMemoryKeeper(#[expect(dead_code, reason = "it's only kept")] Entity<TabMemory>);

impl Global for TabMemoryKeeper {}

impl TabMemory {
    pub fn start(files: Arc<dyn FileAccess>, found: LastTabs, cx: &mut App) -> Entity<Self> {
        let memory = cx.new(|cx| Self {
            files,
            last: Some(found),
            saving: None,
            problem: None,
            _quitting: cx.on_app_quit(|this: &mut Self, _| {
                let saving = this.saving.clone();
                async move {
                    if let Some(saving) = saving {
                        saving.await;
                    }
                }
            }),
        });
        cx.set_global(TabMemoryKeeper(memory.clone()));
        memory
    }

    /// Why the tabs couldn't be saved.
    pub fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
    }

    /// Saves the tabs if they're different from the last ones. Returns the save that has them.
    pub fn keep(&mut self, tabs: LastTabs, cx: &mut Context<Self>) -> Option<SavingTabs> {
        if self.last.as_ref() == Some(&tabs) {
            return self.saving.clone();
        }
        self.last = Some(tabs.clone());
        let before = self.saving.take();
        let files = self.files.clone();
        let saving = cx
            .background_spawn(async move {
                if let Some(before) = before {
                    before.await;
                }
                let error = tabs.save(&*files).err()?;
                eprintln!("Pliny couldn't remember its open tabs: {error}");
                Some(error)
            })
            .shared();
        self.saving = Some(saving.clone());
        cx.spawn({
            let saving = saving.clone();
            async move |this, cx| {
                let error = saving.await;
                this.update(cx, |this, cx| {
                    if error.is_some() {
                        this.last = None;
                    }
                    this.problem = error.map(|error| {
                        format!("Pliny can't remember which tabs are open: {error}").into()
                    });
                    cx.notify();
                })
            }
        })
        .detach_and_log_err(cx);
        Some(saving)
    }
}

fn on_change<A: Action>(cx: &mut App, change: fn(&mut Settings, &A)) {
    cx.on_action(move |action: &A, cx| {
        let settings = cx.global::<Keeper>().0.clone();
        settings.update(cx, |settings, cx| {
            settings.change(|settings| change(settings, action), cx);
        });
    });
}
