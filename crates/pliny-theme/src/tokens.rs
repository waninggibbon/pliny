//! The values of every token. Nothing else in Pliny has a color, font or size of its own.
//!
//! Sizes and spaces are in pixels that don't depend on the screen's scale.

use crate::{
    Color, FontFile, Greys, Heading, Overlays, PlanetColors, ReadingFont, Shades, SheerColor,
};

pub(crate) const GREYS: Shades<Greys> = Shades {
    light: Greys {
        page: Color(0xffffff),
        panel: Color(0xf5f5f5),
        control: Color(0xffffff),
        text: Color(0x1a1a1a),
        secondary_text: Color(0x525252),
        tertiary_text: Color(0x646464),
        faint_line: Color(0xe4e4e4),
        line: Color(0xd1d1d1),
        strong_line: Color(0x8a8a8a),
    },
    dark: Greys {
        page: Color(0x0b0b0b),
        panel: Color(0x171717),
        control: Color(0x232323),
        text: Color(0xdadada),
        secondary_text: Color(0xb2b2b2),
        tertiary_text: Color(0x999999),
        faint_line: Color(0x2a2a2a),
        line: Color(0x3d3d3d),
        strong_line: Color(0x747474),
    },
};

pub(crate) const OVERLAYS: Shades<Overlays> = Shades {
    light: Overlays {
        hovered: SheerColor(0x0000000d),
        on: SheerColor(0x00000014),
        pressed: SheerColor(0x0000001c),
        shadow: SheerColor(0x00000026),
        near_shadow: SheerColor(0x00000014),
    },
    dark: Overlays {
        hovered: SheerColor(0xffffff0f),
        on: SheerColor(0xffffff17),
        pressed: SheerColor(0xffffff1f),
        shadow: SheerColor(0x000000b3),
        near_shadow: SheerColor(0x00000066),
    },
};

pub(crate) const SPELLING: Shades<Color> = Shades {
    light: Color(0xff3b30),
    dark: Color(0xff453a),
};

/// Takes a planet's two rows in docs/design.md, with the columns in the same order.
const fn planet(accent: [u32; 7], other: [u32; 5]) -> PlanetColors {
    let [text, strong_text, line, tint, fill, fill_hover, on_fill] = accent;
    let [cursor, selection, banner, banner_text, banner_strong_text] = other;
    PlanetColors {
        text: Color(text),
        strong_text: Color(strong_text),
        line: Color(line),
        tint: Color(tint),
        fill: Color(fill),
        fill_hover: Color(fill_hover),
        on_fill: Color(on_fill),
        cursor: Color(cursor),
        selection: Color(selection),
        banner: Color(banner),
        banner_text: Color(banner_text),
        banner_strong_text: Color(banner_strong_text),
    }
}

pub(crate) const TERRA_SEA: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x0067a9, 0x095083, 0x268bd9, 0xe3f0fd, 0x0067a9, 0x00538a, 0xffffff,
        ],
        [0x00a149, 0xb8eec2, 0x004f89, 0xd2e0ef, 0xffffff],
    ),
    dark: planet(
        [
            0x87c1f5, 0xb8d8f7, 0x2e85cb, 0x102b41, 0x5db2fb, 0x9acaf6, 0x141414,
        ],
        [0x34c264, 0x1e4e2b, 0x0a2843, 0xb6cde5, 0xffffff],
    ),
};

pub(crate) const TERRA_LAND: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x00783b, 0x0a5d2e, 0x299e57, 0xdff5e4, 0x007137, 0x005a2b, 0xffffff,
        ],
        [0x008be2, 0xd2e0ed, 0x00542b, 0xb1f0c4, 0xffffff],
    ),
    dark: planet(
        [
            0x4bda80, 0x63f696, 0x319656, 0x12301c, 0x25cb6d, 0x4fe586, 0x141414,
        ],
        [0x53abf6, 0x1c4568, 0x0b2e19, 0x92dfab, 0xffffff],
    ),
};

pub(crate) const MARS: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0xae300c, 0x87270e, 0xdf4f2b, 0xfceae5, 0xc63810, 0xa52d0b, 0xffffff,
        ],
        [0xc63810, 0xedd9d4, 0xa2280a, 0xeed9d3, 0xffffff],
    ),
    dark: planet(
        [
            0xf3a38f, 0xf5c8bd, 0xd25030, 0x441a10, 0xf8866a, 0xf5b1a0, 0x141414,
        ],
        [0xf47e61, 0x6c2c1c, 0x44150a, 0xe5c1b9, 0xffffff],
    ),
};

pub(crate) const JUPITER: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x90511e, 0x703f1a, 0xbc713a, 0xfbebe1, 0xf49248, 0xda7d34, 0x141414,
        ],
        [0xc16e2c, 0xebdad0, 0xe49753, 0x492e17, 0x141414],
    ),
    dark: planet(
        [
            0xeea97a, 0xf2cbb2, 0xb16d3c, 0x392313, 0xf1944f, 0xf0b68f, 0x141414,
        ],
        [0xe58b48, 0x5b3921, 0x36210e, 0xe2c4ad, 0xffffff],
    ),
};

pub(crate) const SATURN: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x796017, 0x5e4a15, 0xa08234, 0xfbedcd, 0xfbca47, 0xe1b435, 0x141414,
        ],
        [0xa38123, 0xebddba, 0xf0cd74, 0x403415, 0x141414],
    ),
    dark: planet(
        [
            0xdcb654, 0xf3d07a, 0x987d37, 0x312812, 0xf8cb52, 0xf8dfa2, 0x141414,
        ],
        [0xc4a041, 0x4e411f, 0x2f250d, 0xe0c890, 0xffffff],
    ),
};

pub(crate) const URANUS: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x2a6e7a, 0x22555f, 0x4793a1, 0xdaf4fa, 0x57d1e7, 0x4cb9cd, 0x141414,
        ],
        [0x3b94a4, 0xc8e4ea, 0x81d3e2, 0x1d3b40, 0x141414],
    ),
    dark: planet(
        [
            0x6ccbde, 0x9ce1f0, 0x488c99, 0x182d31, 0x5fd0e5, 0x85deef, 0x141414,
        ],
        [0x58b4c6, 0x27484f, 0x132b2f, 0x9ed6e0, 0xffffff],
    ),
};

pub(crate) const NEPTUNE: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x2949ea, 0x1a2ec8, 0x5b7fe5, 0xe9eefb, 0x2137e8, 0x1725c2, 0xffffff,
        ],
        [0x2137e8, 0xd8deeb, 0x1825a0, 0xd8deec, 0xffffff],
    ),
    dark: planet(
        [
            0xa4baed, 0xc7d4f2, 0x5679de, 0x102160, 0x8ca9f0, 0xb1c4f0, 0x141414,
        ],
        [0x85a2eb, 0x1c3499, 0x0e1b62, 0xc1cae1, 0xffffff],
    ),
};

pub(crate) const PLUTO: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0xab275c, 0x852147, 0xdd457d, 0xfbe9ed, 0xc32d69, 0xa22456, 0xffffff,
        ],
        [0xc32d69, 0xebd8dd, 0x7d1947, 0xedd8de, 0xffffff],
    ),
    dark: planet(
        [
            0xeea1b6, 0xf2c7d1, 0xcf4778, 0x431826, 0xf183a4, 0xf0afc0, 0x141414,
        ],
        [0xed7b9d, 0x6b283e, 0x421326, 0xe2c0ca, 0xffffff],
    ),
};

pub(crate) const LUNA: Shades<PlanetColors> = Shades {
    light: planet(
        [
            0x2e2e2e, 0x242424, 0x696969, 0xe8e8e8, 0x262626, 0x161616, 0xffffff,
        ],
        [0x262626, 0xd1d1d1, 0x262626, 0xdedede, 0xffffff],
    ),
    dark: planet(
        [
            0xe4e4e4, 0xeeeeee, 0x8c8c8c, 0x2e2e2e, 0xe4e4e4, 0xeeeeee, 0x141414,
        ],
        [0xd4d4d4, 0x424242, 0x262626, 0xcacaca, 0xffffff],
    ),
};

pub mod fonts {
    use super::{FontFile, ReadingFont};

    pub const INTERFACE: &str = "Schibsted Grotesk";
    pub const BOOK: ReadingFont = ReadingFont {
        family: "Source Serif 4 SmText",
        name: "Source Serif 4",
        description: "A book face",
        column_widths: [24.85, 29.35, 33.9],
    };
    pub const CLEAR: ReadingFont = ReadingFont {
        family: "Atkinson Hyperlegible Next",
        name: "Atkinson",
        description: "Clear and open",
        column_widths: [23.65, 27.95, 32.25],
    };
    pub const TYPEWRITER: ReadingFont = ReadingFont {
        family: "Courier Prime",
        name: "Courier Prime",
        description: "A typewriter",
        column_widths: [33., 39., 45.],
    };
    /// It comes with macOS.
    pub const CODE: &str = "Menlo";

    macro_rules! font_file {
        ($path:literal) => {
            FontFile {
                path: $path,
                contents: include_bytes!(concat!("../fonts/", $path)),
            }
        };
    }

    /// Every font above that doesn't come with the system.
    pub static FILES: [FontFile; 13] = [
        font_file!("schibstedgrotesk/SchibstedGrotesk[wght].ttf"),
        font_file!("schibstedgrotesk/SchibstedGrotesk-Italic[wght].ttf"),
        font_file!("sourceserif4/SourceSerif4SmText-Regular.ttf"),
        font_file!("sourceserif4/SourceSerif4SmText-Semibold.ttf"),
        font_file!("sourceserif4/SourceSerif4SmText-Bold.ttf"),
        font_file!("sourceserif4/SourceSerif4SmText-It.ttf"),
        font_file!("sourceserif4/SourceSerif4SmText-BoldIt.ttf"),
        font_file!("atkinsonhyperlegiblenext/AtkinsonHyperlegibleNext[wght].ttf"),
        font_file!("atkinsonhyperlegiblenext/AtkinsonHyperlegibleNext-Italic[wght].ttf"),
        font_file!("courierprime/CourierPrime-Regular.ttf"),
        font_file!("courierprime/CourierPrime-Bold.ttf"),
        font_file!("courierprime/CourierPrime-Italic.ttf"),
        font_file!("courierprime/CourierPrime-BoldItalic.ttf"),
    ];
}

/// The draft.
pub mod editor {
    use super::Heading;

    /// The size of the text until the writer chooses another one. The other sizes here go with this
    /// one, and get larger and smaller with it.
    pub const TEXT_SIZE: u16 = 19;
    /// The smallest and the largest that the writer can choose.
    pub const TEXT_SIZES: (u16, u16) = (15, 26);
    pub const CODE_SIZE: f32 = 16.;
    pub const REFERENCE_SIZE: f32 = 12.5;
    pub const REFERENCE_WEIGHT: f32 = 600.;
    /// For tight, normal and open lines, as multiples of the text's size.
    pub const LINE_HEIGHTS: [f32; 3] = [1.45, 1.62, 1.85];
    pub const BLANK_LINE_HEIGHT: f32 = 18.;
    /// From level 1 to 6.
    pub const HEADINGS: [Heading; 6] = [
        Heading {
            size: 1.72,
            weight: 600.,
            line_height: 1.22,
            space_above: 1.2,
            space_below: 0.4,
        },
        Heading {
            size: 1.24,
            weight: 600.,
            line_height: 1.35,
            space_above: 1.2,
            space_below: 0.,
        },
        Heading {
            size: 1.05,
            weight: 700.,
            line_height: 1.62,
            space_above: 0.5,
            space_below: 0.,
        },
        SMALL_HEADING,
        SMALL_HEADING,
        SMALL_HEADING,
    ];
    const SMALL_HEADING: Heading = Heading {
        size: 1.,
        weight: 700.,
        line_height: 1.62,
        space_above: 0.5,
        space_below: 0.,
    };

    /// The least space beside the text.
    pub const SIDE_MARGIN: f32 = 52.;
    /// The space above and below the text.
    pub const PAGE_MARGIN: f32 = 44.;
    pub const INDENT: f32 = 28.;
    pub const MARKER_GAP: f32 = 8.;
    pub const CELL_PADDING: f32 = 10.;
    pub const LINE_WIDTH: f32 = 1.;
    pub const CURSOR_WIDTH: f32 = 2.;
    /// A multiple of the text's size.
    pub const CURSOR_HEIGHT: f32 = 1.25;
    /// How wide a selected line break looks.
    pub const LINE_BREAK_WIDTH: f32 = 6.;
    pub const PASSAGE_LINE_WIDTH: f32 = 1.5;
}

/// What's around the draft.
pub mod window {
    use std::time::Duration;

    pub const TEXT_SIZE: f32 = 13.;
    pub const SMALL_TEXT_SIZE: f32 = 12.;
    pub const TITLE_WEIGHT: f32 = 500.;
    pub const STRONG_WEIGHT: f32 = 600.;
    /// Width and height.
    pub const SIZE: (f32, f32) = (1080., 820.);
    pub const SMALLEST_SIZE: (f32, f32) = (480., 360.);
    pub const TOP_ROW_HEIGHT: f32 = 48.;
    pub const BOTTOM_ROW_HEIGHT: f32 = 34.;
    /// From the left and top of the window to the close button.
    pub const SYSTEM_BUTTONS: (f32, f32) = (18., 17.);
    /// How much of the top row the system's window buttons take, from the left of the window.
    pub const SYSTEM_BUTTONS_WIDTH: f32 = 86.;

    /// Between the button that opens the sidebar and what's beside it.
    pub const SIDEBAR_BUTTON_GAP: f32 = 10.;
    pub const SIDEBAR_WIDTH: f32 = 272.;
    /// The sidebar goes beside the draft only if that leaves the draft this much.
    pub const DRAFT_LEAST_WIDTH: f32 = SMALLEST_SIZE.0;
    pub const SIDEBAR_TITLE_SIZE: f32 = 14.;
    pub const SIDEBAR_PADDING: f32 = 8.;
    /// From the sidebar's edges to its text.
    pub const SIDEBAR_TEXT_MARGIN: f32 = 18.;
    pub const SIDEBAR_GAP: f32 = 2.;
    pub const SIDEBAR_LINE_HEIGHT: f32 = 20.;
    pub const SIDEBAR_ROW_HEIGHT: f32 = 30.;
    pub const SIDEBAR_PART_HEIGHT: f32 = 28.;
    pub const SIDEBAR_GROUP_HEIGHT: f32 = 26.;
    /// Above a group.
    pub const SIDEBAR_GROUP_GAP: f32 = 18.;
    /// Below the sections of a draft.
    pub const SIDEBAR_PARTS_MARGIN: f32 = 6.;
    pub const SIDEBAR_PART_INDENT: f32 = 12.;
    pub const SIDEBAR_TWIST_WIDTH: f32 = 22.;
    pub const SIDEBAR_MARKER_SIZE: f32 = 6.;

    pub const TAB_HEIGHT: f32 = 32.;
    pub const TAB_GAP: f32 = 2.;
    pub const TAB_PADDING: f32 = 12.;
    /// Tabs get this narrow before some of them don't fit.
    pub const TAB_LEAST_WIDTH: f32 = 120.;
    pub const ACTIVE_TAB_LEAST_WIDTH: f32 = 150.;
    pub const TAB_GREATEST_WIDTH: f32 = 260.;
    pub const TAB_CLOSE_SIZE: f32 = 20.;
    pub const TAB_CLOSE_MARGIN: f32 = 6.;
    pub const TAB_MENU_WIDTH: f32 = 280.;
    /// What the tabs always leave free, to move the window by.
    pub const WINDOW_HANDLE_WIDTH: f32 = 48.;
    /// A problem gets lines of its own if the draft's side of the window is less wide than this.
    pub const PROBLEM_BESIDE_WIDTH: f32 = 760.;
    pub const BAR_PADDING: f32 = 6.;
    pub const SIDE_PADDING: f32 = 12.;
    pub const GAP: f32 = 8.;
    pub const BUTTON_HEIGHT: f32 = 26.;
    pub const BUTTON_PADDING: f32 = 12.;
    pub const CORNER: f32 = 5.;
    pub const LINE_WIDTH: f32 = 1.;

    pub const TOOLBAR_HEIGHT: f32 = 44.;
    /// The toolbar is as wide as the text, but not less than this if the window has the space.
    pub const TOOLBAR_LEAST_WIDTH: f32 = 520.;
    pub const TOOL_SIZE: f32 = 30.;
    pub const TOOL_GAP: f32 = 2.;
    pub const TOOL_CORNER: f32 = 7.;
    pub const ICON_SIZE: f32 = 16.;
    pub const DIMMED_OPACITY: f32 = 0.38;
    pub const STYLE_BUTTON_WIDTH: f32 = 108.;
    pub const STYLE_BUTTON_PADDING: f32 = 9.;
    pub const SEPARATOR_HEIGHT: f32 = 18.;
    pub const SEPARATOR_MARGIN: f32 = 5.;

    /// Menus and other things that float.
    pub const FLOATING_CORNER: f32 = 10.;
    /// The least space between something that floats and an edge of the window.
    pub const FLOATING_MARGIN: f32 = 8.;
    /// How far down a shadow falls and how blurred it is, for the wide one and the near one.
    pub const SHADOW: (f32, f32) = (10., 32.);
    pub const NEAR_SHADOW: (f32, f32) = (2., 6.);
    pub const MENU_PADDING: f32 = 5.;
    pub const MENU_ROW_HEIGHT: f32 = 32.;
    pub const MENU_ROW_PADDING: f32 = 8.;
    pub const STYLE_MENU_WIDTH: f32 = 236.;
    /// The least width of the menu on a misspelled word. Longer suggestions make it wider.
    pub const SPELLING_MENU_WIDTH: f32 = 200.;
    pub const STYLE_MENU_TEXT_SIZE: f32 = 15.;
    /// The size and weight for heading levels 1 to 6.
    pub const STYLE_MENU_HEADINGS: [(f32, f32); 6] = [
        (22., 600.),
        (18., 600.),
        (15.5, 700.),
        (15., 700.),
        (15., 700.),
        (15., 700.),
    ];
    pub const VIEW_BUTTON_WIDTH: f32 = 68.;
    pub const FOCUS_BUTTON_WIDTH: f32 = 78.;
    /// Between an icon on a button and the name beside it.
    pub const BUTTON_ICON_GAP: f32 = 6.;
    pub const OPTIONS_WIDTH: f32 = 332.;
    pub const PLANET_OPTIONS_WIDTH: f32 = 300.;
    pub const OPTIONS_PADDING: f32 = 14.;
    /// Between one option and the next.
    pub const OPTIONS_GAP: f32 = 10.;
    pub const OPTION_HEIGHT: f32 = 30.;
    pub const OPTION_CORNER: f32 = 7.;
    /// Around the choice in a row of them.
    pub const CHOICE_MARGIN: f32 = 1.;
    pub const CHOICE_PADDING: f32 = 10.;
    pub const CHOICE_GAP: f32 = 6.;
    /// The space above and below what's in a font or a planet to choose.
    pub const CARD_PADDING: f32 = 9.;
    /// Around the choice that the keys act on.
    pub const CHOICE_FOCUS_WIDTH: f32 = 2.;
    pub const FONT_SAMPLE_SIZE: f32 = 27.;
    pub const FONT_SAMPLE_HEIGHT: f32 = 32.;
    /// The letters on the buttons that make the text smaller and larger.
    pub const SIZE_LETTERS: (f32, f32) = (12., 17.);
    pub const SIZE_BUTTON_WIDTH: f32 = 34.;

    /// The width and height of one drawn pixel.
    pub const PLANET_PIXEL: f32 = 2.;
    pub const HORIZON_PIXEL: f32 = 3.;
    /// A window that isn't higher than this has no planet at the foot of its sidebar.
    pub const HORIZON_LEAST_WINDOW_HEIGHT: f32 = 720.;
    /// How long the planet at the foot of the sidebar takes to turn around once.
    pub const HORIZON_TURN: Duration = Duration::from_secs(360);
    /// Between one picture of it and the next. A turn is a whole number of these.
    pub const HORIZON_STEP: Duration = Duration::from_millis(500);

    /// The space between the edge of a text field and its text.
    pub const FIELD_PADDING: f32 = 6.;
    /// A multiple of the interface's text size.
    pub const FIELD_LINE_HEIGHT: f32 = 1.4;
    pub const FIND_FIELD_WIDTH: f32 = 220.;
    /// Holds most web addresses whole.
    pub const LINK_FIELD_WIDTH: f32 = 280.;
    /// Holds "1,234 of 5,678" in the interface's small text.
    pub const FOUND_COUNT_WIDTH: f32 = 96.;

    pub const SELECTION_BAR_PADDING: f32 = 2.;
    /// Between the selected text and its bar.
    pub const SELECTION_BAR_DISTANCE: f32 = 8.;
    pub const TOOLTIP_PADDING: (f32, f32) = (8., 4.);

    /// How long the tools take to come or go in focus mode.
    pub const FADE: Duration = Duration::from_millis(280);
    /// How long the tools stay in focus mode once nothing uses them.
    pub const TOOLS_PAUSE: Duration = Duration::from_millis(2600);
    /// How long a modifier key is down before it's more than the start of a shortcut.
    pub const MODIFIER_PAUSE: Duration = Duration::from_millis(400);
    /// The mouse hasn't moved until it's further away than this.
    pub const MOUSE_TOLERANCE: f32 = 4.;
}
