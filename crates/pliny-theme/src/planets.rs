//! The pixel art, as data and rules. Each planet has an icon that's drawn by hand, and a surface
//! that the horizon at the foot of the sidebar is worked out from.

use crate::{Color, Planet, Shade};

/// Colors on a grid, or nothing where the background shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drawing {
    width: usize,
    height: usize,
    pixels: Vec<Option<Color>>,
}

impl Drawing {
    fn new(width: usize, height: usize, at: impl Fn(usize, usize) -> Option<Color>) -> Self {
        let rows = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        Self {
            width,
            height,
            pixels: rows.map(|(x, y)| at(x, y)).collect(),
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Returns nothing past an edge too.
    pub fn at(&self, x: usize, y: usize) -> Option<Color> {
        let index = y.checked_mul(self.width)?.checked_add(x)?;
        self.pixels
            .get(index)
            .copied()
            .flatten()
            .filter(|_| x < self.width)
    }
}

/// How many drawn pixels an icon has across and down.
pub const ICON_SIZE: usize = 16;

struct Icon {
    /// One letter for each pixel, in the middle of the grid.
    rows: &'static [&'static str],
    inks: &'static [(char, u32)],
    /// What an ink is at the edge of the planet in light mode, if it would fade into the page.
    pale_inks: &'static [(char, u32)],
}

pub fn icon(planet: Planet, shade: Shade) -> Drawing {
    let icon = match planet {
        Planet::Terra => &TERRA,
        Planet::Mars => &MARS,
        Planet::Jupiter => &JUPITER,
        Planet::Saturn => &SATURN,
        Planet::Uranus => &URANUS,
        Planet::Neptune => &NEPTUNE,
        Planet::Pluto => &PLUTO,
        Planet::Luna => &LUNA,
    };
    let width = icon.rows.first().map_or(0, |row| row.len());
    let left = ICON_SIZE.saturating_sub(width) / 2;
    let top = ICON_SIZE.saturating_sub(icon.rows.len()) / 2;
    let letter = |x: Option<usize>, y: Option<usize>| {
        let row = icon.rows.get(y?.checked_sub(top)?)?;
        let letter = row.chars().nth(x?.checked_sub(left)?)?;
        (letter != '.').then_some(letter)
    };
    let ink = |inks: &[(char, u32)], letter| {
        let found = inks.iter().find(|(ink, _)| *ink == letter);
        found.map(|(_, color)| Color(*color))
    };
    Drawing::new(ICON_SIZE, ICON_SIZE, |x, y| {
        let here = letter(Some(x), Some(y))?;
        let is_edge = [
            letter(x.checked_sub(1), Some(y)),
            letter(Some(x + 1), Some(y)),
            letter(Some(x), y.checked_sub(1)),
            letter(Some(x), Some(y + 1)),
        ]
        .contains(&None);
        let pale = (is_edge && shade == Shade::Light).then(|| ink(icon.pale_inks, here));
        pale.flatten().or_else(|| ink(icon.inks, here))
    })
}

const TERRA: Icon = Icon {
    rows: &[
        "....wwwg....",
        "..oogggwoO..",
        ".ogggggoooO.",
        ".ogggGooogG.",
        "oooggooOgggG",
        "ooooGooOgggG",
        "oooogggOOgGD",
        "oooogggGOGOD",
        ".ooogggGOOD.",
        ".OooggGOODD.",
        "..OOgGODDD..",
        "....wwOD....",
    ],
    inks: &[
        ('w', 0xf4fbff),
        ('o', 0x3aa0ea),
        ('O', 0x1670c4),
        ('D', 0x0c3f86),
        ('g', 0x5fc552),
        ('G', 0x23894a),
    ],
    pale_inks: &[('w', 0x9cc6e6)],
};

const MARS: Icon = Icon {
    rows: &[
        "....wwww....",
        "..mmmwwmrr..",
        ".mmmmmmmrrr.",
        ".mmRRRmmmrR.",
        "mmRRRRRmmrrR",
        "mmmmRRmmmrrR",
        "mmmmmmmmrrRR",
        "mrrmmmRRRrRR",
        ".mmrRRRrrRR.",
        ".mmmmrrrRRD.",
        "..rmmrrRRD..",
        "....RRDD....",
    ],
    inks: &[
        ('w', 0xfff1e6),
        ('m', 0xf0773f),
        ('r', 0xd1512a),
        ('R', 0xa23420),
        ('D', 0x6e2019),
    ],
    pale_inks: &[('w', 0xe3ad90)],
};

const JUPITER: Icon = Icon {
    rows: &[
        "....cccC....",
        "..cccccCCC..",
        ".oooooooobb.",
        ".cccccccCCC.",
        "ccccccccCCCC",
        "obooooobbbbB",
        "bbbbbbbbbBBB",
        "ccccccsssCCC",
        ".ccccosssbC.",
        ".oooooossbb.",
        "..cccccCCC..",
        "....obbB....",
    ],
    inks: &[
        ('c', 0xffe9c9),
        ('C', 0xeec28e),
        ('o', 0xe8954a),
        ('b', 0xb9652f),
        ('B', 0x7f4326),
        ('s', 0xd8432b),
    ],
    pale_inks: &[('c', 0xe3b27c), ('C', 0xd59c62)],
};

const SATURN: Icon = Icon {
    rows: &[
        "................",
        "................",
        ".....cccy.....rr",
        "....cccyyyo.rrRr",
        "...cccyyyyoRR.r.",
        "...yyyyyyoRR.rr.",
        "...cccyyRRoRrr..",
        "...yyRRRrrrro...",
        "..RRRrrrryyoo...",
        ".rRrryyyyooob...",
        "rr.r.yyyooob....",
        "rrrr..ooob......",
        ".rr.............",
        "................",
    ],
    inks: &[
        ('c', 0xfff0b8),
        ('y', 0xf7cf55),
        ('o', 0xd89f2e),
        ('b', 0x96661f),
        ('r', 0xe9c987),
        ('R', 0xae8443),
    ],
    pale_inks: &[('c', 0xefc044), ('y', 0xe9b93c), ('r', 0xc79a52)],
};

const URANUS: Icon = Icon {
    rows: &[
        ".........r......",
        ".........r......",
        "......aauR......",
        "....aaauRuuu....",
        "...aaauuRuuuU...",
        "...aauuuRuuUU...",
        "..aauuuuRuUUUU..",
        "..uuuuuRUUUUUU..",
        "..uuuuuRUUUUUD..",
        "..uuuuURUUUUDD..",
        "...uuUURUUUDD...",
        "...uUUURUUDDD...",
        "....UURUUDDD....",
        "......RUDD......",
        "......r.........",
        "......r.........",
    ],
    inks: &[
        ('a', 0xe2fbff),
        ('u', 0x93e6f0),
        ('U', 0x4fc3d9),
        ('D', 0x2587a8),
        ('r', 0x5fa9bd),
        ('R', 0xf2feff),
    ],
    pale_inks: &[('a', 0x7fd3e0), ('u', 0x6fcbda), ('R', 0x5fa9bd)],
};

const NEPTUNE: Icon = Icon {
    rows: &[
        "....aann....",
        "..aaannnnN..",
        ".aawwwnnnNN.",
        ".aannnnnNNN.",
        "annnnnnnnNND",
        "nnnDDnnwwNND",
        "nnDDDDnnNNDD",
        "nnwwwnnNNNDD",
        ".nnnnnNNNDD.",
        ".NnnwwNNDDE.",
        "..NNNNNDDE..",
        "....DDDE....",
    ],
    inks: &[
        ('a', 0xa9c2ff),
        ('n', 0x5a7df2),
        ('N', 0x3450d2),
        ('D', 0x1f2d92),
        ('E', 0x141c60),
        ('w', 0xf3f6ff),
    ],
    pale_inks: &[('a', 0x86a5f8)],
};

const PLUTO: Icon = Icon {
    rows: &[
        "....pppp....",
        "..pppppqqq..",
        ".ppqqpppqqq.",
        ".pqqqqpppqq.",
        "pqQQppppppqQ",
        "QQRpwwpwwqqQ",
        "RRQwwwwwwWqQ",
        "RQqwwwwwwWqQ",
        ".QqqwwwwqqQ.",
        ".qqqqwwWqQQ.",
        "..qqqqWqQQ..",
        "....qQQQ....",
    ],
    inks: &[
        ('p', 0xf3b7b4),
        ('q', 0xd78690),
        ('Q', 0xa65168),
        ('R', 0x7a3049),
        ('w', 0xfff3ea),
        ('W', 0xf6d9cd),
    ],
    pale_inks: &[('p', 0xdf959a)],
};

const LUNA: Icon = Icon {
    rows: &[
        "....wwll....",
        "..wwwllllm..",
        ".wwmmmlllmm.",
        ".wmmmmmllmd.",
        "wwmmmmllllmd",
        "wlmmmllmmlmd",
        "wllmllmmmmdd",
        "llllllmmmmdd",
        ".lwllllmmdd.",
        ".llllmlmddD.",
        "..lllmmddD..",
        "....mddD....",
    ],
    inks: &[
        ('w', 0xececec),
        ('l', 0xcfcfcf),
        ('m', 0xa3a3a3),
        ('d', 0x787878),
        ('D', 0x4c4c4c),
    ],
    pale_inks: &[('w', 0xb0b0b0), ('l', 0xadadad)],
};

/// How many drawn pixels the horizon has from the top of the planet down.
pub const HORIZON_HEIGHT: usize = 48;

/// In drawn pixels. The middle of the planet is far below the part that shows.
const RADIUS: f64 = 96.;
/// The space above the planet, for the curve to start in.
const SKY: f64 = 8.;
/// Where the top of the planet is, as a part of the width.
const TOP_PLACE: f64 = 0.56;
/// How far in from the edge the light reaches.
const LIGHT_DEPTH: f64 = 50.;
const RIM_WIDTH: f64 = 1.1;
/// The least a rim has to differ from the sidebar behind it, as a part of full brightness.
const RIM_BRIGHTNESS: f64 = 0.74;

/// Five colors, from light to dark.
type Ramp = [u32; 5];

/// The top of a planet, brightest at its edge and darker below. It's `width` drawn pixels wide.
/// `turn` is how far the planet has turned around its axis, in degrees. The surface moves from left
/// to right, and the light and the edge stay where they are.
pub fn horizon(planet: Planet, shade: Shade, width: usize, turn: f64) -> Drawing {
    let center_x = (width as f64 * TOP_PLACE).round();
    let center_y = SKY + RADIUS;
    let tilt = match planet {
        Planet::Terra => 18_f64,
        Planet::Mars => 20.,
        Planet::Jupiter => 4.,
        Planet::Saturn | Planet::Luna => 0.,
        Planet::Uranus => 74.,
        Planet::Neptune => 22.,
        Planet::Pluto => -8.,
    }
    .to_radians();
    Drawing::new(width, HORIZON_HEIGHT, |column, row| {
        let x = (column as f64 + 0.5 - center_x) / RADIUS;
        let y = (center_y - row as f64 - 0.5) / RADIUS;
        let distance = x * x + y * y;
        if distance > 1. {
            return None;
        }
        let toward = (1. - distance).sqrt();
        let across = x * tilt.cos() + y * tilt.sin();
        let up = y * tilt.cos() - x * tilt.sin();
        let place = Place {
            longitude: around(across.atan2(toward).to_degrees() - turn),
            latitude: up.clamp(-1., 1.).asin().to_degrees(),
        };
        let ramp = surface(planet, place);
        let depth = (1. - distance.sqrt()) * RADIUS;
        if shade == Shade::Light && depth < RIM_WIDTH {
            return rim(&ramp);
        }
        let step = depth / LIGHT_DEPTH * 4.6 - 0.3 + x.abs() * 1.4 + threshold(column, row);
        // The numbers are small and not negative, so this only rounds down.
        let step = (step.max(0.) as usize).min(ramp.len() - 1);
        ramp.get(step).copied().map(Color)
    })
}

/// The lightest of the darker steps that shows against a light sidebar.
fn rim(ramp: &Ramp) -> Option<Color> {
    let brightness = |color: u32| {
        let channel = |shift: u32| f64::from(color >> shift & 0xff) / 255.;
        0.3 * channel(16) + 0.59 * channel(8) + 0.11 * channel(0)
    };
    let mut darker = ramp.iter().skip(2);
    let found = darker.find(|color| brightness(**color) < RIM_BRIGHTNESS);
    found.copied().map(Color)
}

/// Ordered dithering: how much is added at each place before rounding down.
fn threshold(column: usize, row: usize) -> f64 {
    const ORDER: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    let place = ORDER.get(row % 4 * 4 + column % 4);
    (f64::from(place.copied().unwrap_or_default()) + 0.5) / 16.
}

/// The same longitude, from -180 up to 180.
fn around(longitude: f64) -> f64 {
    (longitude + 180.).rem_euclid(360.) - 180.
}

/// In degrees. Longitude is from -180 up to 180, with the middle of the side that shows at zero until
/// the planet turns.
#[derive(Clone, Copy)]
struct Place {
    longitude: f64,
    latitude: f64,
}

impl Place {
    fn distance_to(self, longitude: f64, latitude: f64) -> f64 {
        let across = around(self.longitude - longitude);
        (across * self.latitude.to_radians().cos()).hypot(self.latitude - latitude)
    }
}

fn surface(planet: Planet, place: Place) -> Ramp {
    let Place {
        longitude,
        latitude,
    } = place;
    match planet {
        Planet::Terra => terra(place),
        Planet::Mars => {
            let cap = 76. + clouds(place, 30, 3) * 9.;
            let stretched = Place {
                latitude: latitude * 1.3,
                ..place
            };
            if latitude > cap {
                FROST
            } else if clouds(stretched, 14, 11) > 0.6 {
                BASALT
            } else {
                RUST
            }
        }
        Planet::Jupiter => {
            let band = latitude + (clouds(place, 30, 5) - 0.5) * 9.;
            if (7. ..19.).contains(&band) {
                BROWN
            } else if (34. ..42.).contains(&band) || band > 66. {
                AMBER
            } else {
                CREAM
            }
        }
        Planet::Saturn => {
            let band = latitude + (clouds(place, 20, 6) - 0.5) * 3.;
            if (18. ..30.).contains(&band) || (40. ..45.).contains(&band) || band > 58. {
                STRAW
            } else {
                GOLD
            }
        }
        Planet::Uranus => {
            if latitude > 34. + (clouds(place, 14, 2) - 0.5) * 8. {
                PALE
            } else {
                CYAN
            }
        }
        Planet::Neptune => {
            let stretched = Place {
                longitude: longitude + 90.,
                latitude: latitude * 9. + 45.,
            };
            if clouds(stretched, 8, 21) > 0.7 && latitude < 60. {
                WISP
            } else if (25. ..35.).contains(&latitude) {
                INK
            } else {
                BLUE
            }
        }
        Planet::Pluto => {
            let (x, y) = (around(longitude - 8.) / 34., (latitude - 2.) / 34.);
            let round = x * x + y * y - 0.62;
            if round * round * round - x * x * y * y * y < 0. {
                HEART
            } else if clouds(place, 14, 9) < 0.43 {
                WINE
            } else {
                ROSE
            }
        }
        Planet::Luna => luna(place),
    }
}

fn terra(place: Place) -> Ramp {
    /// Turns an ocean and two coasts to the side that shows.
    const TURN: f64 = -32.;
    let place = Place {
        longitude: around(place.longitude + TURN),
        ..place
    };
    let Place {
        longitude,
        latitude,
    } = place;
    let stretched = Place {
        latitude: latitude * 2.6,
        ..place
    };
    if latitude > 76. || clouds(stretched, 14, 40) > 0.665 {
        return ICE;
    }
    if land(place) + (clouds(place, 40, 7) - 0.5) * 0.55 <= 0.5 {
        return SEA;
    }
    let north = 33. - (longitude - 58.).max(0.);
    let is_desert = (13. ..north).contains(&latitude) && longitude >= -20.;
    if is_desert { SAND } else { GRASS }
}

/// The land on Earth, with a letter for every 10 degrees, from north to south.
const LAND: [&str; 18] = [
    "............####....................",
    "......#####.######......###.........",
    ".#############.....#################",
    "..#..########....################.#.",
    "......#######....##############.....",
    "......#####......##.#.#########.....",
    ".......##.#......########.#####.....",
    "........##.......#######.#..##.#....",
    "..........###....######.....##......",
    "..........#####....###......#.##.#..",
    "...........####....####.......###...",
    "...........###.....###.......#####..",
    "...........##......##........#...##..",
    "...........#.......................#",
    "...........#........................",
    "............#.......................",
    ".....###############################",
    "####################################",
];

/// From 0 in the sea to 1 on land, and between them near a coast.
fn land(place: Place) -> f64 {
    let x = ((place.longitude + 180.) / 10. - 0.5).rem_euclid(36.);
    let y = ((90. - place.latitude) / 10. - 0.5).clamp(0., 16.99);
    let at = |column: f64, row: f64| {
        let row = LAND.get(row as usize).copied().unwrap_or_default();
        let letter = row.as_bytes().get(column as usize % 36);
        f64::from(u8::from(letter == Some(&b'#')))
    };
    let (left, top) = (x.floor(), y.floor());
    let blend = |row: f64| mix(at(left, row), at(left + 1., row), x - left);
    mix(blend(top), blend(top + 1.), y - top)
}

fn luna(place: Place) -> Ramp {
    /// Longitude, latitude and radius.
    const CRATERS: [(f64, f64, f64); 9] = [
        (-28., 38., 9.),
        (22., 30., 6.),
        (30., 55., 6.),
        (-38., 60., 4.),
        (122., 58., 5.),
        (152., 35., 6.),
        (178., 46., 8.),
        (-158., 61., 5.),
        (-142., 38., 7.),
    ];
    let distances = CRATERS.map(|(x, y, radius)| place.distance_to(x, y) - radius);
    if distances.iter().any(|distance| *distance < -2.) {
        return MARE;
    }
    if distances.iter().any(|distance| *distance < 0.) {
        return BONE;
    }
    if place.latitude < 65. && clouds(place, 10, 15) > 0.56 {
        MARE
    } else {
        BONE
    }
}

fn mix(one: f64, other: f64, part: f64) -> f64 {
    one * (1. - part) + other * part
}

/// Smooth shapes of many sizes, from 0 to 1. `count` is how many of the largest go around the
/// planet.
fn clouds(place: Place, count: u16, seed: u32) -> f64 {
    const LAYERS: u32 = 4;
    let mut sum = 0.;
    let mut weight = 0.5;
    let mut count = f64::from(count);
    for layer in 0..LAYERS {
        let x = (place.longitude + 180.) / 360. * count;
        let y = (place.latitude + 90.) / 360. * count;
        sum += weight * noise(x, y, count, seed + layer);
        count *= 2.;
        weight /= 2.;
    }
    sum / 0.94
}

/// Goes around after `width`, so that there's no seam at the back of the planet.
fn noise(x: f64, y: f64, width: f64, seed: u32) -> f64 {
    let (left, top) = (x.floor(), y.floor());
    let ease = |part: f64| part * part * (3. - 2. * part);
    let at = |x: f64, y: f64| chance(x.rem_euclid(width) as i32, y as i32, seed);
    let blend = |y: f64| mix(at(left, y), at(left + 1., y), ease(x - left));
    mix(blend(top), blend(top + 1.), ease(y - top))
}

/// A number from 0 to 1 that looks random and is always the same for the same place.
fn chance(x: i32, y: i32, seed: u32) -> f64 {
    let mut number = (x.cast_unsigned().wrapping_mul(374_761_393))
        .wrapping_add(y.cast_unsigned().wrapping_mul(668_265_263))
        .wrapping_add(seed.wrapping_mul(144_269));
    number = (number ^ (number >> 13)).wrapping_mul(1_274_126_177);
    f64::from(number ^ (number >> 16)) / f64::from(u32::MAX)
}

const SEA: Ramp = [0x5cc0f5, 0x2a90e0, 0x1565bd, 0x0d4391, 0x0a2a60];
const GRASS: Ramp = [0x9be06a, 0x55bd4f, 0x249149, 0x13653d, 0x0c4030];
const SAND: Ramp = [0xecd98a, 0xcdb45c, 0x93903f, 0x5c6a35, 0x2f4428];
const ICE: Ramp = [0xffffff, 0xe8f6ff, 0xb9d9f2, 0x7ea6d0, 0x4a6b9d];
const RUST: Ramp = [0xffa068, 0xec6f3b, 0xcb4b28, 0x9a301f, 0x5f1c18];
const BASALT: Ramp = [0xd9683e, 0xb2442a, 0x8c2f20, 0x66201a, 0x401414];
const FROST: Ramp = [0xffffff, 0xfff0e4, 0xf3c9b0, 0xc48670, 0x7b4238];
const CREAM: Ramp = [0xfff6e2, 0xffe6c2, 0xefc493, 0xc08c5c, 0x754a34];
const AMBER: Ramp = [0xffc98a, 0xf0a055, 0xd17a37, 0x9c5128, 0x5c2e1e];
const BROWN: Ramp = [0xe39a5c, 0xc06d38, 0x96502b, 0x6c3620, 0x3f2018];
const GOLD: Ramp = [0xfff6c9, 0xfde28a, 0xf3c247, 0xbf8a2b, 0x6f4a1e];
const STRAW: Ramp = [0xffeda6, 0xf6cd55, 0xdba534, 0xa06d22, 0x5a3a1a];
const PALE: Ramp = [0xf0feff, 0xc1f3f8, 0x84dcea, 0x48adc8, 0x236b8c];
const CYAN: Ramp = [0xdcfbff, 0xa5ebf4, 0x66ccdf, 0x3597b6, 0x1c5b7a];
const BLUE: Ramp = [0x9db6ff, 0x5f82f5, 0x3b57dc, 0x2737a5, 0x171f63];
const INK: Ramp = [0x6f8cf0, 0x4059cf, 0x2a3ba8, 0x1c277a, 0x11174a];
const WISP: Ramp = [0xffffff, 0xe6edff, 0xaabefa, 0x6c82d6, 0x3a489b];
const ROSE: Ramp = [0xffd9d2, 0xf2aeb0, 0xd47f8d, 0x9c4c66, 0x5a2642];
const WINE: Ramp = [0xd98a92, 0xad5268, 0x85354f, 0x5f223b, 0x3a1427];
const HEART: Ramp = [0xffffff, 0xfff1e6, 0xf7d6c8, 0xcf9a98, 0x7c4e62];
const BONE: Ramp = [0xf2f2f2, 0xd9d9d9, 0xb5b5b5, 0x828282, 0x4a4a4a];
const MARE: Ramp = [0xbdbdbd, 0x9c9c9c, 0x7a7a7a, 0x585858, 0x333333];

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 91;

    /// Longitudes go around at whole degrees. Real edges never cross one at these latitudes.
    #[test]
    fn no_planet_has_a_seam() {
        for planet in Planet::ALL {
            for latitude in (0..90).map(|degree| f64::from(degree) + 0.05) {
                for longitude in (-180..180).map(f64::from) {
                    let at = |longitude| {
                        let longitude = around(longitude);
                        surface(
                            planet,
                            Place {
                                longitude,
                                latitude,
                            },
                        )
                    };
                    assert_eq!(
                        at(longitude - 1e-7),
                        at(longitude + 1e-7),
                        "{planet:?} at {longitude}, {latitude}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_turn_ends_where_it_began_without_a_jump() {
        /// More than any planet changes in a degree.
        const MOST: usize = 200;
        for planet in Planet::ALL {
            let at = |turn| horizon(planet, Shade::Light, WIDTH, turn);
            let start = at(0.);
            assert_eq!(at(360.), start, "{planet:?}");
            let mut last = start.clone();
            let mut has_moved = false;
            for step in 1..=360 {
                let next = at(f64::from(step));
                let pixels = last.pixels.iter().zip(&next.pixels);
                let changed = pixels.filter(|(last, next)| last != next).count();
                assert!(changed <= MOST, "{planet:?}: {changed} at step {step}");
                has_moved |= next != start;
                last = next;
            }
            assert!(has_moved, "{planet:?}");
        }
    }

    #[test]
    fn a_planet_keeps_its_outline_while_it_turns() {
        for planet in Planet::ALL {
            let outline = |turn| {
                let drawing = horizon(planet, Shade::Dark, WIDTH, turn);
                let pixels = drawing.pixels.iter();
                pixels.map(Option::is_some).collect::<Vec<_>>()
            };
            assert_eq!(outline(0.), outline(137.), "{planet:?}");
        }
    }
}
