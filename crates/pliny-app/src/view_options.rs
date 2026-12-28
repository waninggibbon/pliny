use gpui::{
    Action, Anchor, AnyElement, App, BoxShadow, ClickEvent, Context, Deferred, Div, ElementId,
    FocusHandle, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _,
    Pixels, Point, Role, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window, accesskit::Toggled, actions, anchored, deferred, div, font, point,
    prelude::FluentBuilder as _, px,
};
use pliny_core::Settings;
use pliny_doc::ViewMode;
use pliny_theme::{Appearance, Column, Face, LineSpacing, Planet, Side, TextSize, tokens::fonts};

use crate::{
    bars,
    controls::{
        Icon, OPTIONS_PRIORITY, backdrop, control, floating, keep_focus, shortcut, tooltip,
        with_focus, with_pointer,
    },
    draft_window::DraftWindow,
    planets,
    settings::{
        LargerText, SetAppearance, SetColumn, SetLineSpacing, SetPlanet, SetReadingFont, SetSide,
        SmallerText,
    },
    toolbar::step,
};

const VIEW: &str = "View";
const PLANET: &str = "Planet";
const ABOUT: &str = "This changes how the text looks, not the file.";

/// How many planets are beside each other.
const PLANETS_IN_ROW: usize = 4;

const KEY_CONTEXT: &str = "Options";
/// The buttons that change how the window looks, at the end of the top row.
pub(crate) const BUTTON_KEY_CONTEXT: &str = "ViewButton";
/// The whole window has this while the options are open, for when something else has the focus.
const WINDOW_KEY_CONTEXT: &str = "WithOptions";

actions!(
    view_options,
    [
        ChoiceLeft,
        ChoiceRight,
        ChoiceAbove,
        ChoiceBelow,
        NextOption,
        PreviousOption,
        CloseOptions,
        LeaveButton,
        OtherButton,
        ShowViewOptions,
    ]
);

/// Shows or fades the markdown symbols of the draft that shows, and of every new tab from now on.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pliny, no_json)]
pub(crate) struct SetSymbols(pub ViewMode);

/// Call this after the keys of the bars and the sidebar are added, because the later of two
/// bindings wins.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", ChoiceLeft, Some(KEY_CONTEXT)),
        KeyBinding::new("right", ChoiceRight, Some(KEY_CONTEXT)),
        KeyBinding::new("up", ChoiceAbove, Some(KEY_CONTEXT)),
        KeyBinding::new("down", ChoiceBelow, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", LeaveButton, Some(BUTTON_KEY_CONTEXT)),
    ]);
    for keys in ["tab", "shift-tab", "left", "right"] {
        let context = Some(BUTTON_KEY_CONTEXT);
        cx.bind_keys([KeyBinding::new(keys, OtherButton, context)]);
    }
    for context in [
        KEY_CONTEXT,
        "WithOptions > Editor",
        "WithOptions > Toolbar",
        "WithOptions > ViewButton",
        "WithOptions > Sidebar",
        "WithOptions > ConflictBar",
    ] {
        cx.bind_keys([
            KeyBinding::new("tab", NextOption, Some(context)),
            KeyBinding::new("shift-tab", PreviousOption, Some(context)),
            KeyBinding::new("escape", CloseOptions, Some(context)),
        ]);
    }
}

/// What a button opens below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Options {
    View,
    Planet,
}

/// One line of choices. The keys go from one to the next, and then choose in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Font,
    Size,
    LineSpacing,
    Column,
    Symbols,
    Appearance,
    Planet,
    Side,
}

const SETTINGS: [Setting; 8] = [
    Setting::Font,
    Setting::Size,
    Setting::LineSpacing,
    Setting::Column,
    Setting::Symbols,
    Setting::Appearance,
    Setting::Planet,
    Setting::Side,
];

impl Setting {
    fn label(self) -> &'static str {
        match self {
            Self::Font => "Reading font",
            Self::Size => "Size",
            Self::LineSpacing => "Line spacing",
            Self::Column => "Column",
            Self::Symbols => "Markdown symbols",
            Self::Appearance => "Appearance",
            Self::Planet => PLANET,
            Self::Side => "Main color",
        }
    }
}

struct Choice {
    name: &'static str,
    is_chosen: bool,
    action: Box<dyn Action>,
}

/// What's open, apart from the settings in it.
pub(crate) struct ViewOptions {
    open: Option<Options>,
    button_focus: FocusHandle,
    pub focus_button_focus: FocusHandle,
    focuses: [FocusHandle; SETTINGS.len()],
    scroll: ScrollHandle,
    /// Whether the editor is about to say that the symbols changed. That can move the cursor, which
    /// closes the options otherwise.
    pub is_changing_symbols: bool,
}

impl ViewOptions {
    pub fn new(cx: &App) -> Self {
        Self {
            open: None,
            button_focus: cx.focus_handle(),
            focus_button_focus: cx.focus_handle(),
            focuses: SETTINGS.map(|_| cx.focus_handle()),
            scroll: ScrollHandle::new(),
            is_changing_symbols: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Every setting that shows, in order.
    fn shown(&self, planet: Planet) -> Vec<(Setting, &FocusHandle)> {
        let settings = SETTINGS.into_iter().zip(&self.focuses);
        let is_shown = |setting: &Setting| match setting {
            Setting::Planet => true,
            Setting::Side => planet == Planet::Terra,
            _ => self.open == Some(Options::View),
        };
        settings.filter(|(setting, _)| is_shown(setting)).collect()
    }

    fn focus(&self, setting: Setting) -> Option<&FocusHandle> {
        let mut settings = SETTINGS.iter().zip(&self.focuses);
        let (_, focus) = settings.find(|(other, _)| **other == setting)?;
        Some(focus)
    }

    fn focused(&self, window: &Window) -> Option<Setting> {
        let mut settings = SETTINGS.iter().zip(&self.focuses);
        let (setting, _) = settings.find(|(_, focus)| focus.is_focused(window))?;
        Some(*setting)
    }
}

impl DraftWindow {
    fn settings<'a>(&self, cx: &'a App) -> &'a Settings {
        self.settings.read(cx).get()
    }

    /// What there is to choose from. The size of the text has steps in place of choices.
    fn choices(&self, setting: Setting, cx: &App) -> Vec<Choice> {
        fn choices<T: Copy + PartialEq, A: Action>(
            all: impl IntoIterator<Item = T>,
            chosen: Option<T>,
            name: fn(T) -> &'static str,
            action: fn(T) -> A,
        ) -> Vec<Choice> {
            let choices = all.into_iter().map(|it| Choice {
                name: name(it),
                is_chosen: chosen == Some(it),
                action: Box::new(action(it)),
            });
            choices.collect()
        }
        let settings = self.settings(cx);
        let (theme, reading) = (settings.theme, settings.reading);
        match setting {
            Setting::Font => {
                let name = |face: Face| face.font().name;
                choices(Face::ALL, Some(reading.face), name, SetReadingFont)
            }
            Setting::Size => Vec::new(),
            Setting::LineSpacing => choices(
                LineSpacing::ALL,
                Some(reading.line_spacing),
                LineSpacing::name,
                SetLineSpacing,
            ),
            Setting::Column => choices(Column::ALL, Some(reading.column), Column::name, SetColumn),
            Setting::Symbols => {
                let mode = self.editor(cx).read(cx).viewpoint().mode();
                let name = |mode| match mode {
                    ViewMode::Hidden => "Hidden",
                    ViewMode::Faded => "Faded",
                };
                let all = [ViewMode::Hidden, ViewMode::Faded];
                choices(all, Some(mode), name, SetSymbols)
            }
            Setting::Appearance => choices(
                Appearance::ALL,
                Some(theme.appearance),
                Appearance::name,
                SetAppearance,
            ),
            Setting::Planet => choices(Planet::ALL, Some(theme.planet), Planet::name, SetPlanet),
            Setting::Side => {
                let chosen = (theme.planet == Planet::Terra).then_some(theme.side);
                choices(Side::ALL, chosen, Side::name, SetSide)
            }
        }
    }

    /// With the keyboard, the options take the focus.
    pub fn open_options(
        &mut self,
        options: Options,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        self.show_tools(window, cx);
        self.view_options.open = Some(options);
        self.view_options.scroll = ScrollHandle::new();
        self.show_whether_planets_are_open(cx);
        if matches!(event, ClickEvent::Keyboard(_)) {
            self.step_option(true, window, cx);
        }
        cx.notify();
    }

    pub fn show_view_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let event = ClickEvent::Keyboard(Default::default());
        self.open_options(Options::View, &event, window, cx);
    }

    /// The focus goes back to the text, unless it stayed somewhere else all along.
    pub fn close_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_options.open.take().is_none() {
            return;
        }
        self.show_whether_planets_are_open(cx);
        if self.view_options.focused(window).is_some() {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    fn show_whether_planets_are_open(&self, cx: &mut Context<Self>) {
        let is_open = self.view_options.open == Some(Options::Planet);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.planets_opened(is_open, cx));
    }

    pub fn focus_view_button(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.view_options.button_focus, cx);
    }

    fn focus_other_button(&self, window: &mut Window, cx: &mut Context<Self>) {
        let options = &self.view_options;
        let other = if options.button_focus.is_focused(window) {
            &options.focus_button_focus
        } else {
            &options.button_focus
        };
        window.focus(other, cx);
    }

    fn step_option(&mut self, is_next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.view_options.shown(self.settings(cx).theme.planet);
        let current = shown.iter().position(|(_, focus)| focus.is_focused(window));
        let next = match current {
            Some(current) => step(current, shown.len(), is_next),
            None if is_next => 0,
            None => shown.len().saturating_sub(1),
        };
        if let Some((_, focus)) = shown.get(next) {
            window.focus(focus, cx);
            let has_about = self.view_options.open == Some(Options::View);
            let row = if next == 0 {
                0
            } else {
                next + usize::from(has_about)
            };
            self.view_options.scroll.scroll_to_item(row);
        }
        cx.notify();
    }

    fn rows(&self, cx: &App) -> Vec<Setting> {
        let shown = self.view_options.shown(self.settings(cx).theme.planet);
        shown.into_iter().map(|(setting, _)| setting).collect()
    }

    /// Chooses what's beside the choice, or above or below it. The planets are the only ones with
    /// more than one row.
    fn step_choice(
        &mut self,
        is_next: bool,
        is_across: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(setting) = self.view_options.focused(window) else {
            return;
        };
        if setting == Setting::Size {
            // Up is larger.
            let is_larger = is_next == is_across;
            let action: &dyn Action = if is_larger { &LargerText } else { &SmallerText };
            window.dispatch_action(action.boxed_clone(), cx);
            return;
        }
        let choices = self.choices(setting, cx);
        let distance = if setting == Setting::Planet && !is_across {
            PLANETS_IN_ROW
        } else {
            1
        };
        let current = choices.iter().position(|choice| choice.is_chosen);
        let next = (0..distance).fold(current.unwrap_or(0), |index, _| {
            step(index, choices.len(), is_next)
        });
        if let Some(choice) = choices.get(next) {
            window.dispatch_action(choice.action.boxed_clone(), cx);
        }
    }
}

impl DraftWindow {
    pub fn view_button(&self, has_name: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let is_open = self.view_options.open == Some(Options::View);
        let button = control("view", tokens)
            .debug_selector(|| "view".into())
            .key_context(BUTTON_KEY_CONTEXT)
            .role(Role::Button)
            .aria_label(VIEW)
            .aria_expanded(is_open)
            .justify_center()
            .gap(tokens.tool_gap)
            .h(tokens.tool_size)
            .w(if has_name {
                tokens.view_button_width
            } else {
                tokens.tool_size
            })
            .when(is_open, |button| button.bg(tokens.on))
            .text_color(tokens.text)
            .tooltip(tooltip("How the text looks".into(), None, tokens))
            .on_click(cx.listener(|this, event, window, cx| {
                this.open_options(Options::View, event, window, cx);
            }))
            .map(|button| {
                if has_name {
                    button.child(VIEW).child(Icon::ChevronDown.draw(tokens))
                } else {
                    button.child(Icon::View.draw(tokens).text_color(tokens.text))
                }
            });
        with_focus(
            with_pointer(button, tokens),
            &self.view_options.button_focus,
            tokens,
        )
    }

    /// The options that are open, over everything else in the window.
    pub fn options(&self, window: &Window, cx: &Context<Self>) -> Vec<Deferred> {
        let Some(options) = self.view_options.open else {
            return Vec::new();
        };
        let tokens = &self.tokens;
        let window_size = window.viewport_size();
        let top = tokens.top_row_height;
        let (anchor, corner, width, name) = match options {
            Options::View => {
                let right = window_size.width - tokens.side_padding;
                (Anchor::TopRight, right, tokens.options_width, VIEW)
            }
            Options::Planet => {
                let left = bars::after_sidebar_button(window.is_fullscreen(), tokens);
                (Anchor::TopLeft, left, tokens.planet_options_width, PLANET)
            }
        };
        let list = floating("options", tokens)
            .debug_selector(|| "options".into())
            .role(Role::Dialog)
            .aria_label(name)
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &ChoiceLeft, window, cx| {
                this.step_choice(false, true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ChoiceRight, window, cx| {
                this.step_choice(true, true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ChoiceAbove, window, cx| {
                this.step_choice(false, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ChoiceBelow, window, cx| {
                this.step_choice(true, false, window, cx);
            }))
            .occlude()
            .w(width)
            .max_h(window_size.height - top - tokens.floating_margin)
            .overflow_y_scroll()
            .track_scroll(&self.view_options.scroll)
            .flex()
            .flex_col()
            .gap(tokens.options_gap)
            .p(tokens.options_padding)
            .children(self.about(options))
            .children(self.rows(cx).into_iter().map(|setting| {
                let row = match setting {
                    Setting::Font => self.fonts(window, cx).into_any_element(),
                    Setting::Size => self.sizes(window, cx).into_any_element(),
                    Setting::Planet => self.planets(options, window, cx).into_any_element(),
                    _ => self.segments(setting, cx).into_any_element(),
                };
                // The list scrolls, and doesn't make its rows lower.
                div().flex_none().child(row)
            }));
        let place: Point<Pixels> = point(corner, top);
        let list = anchored()
            .anchor(anchor)
            .position(place)
            .snap_to_window_with_margin(tokens.floating_margin)
            .child(list);
        vec![
            backdrop(
                OPTIONS_PRIORITY - 1,
                cx.listener(|this, _, window, cx| this.close_options(window, cx)),
            ),
            deferred(list).with_priority(OPTIONS_PRIORITY),
        ]
    }

    /// Adds what the keys do while the options are open.
    pub fn with_option_keys(&self, window: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        window
            .when(self.view_options.is_open(), |window| {
                window.key_context(WINDOW_KEY_CONTEXT)
            })
            .on_action(cx.listener(|this, _: &NextOption, window, cx| {
                this.step_option(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousOption, window, cx| {
                this.step_option(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOptions, window, cx| {
                this.close_options(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OtherButton, window, cx| {
                this.focus_other_button(window, cx);
            }))
            .on_action(cx.listener(|this, _: &LeaveButton, window, cx| {
                this.focus_editor(window, cx);
            }))
    }

    fn about(&self, options: Options) -> Option<impl IntoElement + use<>> {
        let tokens = &self.tokens;
        (options == Options::View).then(|| {
            div()
                .id("about the options")
                .flex_none()
                .role(Role::Label)
                .aria_label(ABOUT)
                .text_size(tokens.small_text_size)
                .text_color(tokens.quietest_text)
                .child(ABOUT)
        })
    }

    /// Everything that belongs to one setting, for the keys and for a screen reader.
    fn group(&self, setting: Setting) -> Stateful<Div> {
        let group = div()
            .id(setting.label())
            .debug_selector(|| format!("option {}", setting.label()))
            .on_mouse_down(MouseButton::Left, keep_focus)
            .role(Role::RadioGroup)
            .aria_label(setting.label());
        match self.view_options.focus(setting) {
            Some(focus) => group.track_focus(focus),
            None => group,
        }
    }

    /// One choice, with nothing in it yet.
    fn choice(
        &self,
        setting: Setting,
        choice: Choice,
        (index, count): (usize, usize),
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Choice {
            name,
            is_chosen,
            action,
        } = choice;
        div()
            .id(ElementId::Name(name.into()))
            .debug_selector(|| format!("{} {name}", setting.label()))
            .role(Role::RadioButton)
            .aria_label(name)
            .aria_toggled(if is_chosen {
                Toggled::True
            } else {
                Toggled::False
            })
            .aria_position_in_set(index + 1)
            .aria_size_of_set(count)
            .when(is_chosen, |choice| choice.aria_active_descendant())
            .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                window.dispatch_action(action.boxed_clone(), cx);
            }))
            .flex()
            .items_center()
            .justify_center()
            .rounded(self.tokens.option_corner)
            .border(self.tokens.line_width)
            .border_color(self.tokens.clear)
            .when(!is_chosen, |choice| {
                choice
                    .hover(|style| style.bg(self.tokens.hovered))
                    .active(|style| style.bg(self.tokens.pressed))
            })
    }

    fn each_choice(
        &self,
        setting: Setting,
        cx: &Context<Self>,
        draw: impl Fn(Stateful<Div>, usize, &'static str, bool) -> AnyElement,
    ) -> Vec<AnyElement> {
        let choices = self.choices(setting, cx);
        let count = choices.len();
        let choices = choices.into_iter().enumerate();
        let choices = choices.map(|(index, choice)| {
            let (name, is_chosen) = (choice.name, choice.is_chosen);
            let element = self.choice(setting, choice, (index, count), cx);
            draw(element, index, name, is_chosen)
        });
        choices.collect()
    }

    /// Shows on a larger choice that the keys act on it. The choice needs a color that isn't sheer,
    /// because a shadow is drawn behind all of it.
    fn focus_ring(&self, setting: Setting, window: &Window) -> Vec<BoxShadow> {
        let tokens = &self.tokens;
        if self.view_options.focused(window) != Some(setting) {
            return Vec::new();
        }
        let ring = BoxShadow::new(px(0.), px(0.), tokens.focus_line);
        vec![ring.spread_radius(tokens.choice_focus_width)]
    }

    fn row(&self, setting: Setting, choices: impl IntoElement) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(self.tokens.gap)
            .child(
                div()
                    .text_color(self.tokens.quiet_text)
                    .child(setting.label()),
            )
            .child(choices)
    }

    /// The surface under choices that are beside each other.
    fn track(&self, setting: Setting) -> Stateful<Div> {
        let tokens = &self.tokens;
        self.group(setting)
            .flex()
            .flex_none()
            .items_center()
            .h(tokens.option_height)
            .p(tokens.choice_margin)
            .rounded(tokens.option_corner)
            .border(tokens.line_width)
            .border_color(tokens.clear)
            .bg(tokens.on)
            .focus(|style| style.border_color(tokens.focus_line))
    }

    fn segments(&self, setting: Setting, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let choices = self.each_choice(setting, cx, |choice, _, name, is_chosen| {
            choice
                .h_full()
                .px(tokens.choice_padding)
                .map(|choice| {
                    if is_chosen {
                        choice
                            .bg(tokens.page)
                            .border_color(tokens.control_line)
                            .text_color(tokens.text)
                    } else {
                        choice.text_color(tokens.quiet_text)
                    }
                })
                .child(name)
                .into_any_element()
        });
        self.row(setting, self.track(setting).children(choices))
    }

    fn sizes(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let size = self.settings(cx).reading.size;
        let button =
            |name: &'static str, letter: Pixels, action: Box<dyn Action>, is_last: bool| {
                let shortcut = shortcut(&*action, window, cx);
                let button = control(name, tokens)
                    .debug_selector(|| name.into())
                    .role(Role::Button)
                    .aria_label(name)
                    .when_some(shortcut.clone(), |button, shortcut| {
                        button.aria_keyshortcuts(shortcut)
                    })
                    .tooltip(tooltip(name.into(), shortcut, tokens))
                    .justify_center()
                    .w(tokens.size_button_width)
                    .h_full()
                    .text_size(letter)
                    .child("A");
                if is_last {
                    button
                        .aria_description("Unavailable")
                        .opacity(tokens.dimmed_opacity)
                } else {
                    with_pointer(button, tokens).on_click(cx.listener(
                        move |_, _: &ClickEvent, window, cx| {
                            window.dispatch_action(action.boxed_clone(), cx);
                        },
                    ))
                }
            };
        let smaller = button(
            "Smaller text",
            tokens.small_size_letter,
            Box::new(SmallerText),
            size == TextSize::SMALLEST,
        );
        let larger = button(
            "Larger text",
            tokens.large_size_letter,
            Box::new(LargerText),
            size == TextSize::LARGEST,
        );
        let steps = self
            .track(Setting::Size)
            .role(Role::SpinButton)
            .aria_numeric_value(size.get().into())
            .aria_min_numeric_value(TextSize::SMALLEST.get().into())
            .aria_max_numeric_value(TextSize::LARGEST.get().into())
            .aria_numeric_value_step(1.)
            .child(smaller)
            .child(
                div()
                    .w(tokens.size_button_width)
                    .text_center()
                    .child(SharedString::from(size.get().to_string())),
            )
            .child(larger);
        self.row(Setting::Size, steps)
    }

    fn fonts(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let ring = self.focus_ring(Setting::Font, window);
        let baseline = |family: &'static str| {
            let text_system = window.text_system();
            let font = text_system.resolve_font(&font(family));
            let ascent = text_system.ascent(font, tokens.font_sample_size);
            let descent = text_system.descent(font, tokens.font_sample_size).abs();
            (tokens.font_sample_height + ascent - descent) / 2.
        };
        let choices = self.each_choice(Setting::Font, cx, |choice, index, name, is_chosen| {
            let font = Face::ALL.get(index).map(|face| face.font());
            choice
                .flex_1()
                .min_w_0()
                .flex_col()
                .py(tokens.card_padding)
                .map(|choice| {
                    if is_chosen {
                        choice
                            .bg(tokens.accent_tint)
                            .border_color(tokens.accent_line)
                            .shadow(ring.clone())
                    } else {
                        choice.border_color(tokens.separator_line)
                    }
                })
                .children(font.map(|font| {
                    // Each font puts its baseline somewhere else in the same height.
                    div()
                        .relative()
                        .top(baseline(fonts::INTERFACE) - baseline(font.family))
                        .font_family(font.family)
                        .text_size(tokens.font_sample_size)
                        .line_height(tokens.font_sample_height)
                        .child("Aa")
                }))
                .child(name)
                .children(font.map(|font| {
                    div()
                        .text_size(tokens.small_text_size)
                        .text_color(tokens.quiet_text)
                        .child(font.description)
                }))
                .into_any_element()
        });
        self.group(Setting::Font)
            .flex()
            .gap(tokens.choice_gap)
            .children(choices)
    }

    fn planets(
        &self,
        options: Options,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let ring = self.focus_ring(Setting::Planet, window);
        let mut choices =
            self.each_choice(Setting::Planet, cx, |choice, index, name, is_chosen| {
                let planet = Planet::ALL.get(index);
                choice
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(tokens.tool_gap)
                    .py(tokens.card_padding)
                    .map(|choice| {
                        if is_chosen {
                            choice
                                .bg(tokens.surface)
                                .border_color(tokens.text)
                                .shadow(ring.clone())
                        } else {
                            choice.text_color(tokens.quiet_text)
                        }
                    })
                    .children(planet.map(|planet| planets::icon(*planet, tokens)))
                    .child(name)
                    .into_any_element()
            });
        let second = choices.split_off(PLANETS_IN_ROW.min(choices.len()));
        let rows = [choices, second].map(|row| div().flex().gap(tokens.choice_gap).children(row));
        let title = div()
            .flex()
            .justify_between()
            .child(div().text_color(tokens.quiet_text).child(PLANET))
            .child(self.settings(cx).theme.planet.name());
        div()
            .flex()
            .flex_col()
            .gap(tokens.choice_gap)
            .when(options == Options::View, |planets| {
                planets
                    .pt(tokens.options_gap)
                    .border_t(tokens.line_width)
                    .border_color(tokens.line)
            })
            .child(title)
            .child(
                self.group(Setting::Planet)
                    .flex()
                    .flex_col()
                    .gap(tokens.tool_gap)
                    .children(rows),
            )
    }
}
