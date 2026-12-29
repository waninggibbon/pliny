use std::{ops::Range, rc::Rc};

use gpui::{Bounds, Pixels, Point, SharedString, point, px, size};
use pliny_doc::{Position, ScreenPosition};

use crate::{
    layout::{Geometry, Row, TextLayout},
    piece::{Leaf, Piece, Surroundings, Unfinished},
    tokens::Tokens,
};

/// Keeps the page still. Everything else is laid out up and down from here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Anchor {
    /// The start of a piece.
    pub position: Position,
    /// How far the top of the piece is below the top of the editor.
    pub top: Pixels,
}

impl Anchor {
    /// Shows the start of the document.
    pub fn start(tokens: &Tokens) -> Self {
        Self {
            position: Position {
                section: 0,
                offset: 0,
            },
            top: tokens.page_margin,
        }
    }
}

/// The row that the writer is looking at, which stays where it is when the text gets another look.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Held {
    /// Where the row starts, unless it's the one with the cursor.
    pub row_start: Option<RowStart>,
    /// Where the cursor was, wherever the row is.
    pub cursor: Position,
    /// How far the row is below the top of the editor.
    pub top: Pixels,
    /// The anchor that put the row there, once it's there. If the page still has that one, the
    /// writer hasn't scrolled, and the next look can start from the same row. Going by what shows
    /// now would lose a few words with each step.
    pub anchor: Option<Anchor>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RowStart {
    pub position: Position,
    /// How many bytes of unfinished text are before it.
    pub unfinished: usize,
}

/// Where everything was put the last time the editor was drawn, measured from the window's corner.
#[derive(Debug, Default)]
pub(crate) struct Frame {
    /// In reading order, without gaps.
    pub pieces: Vec<PlacedPiece>,
}

#[derive(Debug)]
pub(crate) struct PlacedPiece {
    pub section: usize,
    pub blocks: Range<usize>,
    pub piece: Rc<Piece>,
    pub surroundings: Surroundings,
    /// The piece's slot in the layout.
    pub slot: usize,
    /// The top left corner of the text.
    pub origin: Point<Pixels>,
    pub width: Pixels,
    pub height: Pixels,
    pub unfinished: Option<Unfinished>,
}

/// A place for the cursor on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// An index into [`Frame::pieces`].
    pub piece: usize,
    /// An index into the rows of the piece.
    pub row: usize,
    /// Counts from the start of the row's leaf.
    pub offset: usize,
}

impl PlacedPiece {
    pub fn bottom(&self) -> Pixels {
        self.origin.y + self.height
    }

    /// The space on the first row in front of the text at a level, where its marker goes.
    pub fn marker_bounds(
        &self,
        level: usize,
        layout: &TextLayout,
        tokens: &Tokens,
    ) -> Bounds<Pixels> {
        let levels = self.surroundings.levels.saturating_sub(level) + 1;
        let left = self.origin.x - tokens.indent * levels as f32;
        let rows = self.geometry(layout).map(Geometry::rows);
        let first_row = rows.and_then(|rows| rows.first());
        let top = self.origin.y + first_row.map_or(px(0.), |row| row.bounds.top());
        let line_height = self.piece.kind.line_height(tokens);
        Bounds::new(point(left, top), size(tokens.indent, line_height))
    }

    /// Where a marker of some width is drawn, at the right of its space.
    pub fn marker_glyph_bounds(
        &self,
        level: usize,
        width: Pixels,
        layout: &TextLayout,
        tokens: &Tokens,
    ) -> Bounds<Pixels> {
        let space = self.marker_bounds(level, layout, tokens);
        let left = space.right() - width - tokens.marker_gap;
        Bounds::new(point(left, space.top()), size(width, space.size.height))
    }

    /// Where the item starts in the section, if a point is on the check box of a task. `width`
    /// gives the width of a marker as it's drawn.
    pub fn task_at(
        &self,
        place: Point<Pixels>,
        layout: &TextLayout,
        tokens: &Tokens,
        width: &dyn Fn(&SharedString) -> Pixels,
    ) -> Option<usize> {
        let mut markers = self.surroundings.markers.iter();
        let task = markers.find(|marker| {
            let bounds =
                self.marker_glyph_bounds(marker.level, width(&marker.text), layout, tokens);
            marker.task.is_some() && bounds.contains(&place)
        });
        task.and_then(|marker| marker.task)
    }

    pub fn geometry<'a>(&self, layout: &'a TextLayout) -> Option<&'a Geometry> {
        layout.geometry(self.slot)
    }

    /// The leaf that shows a place in one of the piece's blocks, and the offset in it.
    fn leaf_at(&self, screen: ScreenPosition) -> Option<(usize, usize)> {
        let block = screen.block.checked_sub(self.blocks.start)?;
        let is_before = |leaf: &Leaf| (leaf.block, leaf.start) <= (block, screen.offset);
        let index = self.piece.leaves.iter().rposition(is_before)?;
        let leaf = self.piece.leaves.get(index)?;
        let offset = screen.offset - leaf.start;
        (leaf.block == block).then_some((index, offset.min(leaf.text.len())))
    }

    /// Makes room for unfinished text before a place.
    pub fn shift(&self, screen: ScreenPosition) -> ScreenPosition {
        match &self.unfinished {
            Some(unfinished)
                if unfinished.position.block == screen.block
                    && unfinished.position.offset < screen.offset =>
            {
                ScreenPosition {
                    offset: screen.offset + unfinished.text.len(),
                    ..screen
                }
            }
            _ => screen,
        }
    }

    /// How many bytes of unfinished text are before a place that counts it.
    fn unfinished_before(&self, screen: ScreenPosition) -> usize {
        match &self.unfinished {
            Some(unfinished) if unfinished.position.block == screen.block => {
                let into = screen.offset.saturating_sub(unfinished.position.offset);
                into.min(unfinished.text.len())
            }
            _ => 0,
        }
    }

    /// Where a row is in the block it's from, including any unfinished text.
    pub fn row_in_block(&self, row: &Row) -> Option<(usize, Range<usize>)> {
        let leaf = self.piece.leaves.get(row.leaf)?;
        let range = leaf.start + row.range.start..leaf.start + row.range.end;
        Some((self.blocks.start + leaf.block, range))
    }

    /// Where a stretch of text is in the window, with a box for each row or part of one.
    ///
    /// If a line break that's part of the stretch ends a row, the row's last box covers it too.
    pub fn boxes(
        &self,
        stretch: &Range<ScreenPosition>,
        line_break_width: Pixels,
        layout: &TextLayout,
    ) -> Vec<Bounds<Pixels>> {
        let Some(geometry) = self.geometry(layout) else {
            return Vec::new();
        };
        let from = self.shift(stretch.start);
        let to = self.shift(stretch.end);
        self.shifted_boxes(&(from..to), line_break_width, geometry)
    }

    pub fn unfinished_boxes(
        &self,
        unfinished: &Unfinished,
        layout: &TextLayout,
    ) -> Vec<Bounds<Pixels>> {
        let start = unfinished.position;
        let end = ScreenPosition {
            offset: start.offset + unfinished.text.len(),
            ..start
        };
        self.geometry(layout).map_or(Vec::new(), |geometry| {
            self.shifted_boxes(&(start..end), px(0.), geometry)
        })
    }

    /// Takes places that already count unfinished text.
    fn shifted_boxes(
        &self,
        stretch: &Range<ScreenPosition>,
        line_break_width: Pixels,
        geometry: &Geometry,
    ) -> Vec<Bounds<Pixels>> {
        let from = (stretch.start.block, stretch.start.offset);
        let to = (stretch.end.block, stretch.end.offset);
        let mut boxes = Vec::new();
        let rows = geometry.rows();
        for (index, row) in rows.iter().enumerate() {
            let Some((block, range)) = self.row_in_block(row) else {
                continue;
            };
            let start = from.max((block, range.start));
            let end = to.min((block, range.end));
            let is_wrapped = rows
                .get(index + 1)
                .is_some_and(|next| next.leaf == row.leaf && next.range.start == row.range.end);
            let has_break = !is_wrapped && start <= end && to > (block, range.end);
            if start >= end && !has_break {
                continue;
            }
            let in_leaf = |offset: usize| row.range.start + (offset - range.start);
            let mut edges = geometry.edges(index, in_leaf(start.1)..in_leaf(end.1));
            if let Some(last) = edges.last_mut().filter(|_| has_break) {
                last.end += line_break_width;
            }
            let row_box = row.bounds + self.origin;
            boxes.extend(edges.into_iter().map(|edge| {
                Bounds::new(
                    point(self.origin.x + edge.start, row_box.top()),
                    size(edge.end - edge.start, row_box.size.height),
                )
            }));
        }
        boxes
    }
}

/// How far a number is outside a range.
fn distance(value: Pixels, range: Range<Pixels>) -> Pixels {
    (range.start - value).max(value - range.end).max(px(0.))
}

impl Frame {
    /// Where the cursor is for a place in the document, if that's laid out.
    ///
    /// `into_unfinished` says how far into unfinished text it is, in bytes.
    pub fn place(
        &self,
        layout: &TextLayout,
        section: usize,
        screen: ScreenPosition,
        into_unfinished: usize,
        is_at_row_end: bool,
    ) -> Option<Place> {
        let holds =
            |piece: &PlacedPiece| piece.section == section && piece.blocks.contains(&screen.block);
        let index = self.pieces.iter().position(holds)?;
        let piece = self.pieces.get(index)?;
        let mut screen = piece.shift(screen);
        screen.offset += into_unfinished;
        let (leaf, offset) = piece.leaf_at(screen)?;
        let rows = piece.geometry(layout)?.rows();
        let holds =
            |row: &Row| row.leaf == leaf && row.range.start <= offset && offset <= row.range.end;
        let row = if is_at_row_end {
            rows.iter().position(holds)
        } else {
            rows.iter().rposition(holds)
        };
        Some(Place {
            piece: index,
            row: row?,
            offset,
        })
    }

    /// The section and the place in its blocks without unfinished text, and how many bytes of
    /// unfinished text are before it.
    pub fn screen_position(
        &self,
        place: Place,
        layout: &TextLayout,
    ) -> Option<(usize, ScreenPosition, usize)> {
        let (piece, _, row) = self.row(layout, place)?;
        let leaf = piece.piece.leaves.get(row.leaf)?;
        let screen = ScreenPosition {
            block: piece.blocks.start + leaf.block,
            offset: leaf.start + place.offset,
        };
        let unfinished = piece.unfinished_before(screen);
        let screen = ScreenPosition {
            offset: screen.offset - unfinished,
            ..screen
        };
        Some((piece.section, screen, unfinished))
    }

    fn row<'a>(
        &'a self,
        layout: &'a TextLayout,
        place: Place,
    ) -> Option<(&'a PlacedPiece, &'a Geometry, &'a Row)> {
        let piece = self.pieces.get(place.piece)?;
        let geometry = piece.geometry(layout)?;
        Some((piece, geometry, geometry.rows().get(place.row)?))
    }

    /// The box a cursor fills. It has no width.
    pub fn cursor_bounds(
        &self,
        layout: &TextLayout,
        place: Place,
        tokens: &Tokens,
    ) -> Option<Bounds<Pixels>> {
        let (piece, geometry, row) = self.row(layout, place)?;
        let row_box = row.bounds + piece.origin;
        let line_height = piece
            .piece
            .kind
            .line_height(tokens)
            .min(row_box.size.height);
        let height = (piece.piece.kind.text_size(tokens) * tokens.cursor_height).min(line_height);
        let corner = point(
            piece.origin.x + geometry.cursor_x(place.row, place.offset),
            row_box.bottom() - (line_height + height) / 2.,
        );
        Some(Bounds::new(corner, size(px(0.), height)))
    }

    /// The first row that starts in the editor, or else the one that covers its top.
    pub fn first_row(&self, layout: &TextLayout, bounds: Bounds<Pixels>) -> Option<Place> {
        let pieces = self.pieces.iter().enumerate();
        let rows = pieces.flat_map(|(piece, placed)| {
            let rows = placed.geometry(layout).map_or(&[][..], Geometry::rows);
            rows.iter().enumerate().map(move |(index, row)| {
                let place = Place {
                    piece,
                    row: index,
                    offset: row.range.start,
                };
                (place, row.bounds + placed.origin)
            })
        });
        let mut seen = rows.filter(|(_, row)| row.bottom() > bounds.top());
        let covering = seen.clone().next();
        let starting = seen.find(|(_, row)| row.top() >= bounds.top());
        let starting = starting.filter(|(_, row)| row.top() < bounds.bottom());
        starting.or(covering).map(|(place, _)| place)
    }

    pub fn row_bounds(&self, layout: &TextLayout, place: Place) -> Option<Bounds<Pixels>> {
        let (piece, _, row) = self.row(layout, place)?;
        Some(row.bounds + piece.origin)
    }

    /// Whether a place is at the end of a row that wraps.
    pub fn is_at_wrap(&self, layout: &TextLayout, place: Place) -> bool {
        let next = Place {
            row: place.row + 1,
            ..place
        };
        let rows = self.row(layout, place).zip(self.row(layout, next));
        rows.is_some_and(|((_, _, row), (_, _, next))| {
            next.leaf == row.leaf
                && next.range.start == place.offset
                && row.range.end == place.offset
        })
    }

    pub fn row_end(&self, layout: &TextLayout, place: Place, is_end: bool) -> Option<Place> {
        let (_, _, row) = self.row(layout, place)?;
        let offset = if is_end {
            row.range.end
        } else {
            row.range.start
        };
        Some(Place { offset, ..place })
    }

    /// The place closest to `x` in the row above or below. Past the first or last row, it's the
    /// very start or end of the text.
    pub fn row_beside(
        &self,
        layout: &TextLayout,
        place: Place,
        x: Pixels,
        is_down: bool,
    ) -> Option<Place> {
        let (_, geometry, row) = self.row(layout, place)?;
        let step = |index: usize| {
            if is_down {
                index.checked_add(1)
            } else {
                index.checked_sub(1)
            }
        };
        let in_leaf = step(place.row).filter(|index| {
            let beside = geometry.rows().get(*index);
            beside.is_some_and(|beside| beside.leaf == row.leaf)
        });
        if let Some(row) = in_leaf {
            return self.closest_in_row(layout, place.piece, row, x);
        }
        let table_row = self.table_row(place.piece, row.leaf)?;
        let next = step(table_row)
            .and_then(|table_row| self.enter(layout, place.piece, table_row, x, is_down))
            .or_else(|| {
                let next = step(place.piece)?;
                let leaves = &self.pieces.get(next)?.piece.leaves;
                let table_row = if is_down {
                    leaves.first()
                } else {
                    leaves.last()
                }?
                .row;
                self.enter(layout, next, table_row, x, is_down)
            });
        next.or_else(|| self.row_end(layout, place, is_down))
    }

    fn table_row(&self, piece: usize, leaf: usize) -> Option<usize> {
        Some(self.pieces.get(piece)?.piece.leaves.get(leaf)?.row)
    }

    /// Goes into the nearest cell of a table's row, or into the only leaf of another piece.
    fn enter(
        &self,
        layout: &TextLayout,
        piece: usize,
        table_row: usize,
        x: Pixels,
        from_above: bool,
    ) -> Option<Place> {
        let placed = self.pieces.get(piece)?;
        let rows = placed.geometry(layout)?.rows().iter().enumerate();
        let in_table_row = |(_, row): &(usize, &Row)| {
            let leaf = placed.piece.leaves.get(row.leaf);
            leaf.is_some_and(|leaf| leaf.row == table_row)
        };
        let from_left =
            |row: &Row| distance(x - placed.origin.x, row.bounds.left()..row.bounds.right());
        let (_, nearest) = rows
            .clone()
            .filter(in_table_row)
            .min_by_key(|(_, row)| from_left(row))?;
        let mut rows = rows.filter(|(_, row)| row.leaf == nearest.leaf);
        let (row, _) = if from_above {
            rows.next()
        } else {
            rows.next_back()
        }?;
        self.closest_in_row(layout, piece, row, x)
    }

    fn closest_in_row(
        &self,
        layout: &TextLayout,
        piece: usize,
        row: usize,
        x: Pixels,
    ) -> Option<Place> {
        let placed = self.pieces.get(piece)?;
        let offset = placed.geometry(layout)?.offset_at(row, x - placed.origin.x);
        Some(Place { piece, row, offset })
    }

    /// The place closest to a point in the window.
    pub fn place_at(&self, layout: &TextLayout, place: Point<Pixels>) -> Option<Place> {
        let pieces = self.pieces.iter().enumerate();
        let below = |piece: &PlacedPiece| distance(place.y, piece.origin.y..piece.bottom());
        let (index, piece) = pieces.min_by_key(|(_, piece)| below(piece))?;
        let inside = place - piece.origin;
        let rows = piece.geometry(layout)?.rows().iter().enumerate();
        let below = |row: &Row| distance(inside.y, row.bounds.top()..row.bounds.bottom());
        let beside = |row: &Row| distance(inside.x, row.bounds.left()..row.bounds.right());
        let table_row = |row: &Row| piece.piece.leaves.get(row.leaf).map(|leaf| leaf.row);
        // The nearest cell comes before the nearest row, because one side by side with it can be
        // taller.
        let (_, level) = rows.clone().min_by_key(|(_, row)| below(row))?;
        let (_, nearest) = rows
            .clone()
            .filter(|(_, row)| table_row(row) == table_row(level))
            .min_by_key(|(_, row)| beside(row))?;
        let (row, _) = rows
            .filter(|(_, row)| row.leaf == nearest.leaf)
            .min_by_key(|(_, row)| below(row))?;
        self.closest_in_row(layout, index, row, place.x)
    }
}
