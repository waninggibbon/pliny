use std::{collections::HashMap, ops::Range, rc::Rc};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Hsla, ImageSource, IntoElement as _,
    ParentElement as _, Pixels, Point, RenderImage, SharedUri, StyleRefinement, Styled as _,
    Window, div, point, px, size,
};
use gpui_base::text::{
    TextViewStyle,
    editor_host::{
        BlockNode, Caret, ColumnAlign, FlowPosition, ImageNode, InlineNode, LeafGeometry,
        Paragraph, RenderContext, Table, TextMark, collect_leaf_geometry,
    },
};
use pliny_doc::Alignment;

use crate::{
    layout::{Geometry, Row, TextLayout},
    piece::{Leaf, Piece, PieceKind, Span},
    tokens::Tokens,
};

/// `editor_host` leaves out spaces at the end of a cell when it measures the column, and then the
/// text doesn't fit. A word joiner has no width and isn't a space. It comes after every offset
/// that's used here.
const CELL_END: &str = "\u{2060}";

pub(crate) struct EditorHostLayout {
    tokens: Rc<Tokens>,
    style: TextViewStyle,
    next_key: u64,
    last_frame: Vec<LaidOut>,
    frame: Vec<LaidOut>,
}

struct LaidOut {
    source: Rc<Piece>,
    width: Pixels,
    node: BlockNode,
    /// The piece's leaves have the keys from here on, in order.
    first_key: u64,
    height: Pixels,
    element: Option<AnyElement>,
    geometry: Option<HostGeometry>,
}

struct HostGeometry {
    /// Where the piece was when `leaves` was measured.
    origin: Point<Pixels>,
    leaves: Vec<LeafGeometry>,
    rows: Vec<Row>,
}

impl EditorHostLayout {
    pub fn new(tokens: Rc<Tokens>, cx: &mut App) -> Self {
        if !cx.has_global::<gpui_base::GlobalState>() {
            gpui_base::init(cx);
        }
        let clear = gpui::transparent_black();
        let code = StyleRefinement::default()
            .font_family(tokens.code_font.clone())
            .bg(clear)
            .p(Pixels::ZERO);
        let table = StyleRefinement::default()
            .bg(clear)
            .text_size(tokens.text_size);
        let head = StyleRefinement::default().bg(clear);
        let cell = StyleRefinement::default()
            .px(tokens.cell_padding)
            .py(tokens.cell_padding / 2.);
        let style = TextViewStyle::default()
            .with_foreground(tokens.text)
            .with_border(tokens.line)
            .with_code_background(clear)
            .with_inline_code(gpui::HighlightStyle::default())
            .with_inline_code_style(code)
            .with_table(table)
            .with_table_head(head)
            .with_table_cell(cell);
        Self {
            tokens,
            style,
            next_key: 0,
            last_frame: Vec::new(),
            frame: Vec::new(),
        }
    }

    fn render(&self, laid_out: &LaidOut, window: &mut Window, cx: &mut App) -> AnyElement {
        let tokens = &self.tokens;
        let piece = &laid_out.source;
        let text_size = piece.kind.text_size(tokens);
        let mut context = RenderContext::new(self.style.clone()).with_body_font_size(text_size);
        let mut images = HashMap::new();
        for (key, leaf) in (laid_out.first_key..).zip(&piece.leaves) {
            let has_color = |span: &&Span| span.style.color(tokens) != tokens.text;
            let colors: Vec<(Range<usize>, Hsla)> = leaf
                .spans
                .iter()
                .filter(has_color)
                .map(|span| (span.range.clone(), span.style.color(tokens)))
                .collect();
            if !colors.is_empty() {
                context = context.with_foreground_ranges(key, colors);
            }
            let pictures = leaf
                .spans
                .iter()
                .filter_map(|span| span.style.picture.as_ref());
            images
                .extend(pictures.map(|picture| (image_uri(&picture.image), picture.image.clone())));
        }
        if !images.is_empty() {
            context = context.with_image_source(move |uri| match images.get(uri) {
                Some(image) => ImageSource::Render(image.clone()),
                None => uri.clone().into(),
            });
        }
        let mut block = div()
            .w_full()
            .font_family(piece.kind.font_family(tokens))
            .text_size(text_size)
            .line_height(piece.kind.line_height(tokens))
            .text_color(tokens.text);
        if matches!(piece.kind, PieceKind::Heading(_)) {
            block = block.font_weight(gpui::FontWeight::BOLD);
        }
        // A table is measured while it's rendered, so it needs the text style before its parent
        // element exists.
        let text_style = block.text_style().clone();
        let flow = FlowPosition::at(&[&laid_out.node], 0, true);
        let id = ("piece", laid_out.first_key);
        let rendered = window.with_text_style(Some(text_style), |window| {
            laid_out.node.render_with_id(id, flow, &context, window, cx)
        });
        block.child(rendered).into_any_element()
    }
}

impl TextLayout for EditorHostLayout {
    fn start_frame(&mut self) {
        self.last_frame = std::mem::take(&mut self.frame);
    }

    fn lay_out(
        &mut self,
        piece: &Rc<Piece>,
        width: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Pixels {
        let is_same = |old: &LaidOut| old.width == width && old.source == *piece;
        let mut laid_out = match self.last_frame.iter().position(is_same) {
            Some(index) => self.last_frame.swap_remove(index),
            None => {
                let first_key = self.next_key;
                self.next_key += piece.leaves.len() as u64;
                LaidOut {
                    source: piece.clone(),
                    width,
                    node: block_node(piece, first_key, width),
                    first_key,
                    height: px(0.),
                    element: None,
                    geometry: None,
                }
            }
        };
        let mut element = self.render(&laid_out, window, cx);
        let space = size(AvailableSpace::Definite(width), AvailableSpace::MinContent);
        laid_out.height = element.layout_as_root(space, window, cx).height;
        laid_out.element = Some(element);
        let height = laid_out.height;
        self.frame.push(laid_out);
        height
    }

    fn prepaint(&mut self, slot: usize, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let Some(laid_out) = self.frame.get_mut(slot) else {
            return;
        };
        let Some(element) = &mut laid_out.element else {
            return;
        };
        if laid_out.geometry.is_some() {
            element.prepaint_at(origin, window, cx);
            return;
        }
        let prepaint = || element.prepaint_at(origin, window, cx);
        let (_, mut geometries) = collect_leaf_geometry(HashMap::new(), prepaint);
        let keys = (laid_out.first_key..).take(laid_out.source.leaves.len());
        let leaves: Option<Vec<LeafGeometry>> = keys.map(|key| geometries.remove(&key)).collect();
        laid_out.geometry = leaves.map(|leaves| {
            HostGeometry::new(
                &laid_out.source,
                leaves,
                origin,
                laid_out.height,
                &self.tokens,
            )
        });
    }

    fn geometry(&self, slot: usize) -> Option<&dyn Geometry> {
        let geometry = self.frame.get(slot)?.geometry.as_ref()?;
        Some(geometry)
    }

    fn paint(&mut self, slot: usize, window: &mut Window, cx: &mut App) -> gpui::Result<()> {
        let laid_out = self.frame.get_mut(slot);
        if let Some(element) = laid_out.and_then(|laid_out| laid_out.element.as_mut()) {
            element.paint(window, cx);
        }
        Ok(())
    }
}

fn image_uri(image: &RenderImage) -> SharedUri {
    SharedUri::from(format!("picture:{}", image.id.0))
}

fn block_node(piece: &Piece, first_key: u64, width: Pixels) -> BlockNode {
    let paragraphs = (first_key..)
        .zip(&piece.leaves)
        .map(|(key, leaf)| (leaf.row, paragraph(leaf, key, width)));
    let PieceKind::Table { alignments } = &piece.kind else {
        return BlockNode::Root {
            children: paragraphs
                .map(|(_, paragraph)| BlockNode::Paragraph(paragraph))
                .collect(),
            align: None,
            indent: false,
            span: None,
        };
    };
    let mut rows: Vec<Vec<Paragraph>> = Vec::new();
    for (row, mut paragraph) in paragraphs {
        paragraph.push(InlineNode::new(CELL_END));
        rows.resize_with(rows.len().max(row + 1), Vec::new);
        if let Some(row) = rows.last_mut() {
            row.push(paragraph);
        }
    }
    let alignments = alignments.iter().map(|alignment| match alignment {
        Alignment::Default => ColumnAlign::None,
        Alignment::Left => ColumnAlign::Left,
        Alignment::Center => ColumnAlign::Center,
        Alignment::Right => ColumnAlign::Right,
    });
    BlockNode::Table(Table::new(rows, alignments.collect()))
}

fn paragraph(leaf: &Leaf, key: u64, width: Pixels) -> Paragraph {
    let mut paragraph = Paragraph::default().with_leaf_key(key);
    let mut text = String::new();
    let mut marks = Vec::new();
    let flush = |text: &mut String, marks: &mut Vec<_>, paragraph: &mut Paragraph| {
        if !text.is_empty() {
            let node = InlineNode::new(std::mem::take(text)).marks(std::mem::take(marks));
            paragraph.push(node);
        }
    };
    for span in &leaf.spans {
        if let Some(picture) = &span.style.picture {
            flush(&mut text, &mut marks, &mut paragraph);
            let size = picture.size(width);
            let mut image = ImageNode::default();
            image.url = image_uri(&picture.image);
            image.alt = Some(picture.description.clone());
            image.width = Some(size.width.into());
            image.height = Some(size.height.into());
            paragraph.push(InlineNode::image(image));
            continue;
        }
        let start = text.len();
        text += leaf.text.get(span.range.clone()).unwrap_or_default();
        if let Some(mark) = text_mark(span) {
            marks.push((start..text.len(), mark));
        }
    }
    flush(&mut text, &mut marks, &mut paragraph);
    paragraph
}

fn text_mark(span: &Span) -> Option<TextMark> {
    let style = &span.style;
    let mut mark = TextMark::default();
    if style.is_bold {
        mark = mark.bold();
    }
    if style.is_italic {
        mark = mark.italic();
    }
    if style.is_struck {
        mark = mark.strikethrough();
    }
    if style.is_code {
        mark = mark.code();
    }
    if style.is_reference {
        mark = mark.superscript();
    }
    (mark != TextMark::default()).then_some(mark)
}

impl HostGeometry {
    fn new(
        piece: &Piece,
        leaves: Vec<LeafGeometry>,
        origin: Point<Pixels>,
        height: Pixels,
        tokens: &Tokens,
    ) -> Self {
        let line_height = piece.kind.line_height(tokens);
        let mut rows: Vec<Row> = Vec::new();
        for (index, (leaf, geometry)) in piece.leaves.iter().zip(&leaves).enumerate() {
            for range in row_ranges(leaf, geometry) {
                let left = geometry.position_for_caret(Caret::new(range.start)).x;
                let right = geometry.position_for_caret(Caret::upstream(range.end)).x;
                let top = row_top(leaf, geometry, &range);
                let corner = point(left, top) - origin;
                rows.push(Row {
                    leaf: index,
                    range,
                    bounds: Bounds::new(corner, size(right - left, line_height)),
                });
            }
        }
        if !matches!(piece.kind, PieceKind::Table { .. }) {
            let mut bottom = height;
            for row in rows.iter_mut().rev() {
                row.bounds.size.height = bottom - row.bounds.origin.y;
                bottom = row.bounds.origin.y;
            }
        }
        Self {
            origin,
            leaves,
            rows,
        }
    }

    fn row(&self, row: usize) -> Option<(&Row, &LeafGeometry)> {
        let row = self.rows.get(row)?;
        Some((row, self.leaves.get(row.leaf)?))
    }
}

/// `editor_host` doesn't list a leaf's rows, so this looks for the places where a cursor moves down.
fn row_ranges(leaf: &Leaf, geometry: &LeafGeometry) -> Vec<Range<usize>> {
    let half_line = geometry.line_height() / 2.;
    let y = |offset: usize| geometry.position_for_caret(Caret::new(offset)).y;
    let mut rows = Vec::new();
    let mut line_start = 0;
    for line in leaf.text.split('\n') {
        let line_end = line_start + line.len();
        let offsets: Vec<usize> = line.char_indices().map(|(at, _)| line_start + at).collect();
        let mut start = line_start;
        let mut rest = offsets.as_slice();
        loop {
            let limit = y(start) + half_line;
            let count = rest.partition_point(|offset| y(*offset) < limit);
            rest = rest.get(count.max(1)..).unwrap_or_default();
            let Some(next) = rest.first() else {
                break;
            };
            rows.push(start..*next);
            start = *next;
        }
        rows.push(start..line_end);
        line_start = line_end + 1;
    }
    rows
}

/// Code and raised numbers have their own height, so this looks at other text if there is any.
fn row_top(leaf: &Leaf, geometry: &LeafGeometry, row: &Range<usize>) -> Pixels {
    let in_row = |span: &&Span| span.range.start < row.end && row.start < span.range.end;
    let mut top = None;
    let mut picture_top: Option<Pixels> = None;
    for span in leaf.spans.iter().filter(in_row) {
        let caret = Caret::new(span.range.start.max(row.start));
        let y = geometry.position_for_caret(caret).y;
        if let Some(picture) = &span.style.picture {
            let bounds = geometry.bounds();
            let height = picture.size(bounds.size.width).height;
            let y = y + geometry.line_height() - height;
            picture_top = Some(picture_top.map_or(y, |top| top.min(y)));
        } else if !span.style.is_code && !span.style.is_reference {
            top = top.or(Some(y));
        }
    }
    let top = match (top, picture_top) {
        (Some(top), Some(picture)) => Some(top.min(picture)),
        (top, picture) => top.or(picture),
    };
    top.unwrap_or_else(|| geometry.position_for_caret(Caret::new(row.start)).y)
}

impl Geometry for HostGeometry {
    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn cursor_x(&self, row: usize, offset: usize) -> Pixels {
        let Some((row, geometry)) = self.row(row) else {
            return px(0.);
        };
        let caret = if offset >= row.range.end {
            Caret::upstream(row.range.end)
        } else {
            Caret::new(offset)
        };
        geometry.position_for_caret(caret).x - self.origin.x
    }

    fn offset_at(&self, row: usize, x: Pixels) -> usize {
        let Some((row, geometry)) = self.row(row) else {
            return 0;
        };
        let place = self.origin + point(x, row.bounds.bottom() - geometry.line_height() / 2.);
        let offset = geometry.index_for_position(place);
        offset.clamp(row.range.start, row.range.end)
    }

    fn edges(&self, row: usize, range: Range<usize>) -> Vec<Range<Pixels>> {
        vec![self.cursor_x(row, range.start)..self.cursor_x(row, range.end)]
    }
}
