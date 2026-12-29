#![cfg_attr(test, allow(clippy::disallowed_macros))]

pub mod planets;
#[cfg(test)]
mod tests;
pub mod tokens;

/// Red, green and blue, as in `0xrrggbb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u32);

/// Red, green, blue and opacity, as in `0xrrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SheerColor(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shade {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shades<T> {
    pub light: T,
    pub dark: T,
}

impl<T: Copy> Shades<T> {
    fn get(&self, shade: Shade) -> T {
        match shade {
            Shade::Light => self.light,
            Shade::Dark => self.dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Greys {
    pub page: Color,
    /// The sidebar, the side panel and the bars.
    pub panel: Color,
    pub control: Color,
    pub text: Color,
    pub secondary_text: Color,
    pub tertiary_text: Color,
    pub faint_line: Color,
    pub line: Color,
    pub strong_line: Color,
}

/// What goes over the greys, so that a control looks the same on any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overlays {
    pub hovered: SheerColor,
    /// A button that's on, such as Bold in bold text.
    pub on: SheerColor,
    /// A button that the mouse holds down.
    pub pressed: SheerColor,
    /// Under menus and other things that float.
    pub shadow: SheerColor,
    pub near_shadow: SheerColor,
}

/// What `docs/design.md` lists for one planet in light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanetColors {
    /// The first seven are the accent.
    pub text: Color,
    pub strong_text: Color,
    pub line: Color,
    pub tint: Color,
    pub fill: Color,
    pub fill_hover: Color,
    pub on_fill: Color,
    /// This one and the selection are the writer's color.
    pub cursor: Color,
    pub selection: Color,
    pub banner: Color,
    pub banner_text: Color,
    pub banner_strong_text: Color,
}

/// Every color that shows at one time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub greys: Greys,
    pub overlays: Overlays,
    pub planet: PlanetColors,
    /// The line under a misspelled word.
    pub spelling: Color,
}

/// How a heading looks. All but the weight are multiples: the line height of the heading's own
/// size, and the others of the text's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heading {
    pub size: f32,
    /// From 100 to 900.
    pub weight: f32,
    pub line_height: f32,
    /// Added to the blank line that's usually there.
    pub space_above: f32,
    pub space_below: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
    #[default]
    MatchSystem,
}

impl Appearance {
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::MatchSystem];

    /// Saved settings have this too, so it has to stay the same.
    pub fn name(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::MatchSystem => "Match System",
        }
    }

    /// The shade that shows whatever the system does, if there is one.
    pub fn fixed_shade(self) -> Option<Shade> {
        match self {
            Self::Light => Some(Shade::Light),
            Self::Dark => Some(Shade::Dark),
            Self::MatchSystem => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Planet {
    #[default]
    Terra,
    Mars,
    Jupiter,
    Saturn,
    Uranus,
    Neptune,
    Pluto,
    Luna,
}

impl Planet {
    pub const ALL: [Self; 8] = [
        Self::Terra,
        Self::Mars,
        Self::Jupiter,
        Self::Saturn,
        Self::Uranus,
        Self::Neptune,
        Self::Pluto,
        Self::Luna,
    ];

    /// Saved settings have this too, so it has to stay the same.
    pub fn name(self) -> &'static str {
        match self {
            Self::Terra => "Terra",
            Self::Mars => "Mars",
            Self::Jupiter => "Jupiter",
            Self::Saturn => "Saturn",
            Self::Uranus => "Uranus",
            Self::Neptune => "Neptune",
            Self::Pluto => "Pluto",
            Self::Luna => "Luna",
        }
    }
}

/// Which of Terra's two colors is the accent. The other one is the writer's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Side {
    #[default]
    Sea,
    Land,
}

impl Side {
    pub const ALL: [Self; 2] = [Self::Sea, Self::Land];

    /// Saved settings have this too, so it has to stay the same.
    pub fn name(self) -> &'static str {
        match self {
            Self::Sea => "Sea",
            Self::Land => "Land",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Theme {
    pub appearance: Appearance,
    pub planet: Planet,
    /// Terra keeps its side while another planet is chosen.
    pub side: Side,
}

impl Theme {
    /// The one that shows when the system has this one.
    pub fn shade(self, system: Shade) -> Shade {
        self.appearance.fixed_shade().unwrap_or(system)
    }

    pub fn colors(self, system: Shade) -> Colors {
        let shade = self.shade(system);
        let planet = match (self.planet, self.side) {
            (Planet::Terra, Side::Sea) => tokens::TERRA_SEA,
            (Planet::Terra, Side::Land) => tokens::TERRA_LAND,
            (Planet::Mars, _) => tokens::MARS,
            (Planet::Jupiter, _) => tokens::JUPITER,
            (Planet::Saturn, _) => tokens::SATURN,
            (Planet::Uranus, _) => tokens::URANUS,
            (Planet::Neptune, _) => tokens::NEPTUNE,
            (Planet::Pluto, _) => tokens::PLUTO,
            (Planet::Luna, _) => tokens::LUNA,
        };
        Colors {
            greys: tokens::GREYS.get(shade),
            overlays: tokens::OVERLAYS.get(shade),
            planet: planet.get(shade),
            spelling: tokens::SPELLING.get(shade),
        }
    }
}

/// What a reading font is for. Which font that is comes from the tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Face {
    #[default]
    Book,
    Clear,
    Typewriter,
}

impl Face {
    pub const ALL: [Self; 3] = [Self::Book, Self::Clear, Self::Typewriter];

    /// Saved settings have this too, so it has to stay the same.
    pub fn name(self) -> &'static str {
        match self {
            Self::Book => "Book",
            Self::Clear => "Clear",
            Self::Typewriter => "Typewriter",
        }
    }

    pub fn font(self) -> &'static ReadingFont {
        match self {
            Self::Book => &tokens::fonts::BOOK,
            Self::Clear => &tokens::fonts::CLEAR,
            Self::Typewriter => &tokens::fonts::TYPEWRITER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadingFont {
    pub family: &'static str,
    /// What the writer sees.
    pub name: &'static str,
    pub description: &'static str,
    /// The width of the narrow, medium and wide columns, as multiples of the text's size. They hold
    /// about 55, 65 and 75 characters of English.
    pub(crate) column_widths: [f32; 3],
}

/// A font that's built into Pliny.
pub struct FontFile {
    /// Its folder and name, with `/` between them.
    pub path: &'static str,
    pub contents: &'static [u8],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineSpacing {
    Tight,
    #[default]
    Normal,
    Open,
}

impl LineSpacing {
    pub const ALL: [Self; 3] = [Self::Tight, Self::Normal, Self::Open];

    /// Saved settings have this too, so it has to stay the same.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tight => "Tight",
            Self::Normal => "Normal",
            Self::Open => "Open",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Column {
    Narrow,
    #[default]
    Medium,
    Wide,
}

impl Column {
    pub const ALL: [Self; 3] = [Self::Narrow, Self::Medium, Self::Wide];

    /// Saved settings have this too, so it has to stay the same.
    pub fn name(self) -> &'static str {
        match self {
            Self::Narrow => "Narrow",
            Self::Medium => "Medium",
            Self::Wide => "Wide",
        }
    }
}

/// The size of the draft's text, in pixels that don't depend on the screen's scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextSize(u16);

impl TextSize {
    pub const SMALLEST: Self = Self(tokens::editor::TEXT_SIZES.0);
    pub const LARGEST: Self = Self(tokens::editor::TEXT_SIZES.1);

    /// Returns nothing for a size that can't be chosen.
    pub fn new(size: u16) -> Option<Self> {
        let sizes = Self::SMALLEST.0..=Self::LARGEST.0;
        sizes.contains(&size).then_some(Self(size))
    }

    pub fn get(self) -> u16 {
        self.0
    }

    /// The next larger size, or the same if this is the largest.
    pub fn larger(self) -> Self {
        Self::new(self.0.saturating_add(1)).unwrap_or(self)
    }

    /// The next smaller size, or the same if this is the smallest.
    pub fn smaller(self) -> Self {
        Self::new(self.0.saturating_sub(1)).unwrap_or(self)
    }
}

impl Default for TextSize {
    fn default() -> Self {
        Self(tokens::editor::TEXT_SIZE)
    }
}

/// How the draft's text is set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub face: Face,
    pub size: TextSize,
    pub line_spacing: LineSpacing,
    pub column: Column,
}

impl Reading {
    /// A multiple of the text's size.
    pub fn line_height(self) -> f32 {
        let [tight, normal, open] = tokens::editor::LINE_HEIGHTS;
        match self.line_spacing {
            LineSpacing::Tight => tight,
            LineSpacing::Normal => normal,
            LineSpacing::Open => open,
        }
    }

    pub fn column_width(self) -> f32 {
        let [narrow, medium, wide] = self.face.font().column_widths;
        let width = match self.column {
            Column::Narrow => narrow,
            Column::Medium => medium,
            Column::Wide => wide,
        };
        (width * f32::from(self.size.0)).round()
    }
}
