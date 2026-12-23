//! Describes the text to VoiceOver.
//!
//! GPUI 0.3.0 has no text field of its own to do this (zed-industries/gpui#274), but it lets an
//! element add AccessKit nodes under itself. AccessKit's Mac adapter answers VoiceOver's text
//! questions for a node that has `TextRun` children, so we give it one per visual row. That makes
//! VoiceOver's idea of a line the same as the one on screen.
//!
//! The approach comes from GPUI Kit's `a11y_text.rs` (Apache 2.0). The code here is our own.

use gpui::accesskit::{Node, NodeId, Rect, Role, TextDirection, TextPosition, TextSelection};
use gpui::{A11ySubtreeBuilder, SharedString};
use unicode_segmentation::UnicodeSegmentation;

use crate::editor::{Editor, PADDING_TOP};
use crate::layout::{Affinity, Row};
use crate::markdown::{Block, style};

/// AccessKit counts characters and word starts in a run with a `u8`.
const RUN_LIMIT: usize = 255;

/// The runs given to AccessKit in the last frame, to make sense of its replies.
#[derive(Debug, Default, Clone)]
pub struct Runs {
    /// Each run's id and byte range in the document, in order.
    runs: Vec<(NodeId, std::ops::Range<usize>)>,
}

impl Runs {
    /// The byte offset of a position in one of the runs.
    pub fn offset(&self, text: &str, position: &TextPosition) -> Option<usize> {
        let (_, range) = self.runs.iter().find(|(id, _)| *id == position.node)?;
        let run = text.get(range.clone())?;
        let mut characters = run.grapheme_indices(true).map(|(i, _)| i);
        let at = characters.nth(position.character_index);
        Some(range.start + at.unwrap_or(run.len()))
    }

    fn position(&self, text: &str, offset: usize, affinity: Affinity) -> Option<TextPosition> {
        // At a wrap point the offset is in two runs, and the affinity says which one to use.
        let i = self.runs.partition_point(|(_, r)| r.start <= offset);
        let mut i = i.checked_sub(1)?;
        if affinity == Affinity::Upstream && i > 0 && self.runs[i].1.start == offset {
            i -= 1;
        }
        let (node, range) = &self.runs[i];
        let before = text.get(range.start..offset)?;
        Some(TextPosition {
            node: *node,
            character_index: before.graphemes(true).count(),
        })
    }
}

/// Adds the text and selection to the node being built. `scale` is pixels per point, and `origin`
/// is where the editor is in the window.
pub fn describe(
    editor: &Editor,
    origin: (f32, f32),
    scale: f32,
    builder: &mut A11ySubtreeBuilder,
) -> Runs {
    let mut runs = Runs::default();
    let column = editor.column();
    for line in 0..column.len() {
        let text = column.line_text(line);
        let start = column.line_start(line);
        let (block, spans) = column.line_style(line);
        let Some(laid_out) = column.line_box(line) else {
            // Not laid out yet, so its rows aren't known. Its words still are.
            let end = (start + text.len() + 1).min(editor.text().len());
            add_plain_runs(editor, start..end, builder, &mut runs);
            continue;
        };
        let last = laid_out.rows.len() - 1;
        for (i, row) in laid_out.rows.iter().enumerate() {
            let range = start + row.range.start..start + row.range.end;
            let ends_line = i == last;
            let has_break = ends_line && range.end < editor.text().len();
            let end = range.end + usize::from(has_break);
            let characters = row.stops.len() - 1 + usize::from(has_break);
            if characters > RUN_LIMIT {
                add_plain_runs(editor, range.start..end, builder, &mut runs);
                continue;
            }
            let mut node = text_run(&editor.text()[range.start..end]);
            let top = origin.1 + PADDING_TOP - editor.scroll() + column.line_top(line);
            let top = top + laid_out.row_height * i as f32;
            place(
                &mut node,
                row,
                has_break,
                origin.0 + editor.column_x(),
                scale,
            );
            let (x0, x1) = node.bounds().map_or((0.0, 0.0), |b| (b.x0, b.x1));
            node.set_bounds(Rect {
                x0,
                x1,
                y0: f64::from(top * scale),
                y1: f64::from((top + laid_out.row_height) * scale),
            });
            node.set_font_size(block.text_size());
            let all = |flag| !spans.is_empty() && spans.iter().all(|(_, f)| f & flag != 0);
            if matches!(block, Block::Heading(_)) || all(style::BOLD) {
                node.set_font_weight(700.0);
            }
            if all(style::ITALIC) {
                node.set_italic();
            }
            push(node, range.start..end, builder, &mut runs);
        }
    }

    let anchor = if editor.is_reversed() {
        editor.selection().end
    } else {
        editor.selection().start
    };
    let head = editor.head();
    let text = editor.text();
    let anchor_affinity = if editor.selection().is_empty() {
        head.affinity
    } else {
        Affinity::Downstream
    };
    if let (Some(anchor), Some(focus)) = (
        runs.position(text, anchor, anchor_affinity),
        runs.position(text, head.offset, head.affinity),
    ) {
        let node = builder.parent_node();
        node.set_text_selection(TextSelection { anchor, focus });
        node.set_value(text);
    }
    runs
}

pub fn comment_label(body: &str, passage: &str) -> SharedString {
    format!("Comment on \u{201c}{passage}\u{201d}: {body}").into()
}

/// A run with its words described but no position on screen.
fn text_run(text: &str) -> Node {
    let mut node = Node::new(Role::TextRun);
    node.set_text_direction(TextDirection::LeftToRight);
    node.set_value(text);
    let mut lengths = Vec::new();
    let mut word_starts = Vec::new();
    let mut after_space = true;
    for character in text.graphemes(true) {
        let is_space = character.chars().all(char::is_whitespace);
        if after_space && !is_space {
            word_starts.push(lengths.len() as u8);
        }
        after_space = is_space;
        lengths.push(u8::try_from(character.len()).unwrap_or(u8::MAX));
    }
    node.set_character_lengths(lengths);
    node.set_word_starts(word_starts);
    node
}

/// Says where each character of a row is.
fn place(node: &mut Node, row: &Row, has_break: bool, left: f32, scale: f32) {
    let first = row.stops[0].1;
    let mut positions = Vec::with_capacity(row.stops.len());
    let mut widths = Vec::with_capacity(row.stops.len());
    for pair in row.stops.windows(2) {
        positions.push((pair[0].1 - first) * scale);
        widths.push((pair[1].1 - pair[0].1) * scale);
    }
    let end = row.stops[row.stops.len() - 1].1;
    if has_break {
        positions.push((end - first) * scale);
        widths.push(0.0);
    }
    node.set_character_positions(positions);
    node.set_character_widths(widths);
    node.set_bounds(Rect {
        x0: f64::from((left + first) * scale),
        x1: f64::from((left + end) * scale),
        y0: 0.0,
        y1: 0.0,
    });
}

fn add_plain_runs(
    editor: &Editor,
    range: std::ops::Range<usize>,
    builder: &mut A11ySubtreeBuilder,
    runs: &mut Runs,
) {
    let text = &editor.text()[range.clone()];
    let mut starts: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .step_by(RUN_LIMIT)
        .collect();
    if starts.is_empty() {
        starts.push(0);
    }
    starts.push(text.len());
    for part in starts.windows(2) {
        let node = text_run(&text[part[0]..part[1]]);
        push(
            node,
            range.start + part[0]..range.start + part[1],
            builder,
            runs,
        );
    }
}

fn push(
    node: Node,
    range: std::ops::Range<usize>,
    builder: &mut A11ySubtreeBuilder,
    runs: &mut Runs,
) {
    let id = builder.synthetic_node_id(runs.runs.len());
    builder.push_child(id, node);
    runs.runs.push((id, range));
}
