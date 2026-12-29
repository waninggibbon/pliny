use gpui::{Hsla, Pixels, SharedString, px, rgb};
use pliny_theme::{
    Color, Colors, Heading, Reading,
    tokens::{editor, fonts},
};

/// Every color, font and size the editor draws with.
#[derive(Clone, Debug, PartialEq)]
pub struct Tokens {
    pub page: Hsla,
    pub text: Hsla,
    pub quote: Hsla,
    /// Markdown symbols in faded mode.
    pub faded: Hsla,
    /// The bullets and numbers of lists and footnotes.
    pub marker: Hsla,
    pub reference: Hsla,
    pub link: Hsla,
    pub line: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
    pub passage_tint: Hsla,
    pub passage_line: Hsla,
    pub wavy_line: Hsla,
    pub grey_tint: Hsla,
    /// Behind text whose colors are turned around.
    pub inverted: Hsla,
    pub inverted_text: Hsla,

    pub reading_font: SharedString,
    pub code_font: SharedString,
    pub reference_font: SharedString,

    pub text_size: Pixels,
    pub code_size: Pixels,
    pub reference_size: Pixels,
    /// From 100 to 900.
    pub reference_weight: f32,
    /// From level 1 to 6.
    pub headings: [Heading; 6],
    /// A multiple of the text's size.
    pub line_height: f32,
    pub blank_line_height: Pixels,

    pub column_width: Pixels,
    /// The least space beside the text.
    pub side_margin: Pixels,
    /// The space above and below the text.
    pub page_margin: Pixels,
    pub indent: Pixels,
    pub marker_gap: Pixels,
    pub cell_padding: Pixels,
    pub line_width: Pixels,
    pub cursor_width: Pixels,
    /// A multiple of the text's size.
    pub cursor_height: f32,
    /// How wide a selected line break looks.
    pub line_break_width: Pixels,
    pub passage_line_width: Pixels,
}

impl Tokens {
    pub fn new(colors: Colors, reading: Reading) -> Self {
        let Colors {
            greys,
            planet,
            spelling,
            ..
        } = colors;
        let color = |Color(color)| rgb(color).into();
        let text_size = f32::from(reading.size.get());
        let scaled = |size: f32| px(size * text_size / f32::from(editor::TEXT_SIZE));
        let line_height = reading.line_height();
        Self {
            page: color(greys.page),
            text: color(greys.text),
            quote: color(greys.secondary_text),
            faded: color(greys.tertiary_text),
            marker: color(greys.secondary_text),
            reference: color(greys.secondary_text),
            link: color(planet.text),
            line: color(greys.line),
            cursor: color(planet.cursor),
            selection: color(planet.selection),
            passage_tint: color(planet.tint),
            passage_line: color(planet.line),
            wavy_line: color(spelling),
            grey_tint: color(greys.line),
            inverted: color(greys.text),
            inverted_text: color(greys.page),
            reading_font: reading.face.font().family.into(),
            code_font: fonts::CODE.into(),
            reference_font: fonts::INTERFACE.into(),
            text_size: px(text_size),
            code_size: scaled(editor::CODE_SIZE),
            reference_size: scaled(editor::REFERENCE_SIZE),
            reference_weight: editor::REFERENCE_WEIGHT,
            headings: editor::HEADINGS.map(|heading| Heading {
                line_height: heading.line_height.min(line_height),
                ..heading
            }),
            line_height,
            blank_line_height: scaled(editor::BLANK_LINE_HEIGHT).round(),
            column_width: px(reading.column_width()),
            side_margin: px(editor::SIDE_MARGIN),
            page_margin: px(editor::PAGE_MARGIN),
            indent: scaled(editor::INDENT).round(),
            marker_gap: scaled(editor::MARKER_GAP).round(),
            cell_padding: scaled(editor::CELL_PADDING).round(),
            line_width: px(editor::LINE_WIDTH),
            cursor_width: px(editor::CURSOR_WIDTH),
            cursor_height: editor::CURSOR_HEIGHT,
            line_break_width: px(editor::LINE_BREAK_WIDTH),
            passage_line_width: px(editor::PASSAGE_LINE_WIDTH),
        }
    }

    /// `level` is from 1 to 6.
    pub(crate) fn heading(&self, level: u8) -> Option<&Heading> {
        self.headings.get(usize::from(level).checked_sub(1)?)
    }
}
