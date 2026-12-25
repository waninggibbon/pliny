use gpui::{Hsla, Pixels, SharedString, px, rgb};

/// Every color, font and size the editor draws with.
#[derive(Clone, Debug, PartialEq)]
pub struct Tokens {
    pub page: Hsla,
    pub text: Hsla,
    /// Markdown symbols in faded mode, and list markers.
    pub faded: Hsla,
    pub link: Hsla,
    pub line: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
    pub passage_tint: Hsla,
    pub passage_line: Hsla,

    pub reading_font: SharedString,
    pub code_font: SharedString,

    pub text_size: Pixels,
    pub code_size: Pixels,
    pub reference_size: Pixels,
    pub heading_sizes: [Pixels; 6],
    /// A multiple of the text's size.
    pub line_height: f32,
    pub blank_line_height: Pixels,

    pub column_width: Pixels,
    pub page_margin: Pixels,
    pub indent: Pixels,
    pub marker_gap: Pixels,
    pub quote_line_width: Pixels,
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
    pub fn light() -> Self {
        Self {
            page: rgb(0xffffff).into(),
            text: rgb(0x1a1a1a).into(),
            faded: rgb(0x8a8a8a).into(),
            link: rgb(0x992f66).into(),
            line: rgb(0xd1d1d1).into(),
            cursor: rgb(0x992f66).into(),
            selection: rgb(0xf5c7da).into(),
            passage_tint: rgb(0xfee8f1).into(),
            passage_line: rgb(0xbc608b).into(),
            reading_font: "Georgia".into(),
            code_font: "Menlo".into(),
            text_size: px(19.),
            code_size: px(16.),
            reference_size: px(13.),
            heading_sizes: [px(34.), px(27.), px(23.), px(20.), px(19.), px(19.)],
            line_height: 1.62,
            blank_line_height: px(18.),
            column_width: px(620.),
            page_margin: px(40.),
            indent: px(28.),
            marker_gap: px(8.),
            quote_line_width: px(3.),
            cell_padding: px(10.),
            line_width: px(1.),
            cursor_width: px(2.),
            cursor_height: 1.25,
            line_break_width: px(6.),
            passage_line_width: px(1.5),
        }
    }

    /// The size of a heading's text, from level 1 to 6.
    pub fn heading_size(&self, level: u8) -> Pixels {
        self.heading_sizes
            .get(usize::from(level).saturating_sub(1))
            .copied()
            .unwrap_or(self.text_size)
    }
}
