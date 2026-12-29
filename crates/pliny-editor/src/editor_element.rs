use std::{ops::Range, rc::Rc, sync::Arc};

use gpui::{
    App, Bounds, ContentMask, Context, Corners, DispatchPhase, Element, ElementId,
    ElementInputHandler, Entity, GlobalElementId, InspectorElementId, LayoutId, MouseMoveEvent,
    Pixels, Point, ShapedLine, SharedString, Style, TextAlign, TextRun, UnderlineStyle, Window,
    fill, font, point, px, relative, size,
};
use pliny_doc::{Position, ScreenPosition, View};

use crate::{
    accessibility::TextRuns,
    editor::{Editor, Passage, PassageLook, Problem},
    frame::{Anchor, Frame, PlacedPiece},
    piece::{Piece, Surroundings, piece_around},
    tokens::Tokens,
};

/// How often one frame may move the page to show the cursor or to keep the page's ends in place.
const ATTEMPTS: usize = 6;

/// How far below the text a passage's line is, as a part of the space from the text's middle to
/// the bottom of its row.
const PASSAGE_LINE_DROP: f32 = 0.72;

pub(crate) struct EditorElement(pub Entity<Editor>);

/// A piece that isn't laid out yet.
#[derive(Clone)]
struct Piecing {
    section: usize,
    view: Arc<View>,
    blocks: Range<usize>,
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(relative(1.).into(), relative(1.).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.update(cx, |editor, _| {
            editor.lay_out(bounds, window);
            if window.is_a11y_active() {
                let runs = TextRuns::new(editor, window.scale_factor());
                editor.text_runs.replace(runs);
            }
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let handler = ElementInputHandler::new(bounds, self.0.clone());
        let focus = self.0.read(cx).focus.clone();
        window.handle_input(&focus, handler, cx);
        // The element's own listener hears nothing of a drag once the mouse is past the edge.
        let editor = self.0.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                editor.update(cx, |editor, cx| editor.on_mouse_move(event, window, cx));
            }
        });
        let mask = ContentMask {
            bounds: self.0.read(cx).reached(bounds),
        };
        self.0.update(cx, |editor, cx| {
            let painted = window.with_content_mask(Some(mask), |window| editor.paint(window, cx));
            if let Err(error) = painted {
                cx.emit(Problem::CannotDraw(error));
            }
        });
    }
}

impl Editor {
    fn lay_out(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        self.bounds = bounds;
        let is_moving_held = self.held.is_some_and(|held| held.anchor.is_none());
        for attempt in 1..=ATTEMPTS {
            let placed = window.transact(|window| {
                let frame = self.try_to_lay_out(bounds, window);
                let anchor = self.anchor_for_held(&frame, bounds);
                match anchor.or_else(|| self.better_anchor(&frame, bounds)) {
                    Some(anchor) if attempt < ATTEMPTS => Err(anchor),
                    _ => Ok(frame),
                }
            });
            match placed {
                Ok(frame) => {
                    self.keep_still(&frame, bounds);
                    if let Some(held) = self.held.as_mut().filter(|_| is_moving_held) {
                        held.anchor = Some(self.anchor);
                    }
                    self.frame = Some(frame);
                    self.is_frame_current = true;
                    self.should_show_cursor = false;
                    self.shown_place = None;
                    return;
                }
                Err(anchor) => self.anchor = anchor,
            }
        }
    }

    /// Lays out what fits in the editor, and at least one piece past each edge, so that the
    /// cursor can move there.
    fn try_to_lay_out(&mut self, bounds: Bounds<Pixels>, window: &Window) -> Frame {
        self.layout.start_frame();
        let seen = self.reached(bounds);
        let mut pieces = Vec::new();
        let Some(first) = self.piece_at(self.anchor.position) else {
            return Frame::default();
        };
        let mut top = bounds.top() + self.anchor.top;
        let mut next = Some(first.clone());
        while let Some(piecing) = next {
            let piece = self.place(&piecing, top, bounds, pieces.len(), window);
            let is_past_edge = top > seen.bottom();
            top = piece.bottom();
            pieces.push(piece);
            next = if is_past_edge {
                None
            } else {
                self.piece_beside(&piecing, true)
            };
        }
        let mut above = Vec::new();
        let mut bottom = bounds.top() + self.anchor.top;
        let mut next = self.piece_beside(&first, false);
        while let Some(piecing) = next {
            let slot = pieces.len() + above.len();
            let mut piece = self.place(&piecing, bottom, bounds, slot, window);
            let is_past_edge = bottom < seen.top();
            bottom -= piece.height;
            piece.origin.y = bottom;
            above.push(piece);
            next = if is_past_edge {
                None
            } else {
                self.piece_beside(&piecing, false)
            };
        }
        above.reverse();
        above.append(&mut pieces);
        for piece in &above {
            self.layout.prepaint(piece.slot, piece.origin);
        }
        Frame { pieces: above }
    }

    fn place(
        &mut self,
        piecing: &Piecing,
        top: Pixels,
        bounds: Bounds<Pixels>,
        slot: usize,
        window: &Window,
    ) -> PlacedPiece {
        let mode = self.viewpoint.mode();
        let unfinished = self
            .unfinished()
            .filter(|(section, unfinished)| {
                *section == piecing.section && piecing.blocks.contains(&unfinished.position.block)
            })
            .map(|(_, unfinished)| unfinished);
        let view = &piecing.view;
        let blocks = piecing.blocks.clone();
        let piece = Piece::new(
            view,
            blocks.clone(),
            mode,
            unfinished.as_ref(),
            &self.pictures,
        );
        let piece = Rc::new(piece);
        let surroundings = Surroundings::new(view, blocks.start, mode, &self.pictures);

        let tokens = &self.tokens;
        let column = tokens
            .column_width
            .min(bounds.size.width - tokens.side_margin * 2.);
        let left = bounds.left() + (bounds.size.width - column) / 2.;
        let indent = tokens.indent * surroundings.levels as f32;
        let width = (column - indent).max(tokens.indent);
        let is_first = piecing.section == 0 && blocks.start == 0;
        let mut height = self.layout.lay_out(&piece, width, is_first, window);
        for picture in &surroundings.pictures {
            height += picture.size(width).height;
        }
        PlacedPiece {
            section: piecing.section,
            blocks,
            piece,
            surroundings,
            slot,
            origin: point(left + indent, top),
            width,
            height,
            unfinished,
        }
    }

    fn piece_at(&mut self, position: Position) -> Option<Piecing> {
        let view = self.view(position.section)?;
        let block = view.screen_position(position.offset).block;
        Some(Piecing {
            section: position.section,
            blocks: piece_around(&view, block),
            view,
        })
    }

    fn piece_beside(&mut self, piecing: &Piecing, is_after: bool) -> Option<Piecing> {
        let block = if is_after {
            Some(piecing.blocks.end).filter(|block| *block < piecing.view.blocks().len())
        } else {
            piecing.blocks.start.checked_sub(1)
        };
        if let Some(block) = block {
            return Some(Piecing {
                blocks: piece_around(&piecing.view, block),
                ..piecing.clone()
            });
        }
        let section = if is_after {
            piecing.section.checked_add(1)
        } else {
            piecing.section.checked_sub(1)
        }?;
        let view = self.view(section)?;
        let block = if is_after {
            0
        } else {
            view.blocks().len().checked_sub(1)?
        };
        Some(Piecing {
            section,
            blocks: piece_around(&view, block),
            view,
        })
    }

    /// Returns another anchor if this frame moves the row that has to stay where it is.
    fn anchor_for_held(&mut self, frame: &Frame, bounds: Bounds<Pixels>) -> Option<Anchor> {
        let held = self.held.filter(|held| held.anchor.is_none())?;
        let position = held.row_start.map_or(held.cursor, |start| start.position);
        let place = match held.row_start {
            None => self.cursor_place(position, frame),
            Some(start) => {
                let screen = self.screen_position(position)?;
                let unfinished = start.unfinished;
                frame.place(&self.layout, position.section, screen, unfinished, false)
            }
        };
        let Some(row) = place.and_then(|place| frame.row_bounds(&self.layout, place)) else {
            return Some(Anchor {
                position: self.piece_start(position)?,
                top: held.top,
            });
        };
        let shift = held.top - (row.top() - bounds.top());
        if shift.abs() > px(0.5) {
            return Some(Anchor {
                top: self.anchor.top + shift,
                ..self.anchor
            });
        }
        if let Some(held) = &mut self.held {
            held.anchor = Some(self.anchor);
        }
        None
    }

    /// Returns another anchor if this frame leaves a gap at the start or end of the document, or
    /// doesn't show a cursor that has to be seen.
    fn better_anchor(&mut self, frame: &Frame, bounds: Bounds<Pixels>) -> Option<Anchor> {
        let margin = self.tokens.page_margin;
        let first = frame.pieces.first()?;
        let last = frame.pieces.last()?;
        let last_blocks = self.view(last.section)?.blocks().len();
        let is_start = first.section == 0 && first.blocks.start == 0;
        let is_end = last.section + 1 == self.section_count() && last.blocks.end == last_blocks;

        let top_room = margin.max(self.top_inset);
        let top_gap = first.origin.y - bounds.top() - margin;
        let gap_beyond_room = first.origin.y - bounds.top() - top_room;
        let bottom_gap = bounds.bottom() - margin - last.bottom();
        let start = Anchor::start(&self.tokens);
        if is_start && gap_beyond_room > px(0.) && self.anchor != start {
            return Some(start);
        }
        let mut shift = px(0.);
        if is_end && bottom_gap > px(0.) {
            shift = if !is_start {
                bottom_gap
            } else if top_gap <= px(0.) {
                bottom_gap.min(-top_gap)
            } else {
                (-gap_beyond_room).min(px(0.))
            };
        }
        if shift == px(0.) && self.should_show_cursor {
            let head = self.shown_place.unwrap_or(self.chosen.head);
            let Some(cursor) = self.cursor_place(head, frame) else {
                return Some(Anchor {
                    position: self.piece_start(head)?,
                    top: bounds.size.height / 3.,
                });
            };
            let layout = &self.layout;
            let mut seen = frame.row_bounds(layout, cursor)?;
            if seen.size.height + margin * 2. > bounds.size.height {
                seen = frame.cursor_bounds(layout, cursor, &self.tokens)?;
            }
            let above = bounds.top() + top_room - seen.top();
            let below = seen.bottom() + margin - bounds.bottom();
            if above > px(0.) {
                shift = above;
            } else if below > px(0.) {
                shift = -below;
            }
        }
        let anchor = Anchor {
            top: self.anchor.top + shift,
            ..self.anchor
        };
        // Less than this can't be seen, and rounding could move the page back and forth.
        (shift.abs() > px(0.5)).then_some(anchor)
    }

    fn piece_start(&mut self, position: Position) -> Option<Position> {
        let piecing = self.piece_at(position)?;
        let block = piecing.view.blocks().get(piecing.blocks.start)?;
        Some(Position {
            offset: block.source.start,
            ..position
        })
    }

    /// Holds on to the first piece that can be seen, so that a change above it moves nothing.
    fn keep_still(&mut self, frame: &Frame, bounds: Bounds<Pixels>) {
        let is_visible = |piece: &&PlacedPiece| piece.bottom() > bounds.top();
        let Some(piece) = frame.pieces.iter().find(is_visible) else {
            return;
        };
        let view = self.view(piece.section);
        let block = view.and_then(|view| {
            let block = view.blocks().get(piece.blocks.start)?;
            Some(block.source.start)
        });
        if let Some(offset) = block {
            self.anchor = Anchor {
                position: Position {
                    section: piece.section,
                    offset,
                },
                top: piece.origin.y - bounds.top(),
            };
        }
    }

    fn paint(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Result<()> {
        let Some(frame) = self.frame.take() else {
            return Ok(());
        };
        let painted = self.paint_frame(&frame, window, cx);
        self.frame = Some(frame);
        painted
    }

    fn paint_frame(
        &mut self,
        frame: &Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Result<()> {
        let tokens = self.tokens.clone();
        let selection = self.viewpoint.selection();
        let mut underlines = Vec::new();
        let mut selected_until = None;
        for piece in &frame.pieces {
            let mut inverted = Vec::new();
            for (look, part) in self.passage_boxes(piece) {
                match look {
                    PassageLook::Tint => window.paint_quad(fill(part, tokens.passage_tint)),
                    PassageLook::Grey => window.paint_quad(fill(part, tokens.grey_tint)),
                    PassageLook::Inverted => inverted.push(part),
                    PassageLook::Underline | PassageLook::Wavy => {
                        underlines.push((piece, look, part));
                    }
                }
            }
            if !selection.is_cursor() {
                let (start, end) = (selection.start(), selection.end());
                let mut parts = self.boxes(piece, start, end, tokens.line_break_width);
                // The space around a heading is selected with it.
                if let Some((first, top)) = parts.first_mut().zip(selected_until) {
                    *first = Bounds::from_corners(point(first.left(), top), first.bottom_right());
                }
                selected_until = parts.last().map(Bounds::bottom);
                for part in parts {
                    window.paint_quad(fill(part, tokens.selection));
                }
            }
            for part in inverted {
                window.paint_quad(fill(part, tokens.inverted));
            }
            self.paint_surroundings(piece, window, cx)?;
            let inverted = self.inverted_letters(piece);
            self.layout.paint(piece.slot, &inverted, window)?;
        }
        for (piece, look, part) in underlines {
            let line_height = piece.piece.kind.line_height(&tokens);
            let middle = part.bottom() - line_height / 2.;
            let place = point(part.left(), middle + line_height / 2. * PASSAGE_LINE_DROP);
            let is_wavy = look == PassageLook::Wavy;
            let style = UnderlineStyle {
                thickness: tokens.passage_line_width,
                color: Some(if is_wavy {
                    tokens.wavy_line
                } else {
                    tokens.passage_line
                }),
                wavy: is_wavy,
            };
            window.paint_underline(place, part.size.width, &style);
        }
        self.paint_unfinished_and_cursor(frame, window);
        Ok(())
    }

    /// Where the selected text is in the window, as last drawn. There's a box for each row that at
    /// least a part of is in the editor.
    pub fn selection_boxes(&mut self) -> Vec<Bounds<Pixels>> {
        let selection = self.viewpoint.selection();
        let bounds = self.reached(self.bounds);
        let boxes = self.with_last_frame(|editor, frame| {
            let mut boxes = Vec::new();
            for piece in &frame.pieces {
                boxes.extend(editor.boxes(piece, selection.start(), selection.end(), px(0.)));
            }
            boxes.retain(|part| part.size.width > px(0.) && part.intersects(&bounds));
            Some(boxes)
        });
        boxes.unwrap_or_default()
    }

    /// Where the cursor is in the window, as last drawn, if there's no selection and it's in the
    /// editor.
    pub fn cursor_box(&mut self) -> Option<Bounds<Pixels>> {
        let selection = self.viewpoint.selection();
        let bounds = self.reached(self.bounds);
        let tokens = self.tokens.clone();
        let cursor = self.with_last_frame(|editor, frame| {
            let place = editor.cursor_place(selection.head, frame)?;
            frame.cursor_bounds(&editor.layout, place, &tokens)
        });
        cursor.filter(|cursor| selection.is_cursor() && cursor.intersects(&bounds))
    }

    /// A passage with some look that's drawn under a point in the window, as last drawn. One that's
    /// drawn later comes first.
    pub fn passage_at(&mut self, place: Point<Pixels>, look: PassageLook) -> Option<Passage> {
        self.with_last_frame(|editor, frame| {
            let mut pieces = frame.pieces.iter().rev();
            pieces.find_map(|piece| {
                let passages = editor.passages_in(piece);
                let mut found = passages.into_iter().rev().filter_map(|index| {
                    let passage = editor.passages.get(index)?.clone();
                    if passage.look != look {
                        return None;
                    }
                    let boxes = editor.passage_parts(piece, &passage);
                    boxes
                        .iter()
                        .any(|part| part.contains(&place))
                        .then_some(passage)
                });
                found.next()
            })
        })
    }

    /// The indexes of the passages that can have a part in a piece.
    fn passages_in(&mut self, piece: &PlacedPiece) -> Vec<usize> {
        let Some(view) = self.view(piece.section) else {
            return Vec::new();
        };
        let blocks = view.blocks();
        let first = blocks.get(piece.blocks.start);
        let last = piece
            .blocks
            .end
            .checked_sub(1)
            .and_then(|last| blocks.get(last));
        let Some((first, last)) = first.zip(last) else {
            return Vec::new();
        };
        let source = first.source.start..last.source.end;
        let key = |passage: &Passage| (passage.section, passage.range.start);
        let earliest = source.start.saturating_sub(self.longest_passage);
        let from = self
            .passages
            .partition_point(|passage| key(passage) < (piece.section, earliest));
        let to = self
            .passages
            .partition_point(|passage| key(passage) <= (piece.section, source.end));
        let inside = (from..to).filter(|&index| {
            self.passages.get(index).is_some_and(|passage| {
                passage.section == piece.section && source.start <= passage.range.end
            })
        });
        inside.collect()
    }

    fn passage_parts(&mut self, piece: &PlacedPiece, passage: &Passage) -> Vec<Bounds<Pixels>> {
        let start = Position {
            section: passage.section,
            offset: passage.range.start,
        };
        let end = Position {
            offset: passage.range.end,
            ..start
        };
        self.boxes(piece, start, end, px(0.))
    }

    fn passage_boxes(&mut self, piece: &PlacedPiece) -> Vec<(PassageLook, Bounds<Pixels>)> {
        let mut boxes = Vec::new();
        for index in self.passages_in(piece) {
            let Some(passage) = self.passages.get(index).cloned() else {
                continue;
            };
            let parts = self.passage_parts(piece, &passage);
            boxes.extend(parts.into_iter().map(|part| (passage.look, part)));
        }
        boxes
    }

    /// The stretches of the piece's leaves that inverted passages cover, by the index of the leaf.
    fn inverted_letters(&mut self, piece: &PlacedPiece) -> Vec<(usize, Range<usize>)> {
        let Some(view) = self.view(piece.section) else {
            return Vec::new();
        };
        let mut letters = Vec::new();
        for index in self.passages_in(piece) {
            let Some(passage) = self.passages.get(index) else {
                continue;
            };
            if passage.look != PassageLook::Inverted {
                continue;
            }
            let start = piece.shift(view.screen_position(passage.range.start));
            let end = piece.shift(view.screen_position(passage.range.end));
            for (leaf_index, leaf) in piece.piece.leaves.iter().enumerate() {
                let block = piece.blocks.start + leaf.block;
                let leaf_end = leaf.start + leaf.text.len();
                let from = (start.block, start.offset).max((block, leaf.start));
                let to = (end.block, end.offset).min((block, leaf_end));
                if from < to && from.0 == block && to.0 == block {
                    letters.push((leaf_index, from.1 - leaf.start..to.1 - leaf.start));
                }
            }
        }
        letters
    }

    /// Where the part of a piece between two places in the document is.
    fn boxes(
        &mut self,
        piece: &PlacedPiece,
        start: Position,
        end: Position,
        line_break_width: Pixels,
    ) -> Vec<Bounds<Pixels>> {
        if piece.section < start.section || end.section < piece.section {
            return Vec::new();
        }
        let Some(view) = self.view(piece.section) else {
            return Vec::new();
        };
        let before = ScreenPosition {
            block: 0,
            offset: 0,
        };
        let after = ScreenPosition {
            block: view.blocks().len(),
            offset: 0,
        };
        let start = if start.section == piece.section {
            view.screen_position(start.offset)
        } else {
            before
        };
        let end = if end.section == piece.section {
            view.screen_position(end.offset)
        } else {
            after
        };
        piece.boxes(&(start..end), line_break_width, &self.layout)
    }

    fn paint_surroundings(
        &self,
        piece: &PlacedPiece,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Result<()> {
        let tokens = &self.tokens;
        if piece.surroundings.is_scene_break {
            let place = point(piece.origin.x, piece.origin.y + piece.height / 2.);
            let line = Bounds::new(place, size(piece.width, tokens.line_width));
            window.paint_quad(fill(line, tokens.line));
        }
        for marker in &piece.surroundings.markers {
            let shaped = shape_marker(&marker.text, tokens, window);
            let bounds =
                piece.marker_glyph_bounds(marker.level, shaped.width(), &self.layout, tokens);
            let line_height = bounds.size.height;
            shaped.paint(
                bounds.origin,
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            )?;
        }
        let mut bottom = piece.bottom();
        for picture in piece.surroundings.pictures.iter().rev() {
            let picture_size = picture.size(piece.width);
            bottom -= picture_size.height;
            let bounds = Bounds::new(point(piece.origin.x, bottom), picture_size);
            let image = picture.image.clone();
            window.paint_image(bounds, bounds, Corners::default(), image, 0, false)?;
        }
        Ok(())
    }

    fn paint_unfinished_and_cursor(&mut self, frame: &Frame, window: &mut Window) {
        let tokens = self.tokens.clone();
        let layout = &self.layout;
        for piece in &frame.pieces {
            let Some(unfinished) = &piece.unfinished else {
                continue;
            };
            for part in piece.unfinished_boxes(unfinished, layout) {
                let place = point(part.left(), part.bottom() - tokens.passage_line_width * 2.);
                let style = UnderlineStyle {
                    thickness: tokens.line_width,
                    color: Some(tokens.text),
                    wavy: false,
                };
                window.paint_underline(place, part.size.width, &style);
            }
        }
        let selection = self.viewpoint.selection();
        if !selection.is_cursor() || !self.focus.is_focused(window) {
            return;
        }
        let place = self.cursor_place(selection.head, frame);
        let layout = &self.layout;
        let cursor = place.and_then(|place| frame.cursor_bounds(layout, place, &tokens));
        if let Some(mut cursor) = cursor {
            cursor.origin.x -= tokens.cursor_width / 2.;
            cursor.size.width = tokens.cursor_width;
            window.paint_quad(fill(cursor, tokens.cursor));
        }
    }
}

/// A list item's bullet, number or check box, as the page draws it.
pub(crate) fn shape_marker(text: &SharedString, tokens: &Tokens, window: &Window) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font(tokens.reading_font.clone()),
        color: tokens.marker,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let text_system = window.text_system().clone();
    text_system.shape_line(text.clone(), tokens.text_size, &[run], None)
}
