use std::ops::Range;

use gpui::{
    A11ySubtreeBuilder, Bounds, Pixels,
    accesskit::{Node, NodeId, Rect, Role, TextDirection, TextPosition, TextSelection},
};
use pliny_doc::{Position, ScreenPosition};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    editor::Editor,
    frame::PlacedPiece,
    layout::{Geometry, Row},
    piece::{Leaf, PieceKind},
};

/// AccessKit counts the characters before a word with one byte.
const LONGEST_RUN: usize = 255;

/// The text for a screen reader, as one run for each row.
///
/// AccessKit's Mac adapter answers VoiceOver's questions about text from runs like these.
#[derive(Default)]
pub(crate) struct TextRuns {
    pub runs: Vec<Run>,
    ids: Vec<NodeId>,
    /// Each end as a run and a number of characters.
    pub selection: Option<((usize, usize), (usize, usize))>,
}

pub(crate) struct Run {
    section: usize,
    block: usize,
    /// Where the run's text starts in the block's.
    start: usize,
    /// The number of bytes in each character of the block's text.
    lengths: Vec<usize>,
    pub node: Option<Node>,
}

/// One character as the screen reader gets it.
struct Character<'a> {
    /// A picture's description stands for the picture.
    shown: &'a str,
    /// In the block's text.
    length: usize,
    edges: Option<Range<Pixels>>,
}

impl TextRuns {
    pub fn new(editor: &mut Editor, scale: f32) -> Self {
        let mut runs = Self::default();
        let Some(frame) = editor.frame.take() else {
            return runs;
        };
        if let Some((first, last)) = frame.pieces.first().zip(frame.pieces.last()) {
            runs.add_blocks(editor, first.section, 0..first.blocks.start);
            for piece in &frame.pieces {
                runs.add_piece(editor, piece, scale);
            }
            runs.add_blocks(editor, last.section, last.blocks.end..usize::MAX);
        }
        let selection = editor.viewpoint.selection();
        let is_at_row_end = editor.is_at_row_end;
        let anchor = runs.place(
            editor,
            selection.anchor,
            is_at_row_end && selection.is_cursor(),
        );
        let head = runs.place(editor, selection.head, is_at_row_end);
        runs.selection = anchor.zip(head);
        editor.frame = Some(frame);
        runs
    }

    /// Adds blocks that aren't laid out, so nothing says where they are on screen.
    fn add_blocks(&mut self, editor: &mut Editor, section: usize, blocks: Range<usize>) {
        let Some(view) = editor.view(section) else {
            return;
        };
        let count = blocks.len();
        for (index, block) in view
            .blocks()
            .iter()
            .enumerate()
            .skip(blocks.start)
            .take(count)
        {
            let mut characters = characters(&block.text);
            characters.push(line_break());
            self.add(section, index, 0, &characters);
        }
    }

    fn add_piece(&mut self, editor: &Editor, piece: &PlacedPiece, scale: f32) {
        let Some(geometry) = piece.geometry(&editor.layout) else {
            return;
        };
        let rows = geometry.rows();
        for (index, row) in rows.iter().enumerate() {
            let place = piece
                .row_in_block(row)
                .zip(piece.piece.leaves.get(row.leaf));
            let Some(((block, range), leaf)) = place else {
                continue;
            };
            let first_run = self.runs.len();
            let mut characters = row_characters(leaf, row, index, geometry);
            let next = rows.get(index + 1);
            let is_wrapped =
                next.is_some_and(|next| next.leaf == row.leaf && next.range.start == row.range.end);
            if !is_wrapped {
                characters.push(line_break());
            }
            self.add(piece.section, block, range.start, &characters);
            for node in self.runs.iter_mut().skip(first_run) {
                if let Some(node) = &mut node.node {
                    node.set_bounds(rectangle(row.bounds + piece.origin, scale));
                    node.set_font_size(piece.piece.kind.text_size(&editor.tokens).into());
                    if matches!(piece.piece.kind, PieceKind::Heading(_)) {
                        let weight = piece.piece.kind.weight(&editor.tokens);
                        node.set_font_weight(weight.0);
                    }
                }
            }
            self.set_positions(first_run, row, &characters, scale);
        }
    }

    fn set_positions(&mut self, first_run: usize, row: &Row, characters: &[Character], scale: f32) {
        let edges = characters.iter().map(|character| {
            let edges = character.edges.clone();
            edges.unwrap_or(row.bounds.right()..row.bounds.right())
        });
        let edges: Vec<Range<Pixels>> = edges.collect();
        let runs = self.runs.iter_mut().skip(first_run);
        for (run, edges) in runs.zip(edges.chunks(LONGEST_RUN)) {
            let from_left = |edge: Pixels| f32::from(edge - row.bounds.left()) * scale;
            if let Some(node) = &mut run.node {
                let positions: Vec<f32> = edges.iter().map(|edge| from_left(edge.start)).collect();
                node.set_character_positions(positions);
                let widths = edges
                    .iter()
                    .map(|edge| f32::from(edge.end - edge.start) * scale);
                node.set_character_widths(widths.collect::<Vec<f32>>());
            }
        }
    }

    fn add(&mut self, section: usize, block: usize, start: usize, characters: &[Character]) {
        let mut start = start;
        for characters in characters.chunks(LONGEST_RUN) {
            let lengths: Vec<usize> = characters.iter().map(|it| it.length).collect();
            let next = start + lengths.iter().sum::<usize>();
            self.runs.push(Run {
                section,
                block,
                start,
                lengths,
                node: Some(text_run(characters)),
            });
            start = next;
        }
    }

    /// The run a place in the document is in, and the number of characters before it. Where a row
    /// wraps, `is_at_row_end` chooses the first of the two rows.
    fn place(
        &self,
        editor: &mut Editor,
        position: Position,
        is_at_row_end: bool,
    ) -> Option<(usize, usize)> {
        let screen = editor.screen_position(position)?;
        let order = (position.section, screen.block, screen.offset);
        let next = self
            .runs
            .partition_point(|run| (run.section, run.block, run.start) <= order);
        let mut index = next.checked_sub(1)?;
        if is_at_row_end && self.runs.get(index)?.start == screen.offset && screen.offset > 0 {
            index = index.checked_sub(1)?;
        }
        let run = self.runs.get(index)?;
        let mut start = run.start;
        let before = run.lengths.iter().take_while(|length| {
            start += **length;
            // A line break has no length, and the cursor is never after it.
            **length > 0 && start <= screen.offset
        });
        Some((index, before.count()))
    }

    /// Hands the text to the screen reader's tree. It can be called once.
    pub fn describe(&mut self, builder: &mut A11ySubtreeBuilder) {
        self.ids.clear();
        let mut whole = String::new();
        for (index, run) in self.runs.iter_mut().enumerate() {
            let id = builder.synthetic_node_id(index);
            self.ids.push(id);
            if let Some(node) = run.node.take() {
                whole += node.value().unwrap_or_default();
                builder.push_child(id, node);
            }
        }
        let parent = builder.parent_node();
        parent.set_value(whole);
        if let Some((anchor, focus)) = self.selected_positions() {
            parent.set_text_selection(TextSelection { anchor, focus });
        }
    }

    /// Where the selection's anchor and head are in the tree.
    pub fn selected_positions(&self) -> Option<(TextPosition, TextPosition)> {
        let position = |(run, character_index): (usize, usize)| {
            let node = *self.ids.get(run)?;
            Some(TextPosition {
                node,
                character_index,
            })
        };
        let (anchor, head) = self.selection?;
        position(anchor).zip(position(head))
    }

    pub fn screen_position(&self, position: &TextPosition) -> Option<(usize, ScreenPosition)> {
        let index = self.ids.iter().position(|id| *id == position.node)?;
        let run = self.runs.get(index)?;
        let before = run.lengths.iter().take(position.character_index);
        let screen = ScreenPosition {
            block: run.block,
            offset: run.start + before.sum::<usize>(),
        };
        Some((run.section, screen))
    }
}

/// It isn't part of the block's text.
fn line_break() -> Character<'static> {
    Character {
        shown: "\n",
        length: 0,
        edges: None,
    }
}

fn characters(text: &str) -> Vec<Character<'_>> {
    let characters = text.graphemes(true).map(|shown| Character {
        shown,
        length: shown.len(),
        edges: None,
    });
    characters.collect()
}

fn row_characters<'a>(
    leaf: &'a Leaf,
    row: &Row,
    index: usize,
    geometry: &Geometry,
) -> Vec<Character<'a>> {
    let text = leaf.text.get(row.range.clone()).unwrap_or_default();
    let mut start = row.range.start;
    let mut left = row.bounds.left();
    let mut characters = characters(text);
    for character in &mut characters {
        let end = start + character.length;
        let span = leaf.spans.iter().find(|span| span.range.contains(&start));
        if let Some(picture) = span.and_then(|span| span.style.picture.as_ref()) {
            character.shown = shorten(&picture.description);
        }
        let right = geometry.cursor_x(index, end);
        character.edges = Some(left..right);
        (start, left) = (end, right);
    }
    characters
}

/// AccessKit counts the bytes of a character with one byte.
fn shorten(text: &str) -> &str {
    let mut end = text.len().min(usize::from(u8::MAX));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

fn text_run(characters: &[Character]) -> Node {
    let mut node = Node::new(Role::TextRun);
    node.set_text_direction(TextDirection::LeftToRight);
    node.set_value(characters.iter().map(|it| it.shown).collect::<String>());
    let lengths = characters.iter().map(|it| shorten(it.shown).len() as u8);
    node.set_character_lengths(lengths.collect::<Vec<u8>>());
    let is_space = |character: &Character| character.shown.chars().all(char::is_whitespace);
    let before = [true].into_iter().chain(characters.iter().map(is_space));
    let starts = characters
        .iter()
        .zip(before)
        .enumerate()
        .filter(|(_, (character, is_after_space))| *is_after_space && !is_space(character))
        .map(|(index, _)| index as u8);
    node.set_word_starts(starts.collect::<Vec<u8>>());
    node
}

fn rectangle(bounds: Bounds<Pixels>, scale: f32) -> Rect {
    let edge = |edge: Pixels| f64::from(f32::from(edge) * scale);
    Rect {
        x0: edge(bounds.left()),
        y0: edge(bounds.top()),
        x1: edge(bounds.right()),
        y1: edge(bounds.bottom()),
    }
}
