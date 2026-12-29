use std::{ops::Range, rc::Rc, sync::Arc};

use gpui::{FontWeight, Pixels, RenderImage, SharedString, Size, px};
use pliny_doc::{
    Alignment, BlockKind, Container, ContainerKind, Format, RunKind, ScreenPosition, View,
    ViewBlock, ViewMode,
};
use pliny_theme::Heading;

use crate::tokens::Tokens;

/// What the layout lays out at once: a block of text, or a whole table.
///
/// Two pieces that are equal look the same, so the layout can use its work again. A piece doesn't
/// know where in the document it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub kind: PieceKind,
    /// The texts a cursor can go in, in reading order. There is always at least one.
    pub leaves: Vec<Leaf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PieceKind {
    Body,
    /// From 1 to 6.
    Heading(u8),
    Code,
    /// An empty line.
    Blank,
    Table {
        /// One for each column.
        alignments: Vec<Alignment>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Leaf {
    /// Counts from the piece's first block.
    pub block: usize,
    /// Where the leaf's text starts in the block's.
    pub start: usize,
    pub row: usize,
    pub column: usize,
    /// Each picture is one U+FFFC.
    pub text: SharedString,
    /// Covers the text in order, without gaps.
    pub spans: Vec<Span>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: SpanStyle,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpanStyle {
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_struck: bool,
    pub is_code: bool,
    pub is_symbol: bool,
    pub is_link: bool,
    pub is_reference: bool,
    pub is_quoted: bool,
    pub picture: Option<Picture>,
}

#[derive(Clone, Debug)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    pub description: SharedString,
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.image.id == other.image.id && self.description == other.description
    }
}

impl Picture {
    /// Pictures shrink to fit, and never grow.
    pub fn size(&self, width: Pixels) -> Size<Pixels> {
        let natural = self.image.size(0).map(|side| px(i32::from(side) as f32));
        let scale = (width / natural.width).min(1.);
        natural.map(|side| side * scale)
    }
}

/// Finds the image at an address in the draft. Returns `None` if there isn't one to show.
pub type Pictures = Rc<dyn Fn(&str) -> Option<Arc<RenderImage>>>;

/// Text from an input method that isn't in the document yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unfinished {
    pub position: ScreenPosition,
    pub text: String,
}

impl PieceKind {
    fn heading<'a>(&self, tokens: &'a Tokens) -> Option<&'a Heading> {
        match self {
            Self::Heading(level) => tokens.heading(*level),
            _ => None,
        }
    }

    pub fn text_size(&self, tokens: &Tokens) -> Pixels {
        match self {
            Self::Code => tokens.code_size,
            _ => {
                let scale = self.heading(tokens).map_or(1., |heading| heading.size);
                tokens.text_size * scale
            }
        }
    }

    pub fn line_height(&self, tokens: &Tokens) -> Pixels {
        if *self == Self::Blank {
            return tokens.blank_line_height;
        }
        let heading = self.heading(tokens);
        let line_height = heading.map_or(tokens.line_height, |heading| heading.line_height);
        (self.text_size(tokens) * line_height).round()
    }

    pub fn weight(&self, tokens: &Tokens) -> FontWeight {
        let heading = self.heading(tokens);
        heading.map_or(FontWeight::NORMAL, |heading| FontWeight(heading.weight))
    }

    /// The space above and below the text that belongs to the piece.
    pub fn spaces(&self, tokens: &Tokens) -> (Pixels, Pixels) {
        let heading = self.heading(tokens);
        let space = |scale: f32| (tokens.text_size * scale).round();
        heading.map_or_else(Default::default, |heading| {
            (space(heading.space_above), space(heading.space_below))
        })
    }

    pub fn font_family(&self, tokens: &Tokens) -> SharedString {
        match self {
            Self::Code => tokens.code_font.clone(),
            _ => tokens.reading_font.clone(),
        }
    }
}

impl SpanStyle {
    pub fn color(&self, tokens: &Tokens) -> gpui::Hsla {
        if self.is_symbol {
            tokens.faded
        } else if self.is_link {
            tokens.link
        } else if self.is_reference {
            tokens.reference
        } else if self.is_quoted {
            tokens.quote
        } else {
            tokens.text
        }
    }
}

fn table_of(block: &ViewBlock) -> Option<&Container> {
    let is_table = |container: &&Container| container.kind == ContainerKind::Table;
    block.containers.iter().rfind(is_table)
}

/// The blocks that are laid out together with this one.
pub(crate) fn piece_around(view: &View, block: usize) -> Range<usize> {
    let blocks = view.blocks();
    let Some(table) = blocks.get(block).and_then(table_of) else {
        return block..block + 1;
    };
    let is_outside = |other: &ViewBlock| table_of(other) != Some(table);
    let mut before = blocks.iter().take(block);
    let mut after = blocks.iter().skip(block);
    let start = before.rposition(is_outside).map_or(0, |at| at + 1);
    let end = after
        .position(is_outside)
        .map_or(blocks.len(), |at| block + at);
    start..end
}

impl Piece {
    pub(crate) fn new(
        view: &View,
        blocks: Range<usize>,
        mode: ViewMode,
        unfinished: Option<&Unfinished>,
        pictures: &Pictures,
    ) -> Self {
        let shown = view.blocks().range(blocks.clone()).into_iter().flatten();
        let leaves = shown.clone().zip(blocks).enumerate();
        let leaves = leaves.map(|(relative, (block, index))| {
            let unfinished = unfinished.filter(|unfinished| unfinished.position.block == index);
            leaf(block, relative, mode, unfinished, pictures)
        });
        let first = shown.clone().next();
        if first.and_then(table_of).is_some() {
            return Self::table(shown.zip(leaves));
        }
        let leaves: Vec<Leaf> = leaves.collect();
        let is_empty = leaves.iter().all(|leaf| leaf.text.is_empty());
        let kind = match first.map(|block| &block.kind) {
            Some(BlockKind::Heading(level)) => PieceKind::Heading(*level),
            Some(BlockKind::Code { .. } | BlockKind::Properties | BlockKind::Source) => {
                PieceKind::Code
            }
            Some(BlockKind::Blank) if is_empty => PieceKind::Blank,
            _ => PieceKind::Body,
        };
        Self { kind, leaves }
    }

    fn table<'a>(cells: impl Iterator<Item = (&'a ViewBlock, Leaf)>) -> Self {
        let mut leaves = Vec::new();
        let mut alignments = Vec::new();
        let mut last_kind = None;
        let (mut row, mut column) = (0, 0);
        for (block, mut leaf) in cells {
            let row_kind = match &block.kind {
                BlockKind::TableCell {
                    row,
                    column: cell_column,
                    alignment,
                } => {
                    if *row == 0 {
                        alignments.push(*alignment);
                    }
                    column = *cell_column;
                    Some(TableRow::Cells(*row))
                }
                BlockKind::TableRule => Some(TableRow::Rule),
                // A row can have more cells than the header. They come as one block of source,
                // which gets a column of its own.
                _ => {
                    column += 1;
                    last_kind
                }
            };
            row += usize::from(last_kind.is_some() && row_kind != last_kind);
            last_kind = row_kind;
            leaf.row = row;
            leaf.column = column;
            if row_kind == Some(TableRow::Rule) {
                leaves.extend(rule_cells(&leaf, alignments.len()));
            } else {
                leaves.push(leaf);
            }
        }
        Self {
            kind: PieceKind::Table { alignments },
            leaves,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableRow {
    Cells(usize),
    Rule,
}

/// Splits the line under a table's header, so that each part goes in its column.
fn rule_cells(rule: &Leaf, columns: usize) -> Vec<Leaf> {
    let pipes = rule.text.match_indices('|').map(|(at, _)| at);
    let starts = pipes.filter(|at| *at > 0).take(columns.saturating_sub(1));
    let mut starts: Vec<usize> = [0].into_iter().chain(starts).collect();
    starts.push(rule.text.len());
    let ranges = starts.iter().zip(starts.iter().skip(1)).enumerate();
    ranges
        .map(|(column, (start, end))| {
            let text = rule.text.get(*start..*end).unwrap_or_default();
            Leaf {
                block: rule.block,
                start: *start,
                row: rule.row,
                column,
                text: SharedString::from(text.to_string()),
                spans: vec![Span {
                    range: 0..text.len(),
                    style: SpanStyle {
                        is_symbol: true,
                        ..SpanStyle::default()
                    },
                }],
            }
        })
        .collect()
}

fn leaf(
    block: &ViewBlock,
    relative: usize,
    mode: ViewMode,
    unfinished: Option<&Unfinished>,
    pictures: &Pictures,
) -> Leaf {
    let mut spans: Vec<Span> = Vec::new();
    let is_quoted = is_quoted(block);
    for run in &block.runs {
        let picture = match mode {
            ViewMode::Hidden => picture(&run.kind, pictures),
            ViewMode::Faded => None,
        };
        let is_prose = run.kind != RunKind::Symbol && !run.formats.contains(Format::Code);
        let style = SpanStyle {
            is_bold: run.formats.contains(Format::Bold),
            is_italic: run.formats.contains(Format::Italic) != (is_quoted && is_prose),
            is_struck: run.formats.contains(Format::Strikethrough),
            is_code: run.formats.contains(Format::Code),
            is_symbol: run.kind == RunKind::Symbol || block.kind == BlockKind::TableRule,
            is_link: run.link.is_some() && run.kind != RunKind::Symbol,
            is_reference: run.kind == RunKind::FootnoteReference && mode == ViewMode::Hidden,
            is_quoted,
            picture,
        };
        match spans.last_mut() {
            Some(last) if last.style == style => last.range.end = run.screen.end,
            _ => spans.push(Span {
                range: run.screen.clone(),
                style,
            }),
        }
    }
    let mut text = block.text.clone();
    if let Some(Unfinished {
        position,
        text: added,
    }) = unfinished
        && let Some((before, after)) = block.text.split_at_checked(position.offset)
    {
        text = [before, added, after].concat();
        let plain = SpanStyle {
            is_italic: is_quoted,
            is_quoted,
            ..SpanStyle::default()
        };
        insert_into_spans(&mut spans, position.offset, added.len(), &plain);
    }
    Leaf {
        block: relative,
        start: 0,
        row: 0,
        column: 0,
        text: text.into(),
        spans,
    }
}

/// Whether the block is prose in a quote, which is grey and italic.
fn is_quoted(block: &ViewBlock) -> bool {
    let is_quote = |container: &Container| container.kind == ContainerKind::Quote;
    let is_code = matches!(
        block.kind,
        BlockKind::Code { .. } | BlockKind::Properties | BlockKind::Source
    );
    !is_code && block.containers.iter().any(is_quote)
}

/// Text that isn't finished looks like the character before it, or like `plain` if there's none.
fn insert_into_spans(spans: &mut Vec<Span>, offset: usize, length: usize, plain: &SpanStyle) {
    let holds = |span: &Span| span.range.start < offset && offset <= span.range.end;
    let takes_text = |span: &Span| {
        holds(span) && span.style.picture.is_none() && !span.style.is_link && !span.style.is_code
    };
    let mut is_placed = false;
    let mut result = Vec::with_capacity(spans.len() + 2);
    let added = |style| Span {
        range: offset..offset + length,
        style,
    };
    for mut span in spans.drain(..) {
        if takes_text(&span) {
            span.range.end += length;
            is_placed = true;
        } else if span.range.start < offset && offset < span.range.end {
            result.push(Span {
                range: span.range.start..offset,
                style: span.style.clone(),
            });
            result.push(added(span.style.clone()));
            is_placed = true;
            span.range = offset + length..span.range.end + length;
        } else if span.range.start >= offset {
            if !is_placed {
                result.push(added(plain.clone()));
                is_placed = true;
            }
            span.range = span.range.start + length..span.range.end + length;
        }
        result.push(span);
    }
    if !is_placed {
        result.push(added(plain.clone()));
    }
    *spans = result;
}

/// The bullet, number or check box in front of a list item, or the label of a footnote.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Marker {
    pub text: SharedString,
    /// The level that the item's text starts at.
    pub level: usize,
    /// Where the item starts in the section, if it's a task that a click ticks.
    pub task: Option<usize>,
}

/// What the page shows around a block's text.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Surroundings {
    /// How many levels the block's text is indented.
    pub levels: usize,
    pub markers: Vec<Marker>,
    pub is_scene_break: bool,
    /// Faded mode shows a picture's source as text, and the picture below it.
    pub pictures: Vec<Picture>,
}

impl Surroundings {
    pub fn new(view: &View, block: usize, mode: ViewMode, pictures: &Pictures) -> Self {
        let blocks = view.blocks();
        let Some(current) = blocks.get(block) else {
            return Self::default();
        };
        let mut result = Self::default();
        if mode == ViewMode::Faded {
            let pictures = current
                .runs
                .iter()
                .filter_map(|run| picture(&run.kind, pictures));
            result.pictures = pictures.collect();
            return result;
        }
        result.is_scene_break = current.kind == BlockKind::SceneBreak;
        let before = blocks.iter().take(block).rev();
        let previous = before
            .skip_while(|block| block.kind == BlockKind::Blank)
            .map(|block| block.containers.as_slice())
            .next()
            .unwrap_or_default();
        for container in &current.containers {
            let marker: SharedString = match &container.kind {
                ContainerKind::Table => continue,
                ContainerKind::Quote => {
                    result.levels += 1;
                    continue;
                }
                ContainerKind::Item {
                    done: Some(true), ..
                } => "☑".into(),
                ContainerKind::Item {
                    done: Some(false), ..
                } => "☐".into(),
                ContainerKind::Item {
                    number: Some(number),
                    ..
                } => format!("{number}.").into(),
                ContainerKind::Item { .. } => "•".into(),
                ContainerKind::Footnote { label } => format!("{label}.").into(),
            };
            result.levels += 1;
            if !previous.contains(container) {
                let is_task = matches!(container.kind, ContainerKind::Item { done: Some(_), .. });
                result.markers.push(Marker {
                    text: marker,
                    level: result.levels,
                    task: is_task.then_some(container.source.start),
                });
            }
        }
        result
    }
}

fn picture(kind: &RunKind, pictures: &Pictures) -> Option<Picture> {
    let RunKind::Image {
        address,
        description,
    } = kind
    else {
        return None;
    };
    Some(Picture {
        image: pictures(address)?,
        description: description.clone().into(),
    })
}
