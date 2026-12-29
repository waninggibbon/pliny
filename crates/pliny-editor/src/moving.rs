use std::{ops::Range, time::Duration};

use gpui::{
    Action, Bounds, Context, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    SharedString, Task, Window, point, px,
};
use pliny_doc::{BlockKind, Command, Position, ScreenPosition, Selection, View, ViewBlock};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    editor::Editor,
    editor_element::shape_marker,
    frame::{Anchor, Frame},
};

/// How often the page scrolls while the mouse drags past its edge.
const DRAG_INTERVAL: Duration = Duration::from_millis(30);

/// Which part of the way from the edge to the mouse the page scrolls each time.
const DRAG_SPEED: f32 = 0.25;

/// Further up than any block is tall.
const FAR_ABOVE: Pixels = px(-1_000_000.);

/// Moves the cursor, or the end of the selection that moves.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = editor, no_json)]
pub struct Move {
    pub direction: Direction,
    /// Whether the other end of the selection stays where it is.
    pub selects: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
    RowStart,
    RowEnd,
    WordBefore,
    WordAfter,
    ParagraphStart,
    ParagraphEnd,
    /// The start of the paragraph, or of the one above if the cursor is there already.
    ParagraphAbove,
    /// The end of the paragraph, or of the one below if the cursor is there already.
    ParagraphBelow,
    PageUp,
    PageDown,
    DraftStart,
    DraftEnd,
}

/// Scrolls to an end of the draft, and leaves the cursor where it is.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = editor, no_json)]
pub enum ScrollTo {
    DraftStart,
    DraftEnd,
}

/// Deletes the selection, or everything from the cursor to a place.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = editor, no_json)]
pub enum DeleteTo {
    RowStart,
    ParagraphEnd,
}

/// What a drag selects at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Letter,
    Word,
    Paragraph,
}

/// The mouse button is down since a click in the text.
pub(crate) struct Dragging {
    unit: Unit,
    /// The word or paragraph that the drag started in.
    first: Option<Selection>,
    place: Point<Pixels>,
    scrolling: Option<Task<()>>,
}

impl Editor {
    pub(crate) fn on_move(&mut self, movement: &Move, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        match movement.direction {
            Direction::Left => self.move_beside(false, movement.selects, cx),
            Direction::Right => self.move_beside(true, movement.selects, cx),
            Direction::Up | Direction::Down | Direction::RowStart | Direction::RowEnd => {
                self.show_cursor_first(cx);
                let movement = movement.clone();
                self.with_frame(window, cx, move |editor, _, cx| {
                    editor.move_by_row(&movement, cx);
                });
            }
            Direction::PageUp => self.move_by_page(false, movement.selects, window, cx),
            Direction::PageDown => self.move_by_page(true, movement.selects, window, cx),
            _ => self.move_far(movement, cx),
        }
    }

    fn move_far(&mut self, movement: &Move, cx: &mut Context<Self>) {
        let selection = self.viewpoint.selection();
        let is_forward = matches!(
            movement.direction,
            Direction::WordAfter
                | Direction::ParagraphEnd
                | Direction::ParagraphBelow
                | Direction::DraftEnd
        );
        let from = if movement.selects {
            selection.head
        } else if is_forward {
            selection.end()
        } else {
            selection.start()
        };
        let head = match movement.direction {
            Direction::WordBefore | Direction::WordAfter => self.word_beside(from, is_forward),
            Direction::ParagraphStart | Direction::ParagraphEnd => {
                self.paragraph_edge(from, is_forward, false)
            }
            Direction::ParagraphAbove | Direction::ParagraphBelow => {
                self.paragraph_edge(from, is_forward, true)
            }
            _ => Some(self.draft_edge(is_forward)),
        };
        self.column_x = None;
        if let Some(head) = head {
            self.step_head(head, movement.selects, false, cx);
        }
    }

    fn draft_edge(&self, is_end: bool) -> Position {
        let section = if is_end {
            self.section_count().saturating_sub(1)
        } else {
            0
        };
        let offset = if is_end {
            self.section_text(section).len()
        } else {
            0
        };
        Position { section, offset }
    }

    /// The far side of the next word, or the end of the section if there is none, or the next
    /// section if the cursor is there already.
    fn word_beside(&mut self, from: Position, is_forward: bool) -> Option<Position> {
        let view = self.view(from.section)?;
        let screen = view.screen_position(from.offset);
        if let Some(word) = view.word_beside(screen, !is_forward) {
            let offset = view.source_offset(word)?;
            return Some(Position { offset, ..from });
        }
        let offset = if is_forward {
            self.section_text(from.section).len()
        } else {
            0
        };
        let edge = Position { offset, ..from };
        let is_there = self.screen_position(edge) == Some(screen);
        Some(if is_there {
            self.beside_section(from, is_forward)
        } else {
            edge
        })
    }

    /// The start or end of the paragraph at a place. `goes_on` goes to the next one from there.
    fn paragraph_edge(&mut self, from: Position, is_end: bool, goes_on: bool) -> Option<Position> {
        let view = self.view(from.section)?;
        let screen = view.screen_position(from.offset);
        let edge_of = |screen: ScreenPosition| {
            let paragraph = paragraph_at(view.blocks().get(screen.block)?, screen.offset);
            let offset = if is_end {
                paragraph.end
            } else {
                paragraph.start
            };
            Some(ScreenPosition { offset, ..screen })
        };
        let mut edge = edge_of(screen)?;
        if goes_on && edge == screen {
            let Some(beside) = beside_paragraph(&view, edge, is_end) else {
                return Some(self.beside_section(from, is_end));
            };
            edge = edge_of(beside)?;
        }
        let offset = view.source_offset(edge)?;
        Some(Position { offset, ..from })
    }

    /// Scrolls by a page, and moves the cursor to what's now in the place it had in the window.
    fn move_by_page(
        &mut self,
        is_down: bool,
        selects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_cursor_first(cx);
        self.with_frame(window, cx, move |editor, window, cx| {
            let head = editor.viewpoint.selection().head;
            let Some(cursor) = editor.cursor_bounds(head) else {
                return;
            };
            let place = point(editor.column_x.unwrap_or(cursor.left()), cursor.center().y);
            let line_height = editor.tokens.text_size * editor.tokens.line_height;
            let page = (editor.bounds.size.height - line_height * 2.).max(line_height);
            let before = editor.anchor;
            editor.scroll_by(if is_down { -page } else { page }, cx);
            editor.with_frame(window, cx, move |editor, _, cx| {
                let after = editor.anchor;
                let is_still =
                    after.position == before.position && (after.top - before.top).abs() < px(1.);
                let target = if is_still {
                    Some((editor.draft_edge(is_down), false))
                } else {
                    editor.position_at(place)
                };
                if let Some((head, is_at_row_end)) = target {
                    editor.step_head(head, selects, is_at_row_end, cx);
                    editor.column_x = Some(place.x);
                }
            });
        });
    }

    fn cursor_bounds(&mut self, position: Position) -> Option<Bounds<Pixels>> {
        self.with_last_frame(|editor, frame| {
            let place = editor.cursor_place(position, frame)?;
            frame.cursor_bounds(&editor.layout, place, &editor.tokens)
        })
    }

    /// The position closest to a point in the window, and whether that's at the end of a row that
    /// wraps.
    fn position_at(&mut self, place: Point<Pixels>) -> Option<(Position, bool)> {
        self.with_last_frame(|editor, frame| {
            let target = frame.place_at(&editor.layout, place);
            editor.position_in(target, frame)
        })
    }

    pub(crate) fn with_last_frame<R>(
        &mut self,
        read: impl FnOnce(&mut Self, &Frame) -> Option<R>,
    ) -> Option<R> {
        let frame = self.frame.take()?;
        let found = read(self, &frame);
        self.frame = Some(frame);
        found
    }

    /// Scrolls the page down by a distance, or up if it's negative.
    fn scroll_by(&mut self, distance: Pixels, cx: &mut Context<Self>) {
        self.anchor.top += distance;
        self.is_frame_current = false;
        self.should_show_cursor = false;
        cx.notify();
    }

    pub(crate) fn on_scroll_to(&mut self, end: &ScrollTo, _: &mut Window, cx: &mut Context<Self>) {
        self.anchor = match end {
            ScrollTo::DraftStart => Anchor::start(&self.tokens),
            // The page never ends above the bottom of the window, so this comes down as far as it
            // has to.
            ScrollTo::DraftEnd => Anchor {
                position: self.draft_edge(true),
                top: FAR_ABOVE,
            },
        };
        self.scroll_by(px(0.), cx);
    }

    pub(crate) fn on_delete_to(
        &mut self,
        end: &DeleteTo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_composition(cx);
        let selection = self.viewpoint.selection();
        let head = selection.head;
        if !selection.is_cursor() {
            self.run_now(&Command::DeleteTo(head.offset), cx);
            return;
        }
        match end {
            DeleteTo::ParagraphEnd => {
                let to = self.paragraph_edge(head, true, false);
                self.delete_to(to, Command::Delete, cx);
            }
            DeleteTo::RowStart => {
                self.show_cursor_first(cx);
                self.with_frame(window, cx, move |editor, _, cx| {
                    let start = editor.with_last_frame(|editor, frame| {
                        let cursor = editor.cursor_place(head, frame)?;
                        let start = frame.row_end(&editor.layout, cursor, false);
                        editor.position_in(start, frame)
                    });
                    editor.delete_to(start.map(|(start, _)| start), Command::Backspace, cx);
                });
            }
        }
    }

    /// Runs another command if there is nothing between the cursor and the place.
    fn delete_to(&mut self, to: Option<Position>, beside: Command, cx: &mut Context<Self>) {
        let Some(to) = to else {
            return;
        };
        let head = self.viewpoint.selection().head;
        let is_there = self.screen_position(to) == self.screen_position(head);
        let command = if is_there {
            beside
        } else {
            Command::DeleteTo(to.offset)
        };
        self.run_now(&command, cx);
    }

    pub(crate) fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.finish_composition(cx);
        if event.click_count <= 1 && !event.modifiers.shift {
            self.pressed_task = self.task_at(event.position, window);
            if self.pressed_task.is_some() {
                return;
            }
        }
        let unit = match event.click_count {
            0 | 1 => Unit::Letter,
            2 => Unit::Word,
            _ => Unit::Paragraph,
        };
        self.dragging = Some(Dragging {
            unit,
            first: None,
            place: event.position,
            scrolling: None,
        });
        self.column_x = None;
        let (place, selects) = (event.position, event.modifiers.shift);
        self.with_frame(window, cx, move |editor, _, cx| {
            if unit == Unit::Letter {
                editor.click(place, selects, cx);
            } else if let Some(range) = editor.range_at(place, unit) {
                if let Some(dragging) = &mut editor.dragging {
                    dragging.first = Some(range);
                }
                editor.move_selection(range, false, cx);
            }
            editor.stay_under_mouse();
        });
    }

    /// Text past the editor's edges stays where it is when the mouse selects it. Otherwise the
    /// second click of two would be on other words.
    fn stay_under_mouse(&mut self) {
        if self.has_reach() {
            self.should_show_cursor = false;
        }
    }

    /// Where the task starts whose check box is drawn at a point, as last drawn.
    fn task_at(&mut self, place: Point<Pixels>, window: &Window) -> Option<Position> {
        let tokens = self.tokens.clone();
        let width = |text: &SharedString| shape_marker(text, &tokens, window).width();
        self.with_last_frame(|editor, frame| {
            let mut pieces = frame.pieces.iter();
            pieces.find_map(|piece| {
                let offset = piece.task_at(place, &editor.layout, &tokens, &width)?;
                Some(Position {
                    section: piece.section,
                    offset,
                })
            })
        })
    }

    /// Ticks or clears a check box without moving the cursor, as Notes does.
    fn tick_task(&mut self, task: Position, cx: &mut Context<Self>) {
        self.act(cx, |editor, cx| {
            editor.change(
                |document, viewpoint| pliny_doc::toggle_done(document, viewpoint, Some(task)),
                true,
                cx,
            )
        });
    }

    fn click(&mut self, place: Point<Pixels>, selects: bool, cx: &mut Context<Self>) {
        if let Some((head, is_at_row_end)) = self.position_at(place) {
            self.move_head(head, selects, is_at_row_end, cx);
        }
    }

    /// The word or paragraph under a point in the window.
    fn range_at(&mut self, place: Point<Pixels>, unit: Unit) -> Option<Selection> {
        let (position, is_at_row_end) = self.position_at(place)?;
        let left = self.cursor_bounds(position)?.left();
        let view = self.view(position.section)?;
        let mut screen = view.screen_position(position.offset);
        let block = view.blocks().get(screen.block)?;
        let range = if unit == Unit::Paragraph {
            paragraph_at(block, screen.offset)
        } else {
            // The closest place is after the letter if the mouse is on its right half.
            if place.x < left || is_at_row_end {
                let above = block.text.get(..screen.offset).unwrap_or_default();
                let letter = above.grapheme_indices(true).next_back();
                screen.offset = letter.map_or(0, |(start, _)| start);
            }
            view.word_at(screen)
        };
        let end = |offset| {
            let offset = view.source_offset(ScreenPosition { offset, ..screen })?;
            Some(Position { offset, ..position })
        };
        Some(Selection {
            anchor: end(range.start)?,
            head: end(range.end)?,
        })
    }

    pub(crate) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.reached(self.bounds);
        let Some(dragging) = self.dragging.as_mut().filter(|_| event.dragging()) else {
            return;
        };
        dragging.place = event.position;
        let is_past_edge = event.position.y < bounds.top() || bounds.bottom() < event.position.y;
        if !is_past_edge {
            dragging.scrolling = None;
            let place = event.position;
            self.with_frame(window, cx, move |editor, _, cx| {
                editor.drag_to(place, cx);
                editor.stay_under_mouse();
            });
        } else if dragging.scrolling.is_none() {
            let scrolling = cx.spawn_in(window, async move |editor, cx| {
                loop {
                    cx.background_executor().timer(DRAG_INTERVAL).await;
                    let scrolled = editor.update_in(cx, Self::scroll_to_mouse);
                    if scrolled.is_err() {
                        break;
                    }
                }
            });
            dragging.scrolling = Some(scrolling);
        }
    }

    fn scroll_to_mouse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.dragging.as_ref().map(|dragging| dragging.place) else {
            return;
        };
        let bounds = self.reached(self.bounds);
        let edge = place.y.clamp(bounds.top(), bounds.bottom());
        self.scroll_by((edge - place.y) * DRAG_SPEED, cx);
        self.with_frame(window, cx, move |editor, _, cx| {
            editor.drag_to(point(place.x, edge), cx);
            editor.should_show_cursor = false;
        });
    }

    /// Selects everything between where a drag started and a point, in whole words or paragraphs
    /// if it started with several clicks.
    fn drag_to(&mut self, place: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(dragging) = &self.dragging else {
            return;
        };
        let (unit, first) = (dragging.unit, dragging.first);
        let Some(first) = first else {
            self.click(place, true, cx);
            return;
        };
        let Some(range) = self.range_at(place, unit) else {
            return;
        };
        let selection = if range.start() < first.start() {
            Selection {
                anchor: first.end(),
                head: range.start(),
            }
        } else {
            Selection {
                anchor: first.start(),
                head: range.end().max(first.end()),
            }
        };
        self.move_selection(selection, false, cx);
    }

    pub(crate) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(task) = self.pressed_task.take()
            && self.task_at(event.position, window) == Some(task)
        {
            self.tick_task(task, cx);
        }
        if self.dragging.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn select_all(&mut self, cx: &mut Context<Self>) {
        let selection = Selection {
            anchor: self.draft_edge(false),
            head: self.draft_edge(true),
        };
        self.select(selection, cx);
        self.should_show_cursor = false;
    }
}

/// In code and other source, a paragraph is a line.
fn paragraph_at(block: &ViewBlock, offset: usize) -> Range<usize> {
    let is_source = matches!(
        block.kind,
        BlockKind::Code { .. } | BlockKind::Properties | BlockKind::Source
    );
    if !is_source {
        return 0..block.text.len();
    }
    let (above, below) = block.text.split_at_checked(offset).unwrap_or_default();
    let start = above.rfind('\n').map_or(0, |line_break| line_break + 1);
    let end = below.find('\n').unwrap_or(below.len());
    start..offset + end
}

/// A place in the next paragraph with text after the end of one, or before its start.
fn beside_paragraph(view: &View, edge: ScreenPosition, is_after: bool) -> Option<ScreenPosition> {
    let blocks = view.blocks().iter().enumerate();
    let is_filled = |(_, block): &(usize, &ViewBlock)| block.kind != BlockKind::Blank;
    if is_after {
        let length = view.blocks().get(edge.block)?.text.len();
        if edge.offset < length {
            let offset = edge.offset + 1;
            return Some(ScreenPosition { offset, ..edge });
        }
        let (block, _) = blocks.skip(edge.block + 1).find(is_filled)?;
        return Some(ScreenPosition { block, offset: 0 });
    }
    if let Some(offset) = edge.offset.checked_sub(1) {
        return Some(ScreenPosition { offset, ..edge });
    }
    let (block, above) = blocks.take(edge.block).rfind(is_filled)?;
    let offset = above.text.len();
    Some(ScreenPosition { block, offset })
}
