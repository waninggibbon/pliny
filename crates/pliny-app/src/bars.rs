use std::{fmt, time::Duration};

use gpui::{
    App, BoxShadow, ClickEvent, Context, Div, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, Pixels,
    Point, Role, SharedString, Size, Stateful, StatefulInteractiveElement as _, Styled, Window,
    actions, div, point, px, rgb, rgba, size, transparent_black,
};
use pliny_core::Theirs;
use pliny_theme::{
    Color, Colors, Planet, Reading, Shade, SheerColor, Theme,
    planets::{HORIZON_HEIGHT, ICON_SIZE},
    tokens::{editor, fonts, window},
};

use crate::draft_window::DraftWindow;

const KEY_CONTEXT: &str = "ConflictBar";

pub(crate) const CONFLICT: &str = "Another app changed this file too";

actions!(conflict_bar, [NextButton, PreviousButton, LeaveBar]);

/// Every color, font and size around the page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowTokens {
    pub planet: Planet,
    pub shade: Shade,
    pub page: Hsla,
    pub surface: Hsla,
    pub control: Hsla,
    pub text: Hsla,
    pub quiet_text: Hsla,
    pub quietest_text: Hsla,
    pub line: Hsla,
    /// Between groups of tools, and around things that float.
    pub separator_line: Hsla,
    pub control_line: Hsla,
    pub focus_line: Hsla,
    pub accent_text: Hsla,
    pub accent_line: Hsla,
    pub accent_tint: Hsla,
    pub writer: Hsla,
    pub selection: Hsla,
    pub hovered: Hsla,
    pub on: Hsla,
    pub pressed: Hsla,
    pub clear: Hsla,
    pub shadows: Vec<BoxShadow>,
    /// Under something that floats right beside text, which a wide shadow would darken.
    pub near_shadows: Vec<BoxShadow>,

    pub font: SharedString,
    pub reading_font: SharedString,
    pub text_size: Pixels,
    pub small_text_size: Pixels,
    pub title_weight: FontWeight,
    pub strong_weight: FontWeight,

    pub window_size: Size<Pixels>,
    pub smallest_window: Size<Pixels>,
    pub top_row_height: Pixels,
    pub bottom_row_height: Pixels,
    /// From the corner of the window to the close button.
    pub system_buttons: Point<Pixels>,
    /// How much of the top row the system's window buttons take, from the left of the window.
    pub system_buttons_width: Pixels,
    /// Between the button that opens the sidebar and what's beside it.
    pub sidebar_button_gap: Pixels,
    pub sidebar_width: Pixels,
    /// The sidebar goes beside the draft only if that leaves the draft this much.
    pub draft_least_width: Pixels,
    pub sidebar_title_size: Pixels,
    pub sidebar_padding: Pixels,
    /// From the sidebar's edges to its text.
    pub sidebar_text_margin: Pixels,
    pub sidebar_gap: Pixels,
    pub sidebar_line_height: Pixels,
    pub sidebar_row_height: Pixels,
    pub sidebar_part_height: Pixels,
    pub sidebar_group_height: Pixels,
    /// Above a group.
    pub sidebar_group_gap: Pixels,
    /// Below the sections of a draft.
    pub sidebar_parts_margin: Pixels,
    pub sidebar_part_indent: Pixels,
    pub sidebar_twist_width: Pixels,
    pub sidebar_marker_size: Pixels,
    pub tab_height: Pixels,
    pub tab_gap: Pixels,
    pub tab_padding: Pixels,
    pub tab_least_width: Pixels,
    pub active_tab_least_width: Pixels,
    pub tab_greatest_width: Pixels,
    pub tab_close_size: Pixels,
    pub tab_close_margin: Pixels,
    pub tab_menu_width: Pixels,
    /// What the tabs always leave free, to move the window by.
    pub window_handle_width: Pixels,
    /// A problem gets lines of its own if the draft's side of the window is less wide than this.
    pub problem_beside_width: Pixels,
    pub bar_padding: Pixels,
    pub side_padding: Pixels,
    pub gap: Pixels,
    pub button_height: Pixels,
    pub button_padding: Pixels,
    pub corner: Pixels,
    pub line_width: Pixels,

    /// How wide the text can get.
    pub column_width: Pixels,
    /// The space above the text.
    pub page_margin: Pixels,
    pub toolbar_height: Pixels,
    pub toolbar_least_width: Pixels,
    pub tool_size: Pixels,
    pub tool_gap: Pixels,
    pub tool_corner: Pixels,
    pub icon_size: Pixels,
    pub dimmed_opacity: f32,
    pub style_button_width: Pixels,
    pub style_button_padding: Pixels,
    pub separator_height: Pixels,
    pub separator_margin: Pixels,

    pub floating_corner: Pixels,
    pub floating_margin: Pixels,
    pub menu_padding: Pixels,
    pub menu_row_height: Pixels,
    pub menu_row_padding: Pixels,
    pub style_menu_width: Pixels,
    pub spelling_menu_width: Pixels,
    pub style_menu_text_size: Pixels,
    /// From heading level 1 to 6.
    pub style_menu_headings: [(Pixels, FontWeight); 6],
    pub view_button_width: Pixels,
    pub focus_button_width: Pixels,
    /// Between an icon on a button and the name beside it.
    pub button_icon_gap: Pixels,
    pub options_width: Pixels,
    pub planet_options_width: Pixels,
    pub options_padding: Pixels,
    /// Between one option and the next.
    pub options_gap: Pixels,
    pub option_height: Pixels,
    pub option_corner: Pixels,
    /// Around the choice in a row of them.
    pub choice_margin: Pixels,
    pub choice_padding: Pixels,
    pub choice_gap: Pixels,
    /// The space above and below what's in a font or a planet to choose.
    pub card_padding: Pixels,
    /// Around the choice that the keys act on.
    pub choice_focus_width: Pixels,
    pub font_sample_size: Pixels,
    pub font_sample_height: Pixels,
    pub small_size_letter: Pixels,
    pub large_size_letter: Pixels,
    pub size_button_width: Pixels,
    /// The width and height of one drawn pixel.
    pub planet_pixel: Pixels,
    pub planet_size: Pixels,
    pub horizon_pixel: Pixels,
    pub horizon_height: Pixels,
    /// A window that isn't higher than this has no planet at the foot of its sidebar.
    pub horizon_least_window_height: Pixels,
    /// How long that planet takes to turn around once.
    pub horizon_turn: Duration,
    /// Between one picture of it and the next. A turn is a whole number of these.
    pub horizon_step: Duration,

    pub field_padding: Pixels,
    /// A multiple of the text's size.
    pub field_line_height: f32,
    pub find_field_width: Pixels,
    pub link_field_width: Pixels,
    pub found_count_width: Pixels,
    pub cursor_width: Pixels,

    pub selection_bar_padding: Pixels,
    pub selection_bar_distance: Pixels,
    pub tooltip_padding: Size<Pixels>,

    /// The top row and the toolbar together.
    pub tools_height: Pixels,
    pub fade: Duration,
    pub tools_pause: Duration,
    pub modifier_pause: Duration,
    pub mouse_tolerance: Pixels,
}

impl WindowTokens {
    /// `system` is the shade that the Mac has.
    pub fn new(theme: Theme, system: Shade, reading: Reading) -> Self {
        let Colors {
            greys,
            overlays,
            planet,
            ..
        } = theme.colors(system);
        let color = |Color(color)| rgb(color).into();
        let sheer = |SheerColor(color)| rgba(color).into();
        let shadow = |(drop, blur), color| {
            BoxShadow::new(px(0.), px(drop), sheer(color)).blur_radius(px(blur))
        };
        let (small_letter, large_letter) = window::SIZE_LETTERS;
        let (buttons_left, buttons_top) = window::SYSTEM_BUTTONS;
        let area = |(width, height)| size(px(width), px(height));
        Self {
            planet: theme.planet,
            shade: theme.shade(system),
            page: color(greys.page),
            surface: color(greys.panel),
            control: color(greys.control),
            text: color(greys.text),
            quiet_text: color(greys.secondary_text),
            quietest_text: color(greys.tertiary_text),
            line: color(greys.faint_line),
            separator_line: color(greys.line),
            control_line: color(greys.strong_line),
            focus_line: color(planet.text),
            accent_text: color(planet.text),
            accent_line: color(planet.line),
            accent_tint: color(planet.tint),
            writer: color(planet.cursor),
            selection: color(planet.selection),
            hovered: sheer(overlays.hovered),
            on: sheer(overlays.on),
            pressed: sheer(overlays.pressed),
            clear: transparent_black(),
            shadows: vec![
                shadow(window::SHADOW, overlays.shadow),
                shadow(window::NEAR_SHADOW, overlays.near_shadow),
            ],
            near_shadows: vec![shadow(window::NEAR_SHADOW, overlays.near_shadow)],
            font: fonts::INTERFACE.into(),
            reading_font: reading.face.font().family.into(),
            text_size: px(window::TEXT_SIZE),
            small_text_size: px(window::SMALL_TEXT_SIZE),
            title_weight: FontWeight(window::TITLE_WEIGHT),
            strong_weight: FontWeight(window::STRONG_WEIGHT),
            window_size: area(window::SIZE),
            smallest_window: area(window::SMALLEST_SIZE),
            top_row_height: px(window::TOP_ROW_HEIGHT),
            bottom_row_height: px(window::BOTTOM_ROW_HEIGHT),
            system_buttons: point(px(buttons_left), px(buttons_top)),
            system_buttons_width: px(window::SYSTEM_BUTTONS_WIDTH),
            sidebar_button_gap: px(window::SIDEBAR_BUTTON_GAP),
            sidebar_width: px(window::SIDEBAR_WIDTH),
            draft_least_width: px(window::DRAFT_LEAST_WIDTH),
            sidebar_title_size: px(window::SIDEBAR_TITLE_SIZE),
            sidebar_padding: px(window::SIDEBAR_PADDING),
            sidebar_text_margin: px(window::SIDEBAR_TEXT_MARGIN),
            sidebar_gap: px(window::SIDEBAR_GAP),
            sidebar_line_height: px(window::SIDEBAR_LINE_HEIGHT),
            sidebar_row_height: px(window::SIDEBAR_ROW_HEIGHT),
            sidebar_part_height: px(window::SIDEBAR_PART_HEIGHT),
            sidebar_group_height: px(window::SIDEBAR_GROUP_HEIGHT),
            sidebar_group_gap: px(window::SIDEBAR_GROUP_GAP),
            sidebar_parts_margin: px(window::SIDEBAR_PARTS_MARGIN),
            sidebar_part_indent: px(window::SIDEBAR_PART_INDENT),
            sidebar_twist_width: px(window::SIDEBAR_TWIST_WIDTH),
            sidebar_marker_size: px(window::SIDEBAR_MARKER_SIZE),
            tab_height: px(window::TAB_HEIGHT),
            tab_gap: px(window::TAB_GAP),
            tab_padding: px(window::TAB_PADDING),
            tab_least_width: px(window::TAB_LEAST_WIDTH),
            active_tab_least_width: px(window::ACTIVE_TAB_LEAST_WIDTH),
            tab_greatest_width: px(window::TAB_GREATEST_WIDTH),
            tab_close_size: px(window::TAB_CLOSE_SIZE),
            tab_close_margin: px(window::TAB_CLOSE_MARGIN),
            tab_menu_width: px(window::TAB_MENU_WIDTH),
            window_handle_width: px(window::WINDOW_HANDLE_WIDTH),
            problem_beside_width: px(window::PROBLEM_BESIDE_WIDTH),
            bar_padding: px(window::BAR_PADDING),
            side_padding: px(window::SIDE_PADDING),
            gap: px(window::GAP),
            button_height: px(window::BUTTON_HEIGHT),
            button_padding: px(window::BUTTON_PADDING),
            corner: px(window::CORNER),
            line_width: px(window::LINE_WIDTH),
            column_width: px(reading.column_width()),
            page_margin: px(editor::PAGE_MARGIN),
            toolbar_height: px(window::TOOLBAR_HEIGHT),
            toolbar_least_width: px(window::TOOLBAR_LEAST_WIDTH),
            tool_size: px(window::TOOL_SIZE),
            tool_gap: px(window::TOOL_GAP),
            tool_corner: px(window::TOOL_CORNER),
            icon_size: px(window::ICON_SIZE),
            dimmed_opacity: window::DIMMED_OPACITY,
            style_button_width: px(window::STYLE_BUTTON_WIDTH),
            style_button_padding: px(window::STYLE_BUTTON_PADDING),
            separator_height: px(window::SEPARATOR_HEIGHT),
            separator_margin: px(window::SEPARATOR_MARGIN),
            floating_corner: px(window::FLOATING_CORNER),
            floating_margin: px(window::FLOATING_MARGIN),
            menu_padding: px(window::MENU_PADDING),
            menu_row_height: px(window::MENU_ROW_HEIGHT),
            menu_row_padding: px(window::MENU_ROW_PADDING),
            style_menu_width: px(window::STYLE_MENU_WIDTH),
            spelling_menu_width: px(window::SPELLING_MENU_WIDTH),
            style_menu_text_size: px(window::STYLE_MENU_TEXT_SIZE),
            style_menu_headings: window::STYLE_MENU_HEADINGS
                .map(|(size, weight)| (px(size), FontWeight(weight))),
            view_button_width: px(window::VIEW_BUTTON_WIDTH),
            focus_button_width: px(window::FOCUS_BUTTON_WIDTH),
            button_icon_gap: px(window::BUTTON_ICON_GAP),
            options_width: px(window::OPTIONS_WIDTH),
            planet_options_width: px(window::PLANET_OPTIONS_WIDTH),
            options_padding: px(window::OPTIONS_PADDING),
            options_gap: px(window::OPTIONS_GAP),
            option_height: px(window::OPTION_HEIGHT),
            option_corner: px(window::OPTION_CORNER),
            choice_margin: px(window::CHOICE_MARGIN),
            choice_padding: px(window::CHOICE_PADDING),
            choice_gap: px(window::CHOICE_GAP),
            card_padding: px(window::CARD_PADDING),
            choice_focus_width: px(window::CHOICE_FOCUS_WIDTH),
            font_sample_size: px(window::FONT_SAMPLE_SIZE),
            font_sample_height: px(window::FONT_SAMPLE_HEIGHT),
            small_size_letter: px(small_letter),
            large_size_letter: px(large_letter),
            size_button_width: px(window::SIZE_BUTTON_WIDTH),
            planet_pixel: px(window::PLANET_PIXEL),
            planet_size: px(window::PLANET_PIXEL) * ICON_SIZE as f32,
            horizon_pixel: px(window::HORIZON_PIXEL),
            horizon_height: px(window::HORIZON_PIXEL) * HORIZON_HEIGHT as f32,
            horizon_least_window_height: px(window::HORIZON_LEAST_WINDOW_HEIGHT),
            horizon_turn: window::HORIZON_TURN,
            horizon_step: window::HORIZON_STEP,
            field_padding: px(window::FIELD_PADDING),
            field_line_height: window::FIELD_LINE_HEIGHT,
            find_field_width: px(window::FIND_FIELD_WIDTH),
            link_field_width: px(window::LINK_FIELD_WIDTH),
            found_count_width: px(window::FOUND_COUNT_WIDTH),
            cursor_width: px(editor::CURSOR_WIDTH),
            selection_bar_padding: px(window::SELECTION_BAR_PADDING),
            selection_bar_distance: px(window::SELECTION_BAR_DISTANCE),
            tooltip_padding: area(window::TOOLTIP_PADDING),
            tools_height: px(window::TOP_ROW_HEIGHT + window::TOOLBAR_HEIGHT),
            fade: window::FADE,
            tools_pause: window::TOOLS_PAUSE,
            modifier_pause: window::MODIFIER_PAUSE,
            mouse_tolerance: px(window::MOUSE_TOLERANCE),
        }
    }
}

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NextButton, Some(KEY_CONTEXT)),
        KeyBinding::new("right", NextButton, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousButton, Some(KEY_CONTEXT)),
        KeyBinding::new("left", PreviousButton, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", LeaveBar, Some(KEY_CONTEXT)),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WordCount {
    pub all: usize,
    /// Only with a selection.
    pub selected: Option<usize>,
}

impl fmt::Display for WordCount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(selected) = self.selected {
            write!(formatter, "{} of ", with_separators(selected))?;
        }
        let unit = if self.all == 1 { "word" } else { "words" };
        write!(formatter, "{} {unit}", with_separators(self.all))
    }
}

pub(crate) fn with_separators(number: usize) -> String {
    let digits = number.to_string();
    let mut separated = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            separated.push(',');
        }
        separated.push(digit);
    }
    separated
}

/// Where the button for the sidebar is, from the left of the window. The system hides its own
/// buttons in full screen.
pub(crate) fn sidebar_button_start(is_full_screen: bool, tokens: &WindowTokens) -> Pixels {
    if is_full_screen {
        tokens.side_padding
    } else {
        tokens.system_buttons_width
    }
}

/// Where there's space beside the system's buttons and the one for the sidebar.
pub(crate) fn after_sidebar_button(is_full_screen: bool, tokens: &WindowTokens) -> Pixels {
    let start = sidebar_button_start(is_full_screen, tokens);
    start + tokens.tool_size + tokens.sidebar_button_gap
}

/// A part of the window to move it by, in place of the system's title bar.
pub(crate) fn window_handle(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::TitleBar)
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 {
                window.titlebar_double_click();
            } else {
                window.start_window_move();
            }
        })
}

/// The row at the top, over the draft.
pub(crate) fn top_row(start: Pixels, tokens: &WindowTokens) -> Stateful<Div> {
    window_handle("top row")
        .flex()
        .flex_none()
        .items_center()
        .h(tokens.top_row_height)
        .pl(start)
        .pr(tokens.side_padding)
        .bg(tokens.page)
        .font_family(tokens.font.clone())
        .text_size(tokens.text_size)
}

pub(crate) fn bottom_row(
    word_count: Option<WordCount>,
    problem: Option<SharedString>,
    state: &'static str,
    width: Pixels,
    tokens: &WindowTokens,
) -> impl IntoElement {
    let words = |id: &'static str, role: Role, words: SharedString| {
        div()
            .id(id)
            .debug_selector(|| id.into())
            .role(role)
            .aria_label(words.clone())
            .child(words)
    };
    // A label, because screen readers can read out a status whenever it changes.
    let word_count = word_count.map(|count| {
        words("word count", Role::Label, count.to_string().into())
            .flex_none()
            .text_color(tokens.quiet_text)
    });
    let state = words("saved state", Role::Status, state.into())
        .flex_none()
        .ml_auto()
        .text_color(tokens.quietest_text);
    let problem = problem.map(|problem| {
        words("problem", Role::Status, problem)
            .min_w_0()
            .text_color(tokens.text)
    });
    let (above, beside) = if width < tokens.problem_beside_width {
        (problem, None)
    } else {
        (None, problem.map(Styled::flex_1))
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .bg(tokens.page)
        .font_family(tokens.font.clone())
        .text_size(tokens.small_text_size)
        .children(above.map(|problem| problem.px(tokens.side_padding).pt(tokens.bar_padding)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(tokens.side_padding)
                .min_h(tokens.bottom_row_height)
                .px(tokens.side_padding)
                .py(tokens.bar_padding)
                .children(word_count)
                .children(beside)
                .child(state),
        )
}

type OnClick = fn(&mut DraftWindow, &mut Window, &mut Context<DraftWindow>);

/// The focus of each answer to a conflict.
pub(crate) struct ConflictButtons {
    pub keep_mine: FocusHandle,
    keep_theirs: FocusHandle,
    save_as_another: FocusHandle,
}

impl ConflictButtons {
    pub fn new(cx: &App) -> Self {
        let button = || cx.focus_handle().tab_stop(true);
        Self {
            keep_mine: button(),
            keep_theirs: button(),
            save_as_another: button(),
        }
    }

    pub fn have_focus(&self, window: &Window) -> bool {
        let mut buttons = [&self.keep_mine, &self.keep_theirs, &self.save_as_another].into_iter();
        buttons.any(|button| button.is_focused(window))
    }

    /// Whether the focus is on a button that isn't there with this conflict, or without one.
    pub fn have_lost_focus(&self, conflict: Option<&Theirs>, window: &Window) -> bool {
        let is_theirs_focused = self.keep_theirs.is_focused(window);
        match conflict {
            None => self.have_focus(window),
            Some(theirs) => is_theirs_focused && !can_use(theirs),
        }
    }
}

fn can_use(theirs: &Theirs) -> bool {
    *theirs != Theirs::NotText
}

/// Asks which text to keep.
pub(crate) fn conflict_bar(
    theirs: &Theirs,
    focus: &ConflictButtons,
    tokens: &WindowTokens,
    cx: &mut Context<DraftWindow>,
) -> impl IntoElement {
    let message = CONFLICT;
    let buttons: [(&'static str, OnClick, &FocusHandle, bool); 3] = [
        ("Keep mine", DraftWindow::keep_mine, &focus.keep_mine, true),
        (
            "Use theirs",
            DraftWindow::keep_theirs,
            &focus.keep_theirs,
            can_use(theirs),
        ),
        (
            "Save mine as another file",
            DraftWindow::save_as_another,
            &focus.save_as_another,
            true,
        ),
    ];
    let buttons = buttons
        .into_iter()
        .filter(|(_, _, _, is_shown)| *is_shown)
        .map(|(label, on_click, focus, _)| {
            let on_click = cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_editor(window, cx);
                on_click(this, window, cx);
            });
            div()
                .id(label)
                .track_focus(focus)
                .role(Role::Button)
                .aria_label(label)
                .flex()
                .flex_none()
                .items_center()
                .h(tokens.button_height)
                .px(tokens.button_padding)
                .rounded(tokens.corner)
                .bg(tokens.control)
                .border(tokens.line_width)
                .border_color(tokens.control_line)
                .focus(|style| style.border_color(tokens.focus_line))
                .on_click(on_click)
                .child(label)
        })
        .collect::<Vec<_>>();
    div()
        .id("conflict")
        .role(Role::Group)
        .aria_label(message)
        .key_context(KEY_CONTEXT)
        .on_action(|_: &NextButton, window, cx| window.focus_next(cx))
        .on_action(|_: &PreviousButton, window, cx| window.focus_prev(cx))
        .on_action(cx.listener(|this, _: &LeaveBar, window, cx| this.focus_editor(window, cx)))
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(tokens.gap)
        .px(tokens.side_padding)
        .py(tokens.bar_padding)
        .bg(tokens.surface)
        .border_b(tokens.line_width)
        .border_color(tokens.line)
        .font_family(tokens.font.clone())
        .text_size(tokens.text_size)
        .text_color(tokens.text)
        .child(
            div()
                .id("conflict message")
                .role(Role::Alert)
                .aria_label(message)
                .child(message),
        )
        .children(buttons)
}
