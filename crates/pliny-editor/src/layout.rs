use std::{ops::Range, rc::Rc};

use gpui::{App, Bounds, Pixels, Point, Window};

use crate::{
    editor_host_layout::EditorHostLayout, own_layout::OwnLayout, piece::Piece, tokens::Tokens,
};

/// Which code lays text out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LayoutKind {
    Own,
    /// GPUI Kit's `editor_host`.
    EditorHost,
}

impl LayoutKind {
    pub const ALL: [Self; 2] = [Self::Own, Self::EditorHost];

    pub(crate) fn build(self, tokens: &Rc<Tokens>, cx: &mut App) -> Box<dyn TextLayout> {
        match self {
            Self::Own => Box::new(OwnLayout::new(tokens.clone())),
            Self::EditorHost => Box::new(EditorHostLayout::new(tokens.clone(), cx)),
        }
    }
}

/// Lays out the pieces of a document that are on screen, or near it.
///
/// Each frame calls these in the order they're listed. A piece is known by its slot, which counts
/// from zero in the order the frame laid them out.
pub(crate) trait TextLayout {
    /// A frame can start again before it's painted.
    fn start_frame(&mut self);

    /// Returns the piece's height.
    fn lay_out(
        &mut self,
        piece: &Rc<Piece>,
        width: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Pixels;

    fn prepaint(&mut self, slot: usize, origin: Point<Pixels>, window: &mut Window, cx: &mut App);

    /// Where the piece's text is. There may be none before [`TextLayout::prepaint`].
    fn geometry(&self, slot: usize) -> Option<&dyn Geometry>;

    fn paint(&mut self, slot: usize, window: &mut Window, cx: &mut App) -> gpui::Result<()>;
}

/// Where the text of one piece is, measured from the piece's top left corner.
///
/// Offsets count bytes from the start of a leaf's text. Nothing here says that later text is
/// further right.
pub(crate) trait Geometry {
    /// In reading order. Every leaf has at least one.
    fn rows(&self) -> &[Row];

    /// `row` is an index into [`Geometry::rows`].
    fn cursor_x(&self, row: usize, offset: usize) -> Pixels;

    /// The place in the row where a cursor is closest to `x`.
    fn offset_at(&self, row: usize, x: Pixels) -> usize;

    /// The left and right edges of each part of a range of the row's text.
    fn edges(&self, row: usize, range: Range<usize>) -> Vec<Range<Pixels>>;
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub leaf: usize,
    /// If the text wraps, the next row starts where this one ends.
    pub range: Range<usize>,
    pub bounds: Bounds<Pixels>,
}
