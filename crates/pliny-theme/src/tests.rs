use crate::{Appearance, Color, Colors, Planet, Shade, SheerColor, Side, Theme};

const DESIGN: &str = include_str!("../../../docs/design.md");
const SHADES: [Shade; 2] = [Shade::Light, Shade::Dark];

/// Every planet with its name in the design's tables. Terra is there once for each side.
fn planets() -> Vec<(String, Theme)> {
    let mut planets = Vec::new();
    for planet in Planet::ALL {
        let theme = Theme {
            planet,
            ..Theme::default()
        };
        if planet == Planet::Terra {
            for side in Side::ALL {
                let name = format!("Terra, {}", side.name().to_lowercase());
                planets.push((name, Theme { side, ..theme }));
            }
        } else {
            planets.push((planet.name().into(), theme));
        }
    }
    planets
}

/// The colors in one cell or row of a table.
fn colors(text: &str) -> Vec<Color> {
    let codes = text.split('`').filter_map(|it| it.strip_prefix('#'));
    codes
        .map(|code| Color(u32::from_str_radix(code, 16).unwrap()))
        .collect()
}

#[test]
fn every_planet_has_the_colors_in_the_design() {
    let (_, tables) = DESIGN.split_once("\n## Planet colors\n").unwrap();
    let (light, dark) = tables.split_once("\n### Dark\n").unwrap();
    for (shade, tables) in [(Shade::Light, light), (Shade::Dark, dark)] {
        for (name, theme) in planets() {
            let start = format!("| {name} |");
            let rows = tables.lines().filter(|line| line.starts_with(&start));
            let expected: Vec<Color> = rows.flat_map(colors).collect();
            let it = theme.colors(shade).planet;
            let actual = [
                it.text,
                it.strong_text,
                it.line,
                it.tint,
                it.fill,
                it.fill_hover,
                it.on_fill,
                it.cursor,
                it.selection,
                it.banner,
                it.banner_text,
                it.banner_strong_text,
            ];
            assert_eq!(actual.as_slice(), expected, "{name}, {shade:?}");
        }
    }
}

#[test]
fn every_grey_is_the_one_in_the_design() {
    let (_, table) = DESIGN.split_once("| Used for | Light | Dark |\n").unwrap();
    let rows: Vec<&str> = table.lines().skip(1).take(5).collect();
    for (shade, column) in SHADES.into_iter().zip(2..) {
        let cells = rows.iter().map(|row| row.split('|').nth(column).unwrap());
        let expected: Vec<Color> = cells.flat_map(colors).collect();
        let it = Theme::default().colors(shade).greys;
        let actual = [
            it.page,
            it.panel,
            it.control,
            it.text,
            it.secondary_text,
            it.tertiary_text,
            it.faint_line,
            it.line,
            it.strong_line,
        ];
        assert_eq!(actual.as_slice(), expected, "{shade:?}");
    }
}

#[test]
fn the_spelling_line_is_the_one_in_the_design_and_stands_out() {
    let line = DESIGN
        .lines()
        .find(|line| line.starts_with("**Spelling.**"));
    let expected = colors(line.unwrap());
    for (shade, expected) in SHADES.into_iter().zip(expected) {
        let colors = Theme::default().colors(shade);
        assert_eq!(colors.spelling, expected, "{shade:?}");
        let contrast = contrast(colors.spelling, colors.greys.page);
        assert!(contrast >= 3., "{shade:?} has a contrast of {contrast:.2}");
    }
}

/// How bright a color is, from 0 to 1, as WCAG 2 defines it.
fn luminance(Color(color): Color) -> f64 {
    let channel = |shift: u32| {
        let value = f64::from(color >> shift & 0xff) / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn contrast(one: Color, other: Color) -> f64 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// The color that `sheer` makes on top of `surface`.
fn under(sheer: SheerColor, surface: Color) -> Color {
    let [over @ .., opacity] = sheer.0.to_be_bytes();
    let [_, surface @ ..] = surface.0.to_be_bytes();
    let opacity = u32::from(opacity);
    let mixed = over.iter().zip(surface).map(|(over, surface)| {
        (u32::from(*over) * opacity + u32::from(surface) * (255 - opacity)) / 255
    });
    Color(mixed.fold(0, |color, channel| color << 8 | channel))
}

#[test]
fn contrast_is_the_one_others_calculate() {
    let white = Color(0xffffff);
    assert_eq!(contrast(white, Color(0)), 21.);
    assert!((contrast(Color(0x777777), white) - 4.478).abs() < 0.001);
}

#[test]
fn text_and_markers_stand_out_with_every_planet() {
    let mut problems = Vec::new();
    for shade in SHADES {
        for (name, theme) in planets() {
            let Colors {
                greys,
                overlays,
                planet,
                ..
            } = theme.colors(shade);
            let surfaces = [greys.page, greys.panel, greys.control];
            let mut pairs = vec![
                (4.5, "strong text on tint", planet.strong_text, planet.tint),
                (4.5, "text on fill", planet.on_fill, planet.fill),
                (4.5, "text on hover", planet.on_fill, planet.fill_hover),
                (4.5, "banner text", planet.banner_text, planet.banner),
                (
                    4.5,
                    "strong banner text",
                    planet.banner_strong_text,
                    planet.banner,
                ),
                (4.5, "draft text on tint", greys.text, planet.tint),
                (4.5, "draft text on selection", greys.text, planet.selection),
                (4.5, "quote on tint", greys.secondary_text, planet.tint),
                (
                    4.5,
                    "quote on selection",
                    greys.secondary_text,
                    planet.selection,
                ),
            ];
            for (what, overlay) in [("hovered", overlays.hovered), ("on", overlays.on)] {
                let surface = under(overlay, greys.control);
                pairs.push((4.5, what, greys.text, surface));
                pairs.push((4.5, what, greys.secondary_text, surface));
            }
            let mut on_surfaces = |least, what, color, count| {
                let surfaces = surfaces.iter().take(count);
                pairs.extend(surfaces.map(|surface| (least, what, color, *surface)));
            };
            on_surfaces(4.5, "accent text", planet.text, 3);
            on_surfaces(4.5, "text", greys.text, 3);
            on_surfaces(4.5, "secondary text", greys.secondary_text, 3);
            on_surfaces(4.5, "tertiary text", greys.tertiary_text, 3);
            on_surfaces(3., "cursor", planet.cursor, 2);
            on_surfaces(3., "accent line", planet.line, 3);
            on_surfaces(3., "strong line", greys.strong_line, 3);
            for (least, what, color, surface) in pairs {
                let contrast = contrast(color, surface);
                if contrast < least {
                    problems.push(format!(
                        "{name}, {shade:?}: {what} {color:x?} on {surface:x?} is {contrast:.2}"
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn only_match_system_follows_the_system() {
    let page = |appearance, system| {
        let theme = Theme {
            appearance,
            ..Theme::default()
        };
        theme.colors(system).greys.page
    };
    for system in SHADES {
        assert_eq!(page(Appearance::Light, system), Color(0xffffff));
        assert_eq!(page(Appearance::Dark, system), Color(0x0b0b0b));
    }
    assert_eq!(page(Appearance::MatchSystem, Shade::Light), Color(0xffffff));
    assert_eq!(page(Appearance::MatchSystem, Shade::Dark), Color(0x0b0b0b));
}
