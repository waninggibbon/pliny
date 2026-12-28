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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    pub fn colors(self, system: Shade) -> Colors {
        let shade = self.appearance.fixed_shade().unwrap_or(system);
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
        }
    }
}
