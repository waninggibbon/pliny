use std::ops::Range;

use crate::{
    Container, ContainerKind, ViewMode,
    arrangement::are_in_one_list,
    blocks::{can_join, has_marker, is_cell, starts_in},
    formatting::{Replacement, Section, Typed, smallest_edit, stop_at},
    inline::{Atom, AtomKind, Inline, InlineLink},
    markdown::{self, Block, BlockKind, Format, Formats, Shown, Span},
};

/// Some pasted text for one block.
pub(crate) struct Pasted {
    /// The markdown, with the symbols of the quotes and list items around it on each line.
    pub text: String,
    /// The same without those, and with line feeds. Only code and the like need it.
    source: Option<String>,
    ending: String,
    atoms: Vec<Atom>,
    links: Vec<InlineLink>,
    /// The symbols before each atom, and after the last.
    pub gaps: Vec<String>,
}

impl Pasted {
    fn plain(text: &str, ending: &str) -> Self {
        let atom =
            |character: char| Atom::new(AtomKind::Text, character.into(), Formats::default(), None);
        let atoms: Vec<Atom> = text.chars().map(atom).collect();
        Self {
            text: text.replace('\n', ending),
            source: Some(text.into()),
            ending: ending.into(),
            gaps: vec![String::new(); atoms.len() + 1],
            atoms,
            links: Vec::new(),
        }
    }

    /// A paragraph, or the text of a table cell. Its lines after the first start with `lead`.
    /// `definitions` is the markdown that its references are in.
    fn inline(
        paragraph: &str,
        is_in_table: bool,
        lead: &str,
        ending: &str,
        definitions: &str,
    ) -> Option<Self> {
        let is_space = |character: char| matches!(character, ' ' | '\t');
        let text = paragraph.trim_start_matches(is_space);
        let (before, text) = paragraph.split_at_checked(paragraph.len() - text.len())?;
        let (text, after) = text.split_at_checked(text.trim_end_matches(is_space).len())?;
        let definitions = if text.contains('[') { definitions } else { "" };
        let section = Section::new(if is_in_table {
            format!("| {text} |\n| - |\n\n{definitions}")
        } else {
            format!("{text}\n\n{definitions}")
        });
        let inline = section.inline(&(0..1))?;
        let (mut atoms, mut gaps) = (Vec::new(), Vec::new());
        let mut gap = String::new();
        let mut own_gaps = inline.gaps().into_iter();
        let mut own_gap = || section.text.get(own_gaps.next()?);
        let spaces = Self::plain(before, ending);
        gaps.extend(spaces.atoms.iter().map(|_| String::new()));
        atoms.extend(spaces.atoms);
        for atom in &inline.atoms {
            // The gaps of a cell have the pipes in them.
            gap.push_str(
                own_gap()?.trim_start_matches(|own| is_in_table && matches!(own, '|' | ' ')),
            );
            if atom.is_hidden {
                continue;
            }
            let text = match atom.kind {
                AtomKind::LineBreak => atom.text.replace('\n', &[ending, lead].concat()),
                _ => atom.text.clone(),
            };
            atoms.push(Atom {
                text,
                source: None,
                ..atom.clone()
            });
            gaps.push(std::mem::take(&mut gap));
        }
        gap.push_str(own_gap()?.trim_end_matches(|own| is_in_table && matches!(own, '|' | ' ')));
        gaps.push(gap);
        let spaces = Self::plain(after, ending);
        gaps.extend(spaces.atoms.iter().map(|_| String::new()));
        atoms.extend(spaces.atoms);
        Some(Self {
            text: paragraph.replace('\n', &[ending, lead].concat()),
            source: None,
            ending: ending.into(),
            atoms,
            links: inline.links,
            gaps,
        })
    }

    pub fn shown(&self) -> String {
        self.atoms.iter().map(|atom| atom.shown.as_str()).collect()
    }

    /// The text for some code or raw source, whose lines after the first start with `lead`.
    pub fn in_source(&self, lead: &str) -> String {
        let line_break = [self.ending.as_str(), lead].concat();
        let source = self.source.as_ref();
        source.map_or_else(|| self.text.clone(), |own| own.replace('\n', &line_break))
    }

    /// The atoms for some wanted text, which gets their links. What has no link of its own gets the
    /// one around it, and all of it gets the formats there.
    pub fn atoms(&self, wanted: &mut Inline, formats: Formats, link: Option<usize>) -> Vec<Atom> {
        let first_link = wanted.links.len();
        wanted.links.extend(self.links.iter().cloned());
        let literals = wanted.atoms.iter().filter_map(|atom| atom.literal);
        let first_literal = literals.max().map_or(0, |last| last + 1);
        let atoms = self.atoms.iter().map(|atom| Atom {
            formats: atom.formats.union(formats),
            link: atom.link.map(|own| first_link + own).or(link),
            literal: atom.literal.map(|own| first_literal + own),
            ..atom.clone()
        });
        atoms.collect()
    }
}

/// What a paste holds, without the blank lines around it.
struct Blocks {
    section: Section,
    /// The first and the last block, if they're paragraphs that can join other text.
    first: Option<Range<usize>>,
    last: Option<Range<usize>>,
}

impl Blocks {
    /// Markdown reads frontmatter only at the start of a draft.
    fn new(text: String, is_at_start: bool) -> Self {
        let mut section = Section::new(text);
        let first = section.blocks.first();
        if !is_at_start && first.is_some_and(|first| first.kind == BlockKind::Properties) {
            section = Section::new(["\n", &section.text].concat());
        }
        let last = section.blocks.len().saturating_sub(1);
        let fence = section.blocks.last().and_then(|last| section.fence(last));
        // Without a closing fence, the code would take in what's below.
        if fence.is_some_and(|fence| fence.close.is_none()) {
            let closed = section.with_fences(last..last + 1, true);
            let closed = closed.map(|(closed, _)| closed.text);
            section = closed.map_or(section, Section::new);
        }
        let own = |block: Option<&Block>| {
            let is_text =
                |block: &&Block| block.kind == BlockKind::Paragraph && block.containers.is_empty();
            block.filter(is_text).map(|block| block.source.clone())
        };
        let first = own(section.blocks.first());
        let last = own(section.blocks.last()).filter(|last| Some(last) != first.as_ref());
        Self {
            section,
            first,
            last,
        }
    }

    /// The same without the outermost quotes. Text that was in one doesn't join other text.
    fn without_quotes(self) -> Self {
        let is_quoted = |offset: usize| {
            let block = self.section.blocks.get(self.section.block_at(offset));
            let outer = block.and_then(|block| block.containers.first());
            outer.is_some_and(|outer| outer.kind == ContainerKind::Quote)
        };
        let text = &self.section.text;
        let mut lines: Vec<&str> = Vec::new();
        let mut start = 0;
        for line in text.split('\n') {
            let is_edge = start > 0 && is_quoted(start) != is_quoted(start - 1);
            let is_between_lines =
                !line.is_empty() && lines.last().is_some_and(|line| !line.is_empty());
            lines.extend((is_edge && is_between_lines).then_some(""));
            let marker = if is_quoted(start) {
                markdown::after_quotes(line, 1)
            } else {
                0
            };
            let own = line.get(marker..).unwrap_or("");
            lines.push(own.strip_prefix(' ').filter(|_| marker > 0).unwrap_or(own));
            start += line.len() + 1;
        }
        let own = Self::new(lines.join("\n"), false);
        Self {
            first: own.first.filter(|_| !is_quoted(0)),
            last: own.last.filter(|_| !is_quoted(text.len())),
            section: own.section,
        }
    }

    fn text(&self, range: Range<usize>) -> &str {
        self.section.text.get(range).unwrap_or("")
    }

    /// The items at the start, each without its marker and the indentation that goes with it, and
    /// what comes after them.
    fn items(&self) -> (Vec<Item>, &str) {
        let blocks = self.section.blocks.iter();
        let mut blocks = blocks.filter(|block| block.kind != BlockKind::Blank);
        let mut starts: Vec<(&Container, usize)> = Vec::new();
        let rest = blocks.find(|block| {
            let Some(item) = block.containers.first().filter(|own| is_item(own)) else {
                return true;
            };
            let previous = starts.last().map(|(previous, _)| *previous);
            if previous == Some(item) {
                return false;
            }
            let outer = std::slice::from_ref::<Container>;
            if previous.is_some_and(|above| !are_in_one_list(outer(above), outer(item))) {
                return true;
            }
            starts.push((item, block.source.start));
            false
        });
        let text = &self.section.text;
        let end = rest.map_or(text.len(), |rest| rest.source.start);
        let ends = starts.iter().skip(1).map(|(_, start)| *start).chain([end]);
        let items = starts.iter().zip(ends);
        let items = items.map(|((item, _), end)| {
            let start = item.source.start;
            let width = markdown::item_marker_width(text, start);
            let place = markdown::column(text, start) + width;
            let lines = self.text(start..end).trim_end_matches('\n').split('\n');
            let lines = lines.enumerate().map(|(index, line)| {
                if index > 0 {
                    return without_columns(line, place);
                }
                let marker = markdown::skip_item_marker(line, 0, &without_box(item));
                let content = line.get(marker..).unwrap_or("");
                without_columns(content, width.saturating_sub(marker))
            });
            Item {
                container: (*item).clone(),
                lines: lines.collect(),
            }
        });
        (items.collect(), self.text(end..text.len()))
    }
}

struct Item {
    container: Container,
    lines: Vec<String>,
}

/// A list item without its check box, which counts as its text.
fn without_box(item: &Container) -> ContainerKind {
    match item.kind {
        ContainerKind::Item { number, .. } => ContainerKind::Item { number, done: None },
        _ => item.kind.clone(),
    }
}

fn is_item(container: &Container) -> bool {
    matches!(container.kind, ContainerKind::Item { .. })
}

/// A line with so many columns less indentation, or all of it if that's less.
fn without_columns(line: &str, columns: usize) -> String {
    let text = markdown::skip_spaces(line, 0);
    let spaces = line.char_indices().map(|(place, _)| place);
    let mut places = spaces
        .chain([line.len()])
        .take_while(|place| *place <= text);
    let start = places.find(|place| columns <= markdown::column(line, *place));
    let start = start.unwrap_or(text);
    let left = markdown::column(line, start).saturating_sub(columns);
    [&" ".repeat(left), line.get(start..).unwrap_or("")].concat()
}

/// The text without the blank lines around it and the indentation that all its lines share. One
/// line keeps the spaces at its ends, unless there are enough to make code of it.
fn trimmed(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let is_filled = |line: &&str| !markdown::is_blank(line);
    let first = lines.iter().position(is_filled).unwrap_or(0);
    let last = lines.iter().rposition(is_filled).unwrap_or(0);
    let lines = lines.get(first..=last).unwrap_or(&[]);
    if let [line] = lines {
        let start = markdown::skip_spaces(line, 0);
        let is_code = markdown::column(line, start) > 3;
        return without_columns(line, if is_code { usize::MAX } else { 0 });
    }
    let indentation = |line: &str| line.get(..markdown::skip_spaces(line, 0)).map(String::from);
    let mut filled = lines.iter().copied().filter(is_filled);
    let shared = filled.next().and_then(indentation).unwrap_or_default();
    let shared = filled.fold(shared, |shared, line| {
        let pairs = shared.chars().zip(line.chars());
        let same = pairs.take_while(|(own, other)| own == other);
        same.map(|(own, _)| own).collect()
    });
    let lines = lines.iter();
    let lines = lines.map(|line| line.strip_prefix(shared.as_str()).unwrap_or(""));
    lines.collect::<Vec<_>>().join("\n")
}

/// The text without the blank lines around it, if it's only a paragraph. Symbols that start a block
/// are text if there's nothing else.
fn as_paragraph(text: &str) -> Option<String> {
    let own = Section::new(trimmed(text));
    if is_only_symbols(&own) {
        return Some(own.text);
    }
    let is_text = |own: &Block| own.kind == BlockKind::Paragraph && own.containers.is_empty();
    let is_one = own.blocks.len() == 1 && own.blocks.iter().all(is_text);
    is_one.then_some(own.text)
}

/// Whether some markdown is an empty heading, quote or list item.
fn is_only_symbols(section: &Section) -> bool {
    let is_empty = |block: &Block| {
        let content = section.text.get(block.content.clone());
        can_join(block) && content.is_some_and(markdown::is_blank)
    };
    !section.text.contains('\n') && section.blocks.iter().all(is_empty)
}

/// Lines with the symbols of what they go in before each one after the first.
fn with_lead(text: &str, lead: &str, ending: &str) -> String {
    let lines = text.split('\n').enumerate().map(|(index, line)| {
        if index == 0 {
            line.into()
        } else if markdown::is_blank(line) {
            [lead.trim_end(), line].concat()
        } else {
            [lead, line].concat()
        }
    });
    lines.collect::<Vec<_>>().join(ending)
}

/// The text of all lines that have any, on one line. With `is_markdown`, a backslash that ends a
/// line isn't text.
fn one_line(text: &str, is_markdown: bool) -> String {
    if !text.contains('\n') {
        return text.into();
    }
    let lines: Vec<&str> = text
        .split('\n')
        .filter(|line| !markdown::is_blank(line))
        .collect();
    let last = lines.len().saturating_sub(1);
    let lines = lines.into_iter().enumerate().map(|(index, line)| {
        let backslashes = line.len() - line.trim_end_matches('\\').len();
        let is_break = is_markdown && index < last && backslashes % 2 == 1;
        let line = line.strip_suffix('\\').filter(|_| is_break).unwrap_or(line);
        line.trim_matches([' ', '\t'])
    });
    lines.collect::<Vec<_>>().join(" ")
}

/// Text with a backslash before each pipe, which would end a table cell.
fn with_escaped_pipes(text: &str) -> String {
    let mut escaped = String::new();
    let mut is_escaped = false;
    for character in text.chars() {
        if character == '|' && !is_escaped {
            escaped.push('\\');
        }
        is_escaped = character == '\\' && !is_escaped;
        escaped.push(character);
    }
    escaped
}

/// The kind of a block, and the containers it's in with whether they're from the paste.
type Shape = (BlockKind, Vec<(bool, Container)>);

/// The shapes of the blocks that aren't blank lines.
fn shapes(blocks: &[Block], is_pasted: bool) -> impl Iterator<Item = Shape> {
    let filled = blocks.iter().filter(|block| block.kind != BlockKind::Blank);
    filled.map(move |block| {
        let containers = block.containers.iter();
        let containers = containers.map(|own| (is_pasted, own.clone()));
        (block.kind.clone(), containers.collect())
    })
}

/// What each block is and is in, and which list items and footnotes start with it. Markdown counts
/// the numbers of items itself.
fn outline(shapes: &[Shape]) -> Vec<(BlockKind, Vec<(ContainerKind, bool)>)> {
    let mut above: &[(bool, Container)] = &[];
    let blocks = shapes.iter().map(|(kind, containers)| {
        let own = containers.iter().map(|own| {
            let starts = has_marker(&own.1) && !above.contains(own);
            let kind = match own.1.kind {
                ContainerKind::Item { number, done } => ContainerKind::Item {
                    number: number.map(|_| 0),
                    done,
                },
                _ => own.1.kind.clone(),
            };
            (kind, starts)
        });
        let own = own.collect();
        above = containers;
        (kind.clone(), own)
    });
    blocks.collect()
}

/// What some text has before and after a place. Spaces don't count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Before,
    Between,
    After,
    /// There is no text.
    Alone,
}

/// Where new blocks go.
struct Spot {
    /// What they take the place of, and the blocks that go with that.
    range: Range<usize>,
    gone: Range<usize>,
    containers: Vec<Container>,
    side: Side,
}

/// A section with some of a paste in it, and where that ends.
struct Placed {
    section: Section,
    cursor: usize,
    formats: Option<Formats>,
}

impl Placed {
    fn with(&self, typed: Typed<'_>, mode: ViewMode) -> Self {
        let place = self.cursor..self.cursor;
        let typed = self.section.replace(place, typed, mode, self.formats);
        Self {
            section: self.section.with_edits(&typed.edits),
            cursor: typed.cursor,
            formats: typed.formats,
        }
    }
}

impl Section {
    /// Puts pasted markdown in place of a range. What it's made of is what markdown would read it
    /// as on its own, and `docs/architecture.md` says how that joins the blocks around it.
    ///
    /// Returns `None` if that can't be written.
    pub fn paste(
        &self,
        range: Range<usize>,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let text = &text.replace("\r\n", "\n").replace('\r', "\n");
        let is_blank = markdown::is_blank(text);
        let is_formatted = formats.is_some_and(|formats| formats != Formats::default());
        let is_formatted_paragraph = is_formatted && as_paragraph(text).is_some();
        if self.text.is_empty() && !is_blank && !is_formatted_paragraph {
            // A whole post stays as it is, but text that was copied with its indentation isn't code.
            let is_indented = text
                .lines()
                .all(|line| line.starts_with([' ', '\t']) || markdown::is_blank(line));
            let text = if is_indented { &trimmed(text) } else { text };
            let after = Self::new(text.replace('\n', ending));
            let end = after.text.trim_end_matches(['\r', '\n']).len();
            return Some(self.with_section(&Placed {
                cursor: after.end_of_text(end, mode),
                section: after,
                formats: None,
            }));
        }
        let place = match mode {
            ViewMode::Hidden if !self.is_everything(&range) => {
                self.on_screen(range.start)..self.on_screen(range.end)
            }
            _ => range.clone(),
        };
        if self.blocks_in(&place).len() == 1 && !self.is_selected_beyond {
            let pasted = self.paste_in_block(&place, text, ending, mode, formats);
            if pasted.is_some() {
                return pasted;
            }
        }
        if range.is_empty() && !self.is_selected_beyond {
            let placed = if is_blank {
                None
            } else {
                let block = self.blocks.get(self.block_at(place.start));
                let block = block.filter(|block| mode == ViewMode::Hidden && can_join(block));
                let start = block.map_or(0, |block| block.content.start);
                let placed = self.paste_blocks(place.start.max(start), text, ending, mode, formats);
                // Some symbols can need a backslash, which only hidden mode adds.
                let hidden = || {
                    let place = self.on_screen(place.start);
                    self.paste_blocks(place, text, ending, ViewMode::Hidden, formats)
                };
                Some(placed.or_else(hidden)?)
            };
            return Some(placed.map_or(
                Replacement {
                    edits: Vec::new(),
                    cursor: range.start,
                    substitution: None,
                    formats,
                },
                |placed| self.with_section(&placed),
            ));
        }
        if let Some(paragraph) = as_paragraph(text) {
            // The quote or list item around the selection can go with it.
            let letter = self.replace(range.clone(), Typed::Text("x"), mode, None);
            let typed = self.with_edits(&letter.edits);
            let block = typed
                .blocks
                .get(typed.block_at(letter.cursor.checked_sub(1)?))?;
            let pasted = if is_cell(block) {
                let line = with_escaped_pipes(&one_line(&paragraph, true));
                Some(Pasted::inline(&line, true, "", ending, &self.text)?)
            } else if can_join(block) {
                Some(typed.pasted_text(block, &paragraph, ending)?)
            } else if !paragraph.contains('\n') {
                Some(Pasted::plain(&paragraph, ending))
            } else {
                None
            };
            if let Some(pasted) = pasted {
                return Some(self.replace(range, Typed::Pasted(&pasted), mode, formats));
            }
        }
        let deletion = self.replace(range.clone(), Typed::Nothing, mode, formats);
        if deletion.edits.is_empty() && self.shows_text(&range, mode) {
            return None;
        }
        let mut left = self.with_edits(&deletion.edits);
        left.line = self.line_after(range.start, &deletion, false);
        let mut cursor = deletion.cursor;
        let below = left.blocks.get(left.block_at(cursor))?;
        if !is_blank && !below.holds_formatting() || is_cell(below) {
            // The selection can end where some code or a table starts, and then a letter typed over it
            // goes above that.
            let typed = self.replace(range, Typed::Text("x"), mode, None);
            let start = typed.cursor.checked_sub(1)?;
            let held = self.with_edits(&typed.edits);
            if can_join(held.blocks.get(held.block_at(start))?) {
                left = held.with_edits(&vec![(start..typed.cursor, String::new())]);
                cursor = start;
            }
        }
        if markdown::is_blank(&left.text) {
            left = Self::new(String::new());
        }
        let cursor = cursor.min(left.text.len());
        let pasted = if is_blank && text.contains('\n') {
            left.end_line(cursor, ending, mode, deletion.formats, false)
        } else {
            left.paste(cursor..cursor, text, ending, mode, deletion.formats)?
        };
        Some(self.with_section(&Placed {
            section: left.with_edits(&pasted.edits),
            cursor: pasted.cursor,
            formats: pasted.formats,
        }))
    }

    /// The edit that leaves some other text.
    fn with_section(&self, placed: &Placed) -> Replacement {
        Replacement {
            edits: vec![smallest_edit(0, &self.text, &placed.section.text)],
            cursor: placed.cursor,
            substitution: None,
            formats: placed.formats,
        }
    }

    /// Pastes in one block, if that can hold all of it.
    fn paste_in_block(
        &self,
        range: &Range<usize>,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        let index = self.block_at(range.start);
        let block = self.blocks.get(index)?;
        let paste = |pasted: &Pasted, mode| {
            self.replace(range.clone(), Typed::Pasted(pasted), mode, formats)
        };
        if is_cell(block) || block.kind == BlockKind::TableRule && range.is_empty() {
            let text = with_escaped_pipes(&one_line(text, true));
            let pasted = Pasted::inline(&text, true, "", ending, &self.text)?;
            let replacement = paste(&pasted, mode);
            let after = self.with_edits(&replacement.edits);
            let outline = |section: &Self| {
                let shapes: Vec<Shape> = shapes(&section.blocks, false).collect();
                outline(&shapes)
            };
            // Where a row has no pipe first, symbols could start another block.
            let is_same = !is_cell(block) || outline(&after) == outline(self);
            return Some(if is_same {
                replacement
            } else {
                paste(&pasted, ViewMode::Hidden)
            });
        }
        if !block.holds_formatting()
            && !matches!(block.kind, BlockKind::SceneBreak | BlockKind::TableRule)
        {
            let fence = self.fence(block);
            let is_before = range.end < block.content.start && fence.is_some();
            let is_above = fence.is_some_and(|fence| range.end <= fence.start);
            if is_above || range.is_empty() && self.is_after_fence(range.start) {
                return None;
            }
            let pasted = Pasted::plain(text, ending);
            if mode == ViewMode::Hidden {
                return Some(paste(&pasted, mode));
            }
            // The opening fence can have one line of text after it.
            let is_info = is_before && !text.contains('\n');
            let range = if is_info {
                range.clone()
            } else {
                self.on_screen(range.start)..self.on_screen(range.end)
            };
            let replacement = self.replace_source(range, Typed::Pasted(&pasted));
            return Some(self.with_longer_fence(index, replacement));
        }
        if markdown::is_blank(text) {
            let is_spaces = !text.is_empty() && !text.contains('\n');
            return is_spaces.then(|| paste(&Pasted::plain(text, ending), mode));
        }
        let paragraph = as_paragraph(text);
        let is_line = paragraph.as_ref().is_some_and(|own| !own.contains('\n'));
        if self.is_in_code(range, formats, mode, is_line) {
            let text = one_line(&trimmed(text), false);
            // The symbols around the code may have to change.
            let mode = if text.contains('`') {
                ViewMode::Hidden
            } else {
                mode
            };
            return Some(paste(&Pasted::plain(&text, ending), mode));
        }
        let paragraph = paragraph.filter(|_| can_join(block) && range.is_empty())?;
        let pasted = self.pasted_text(block, &paragraph, ending)?;
        let stop = stop_at(&self.inline(&(index..index + 1))?, range.start, mode)?;
        let splits_link = stop.link.is_some() && !pasted.links.is_empty();
        let mode = self.mode_for(block, mode);
        Some(paste(
            &pasted,
            if splits_link { ViewMode::Hidden } else { mode },
        ))
    }

    /// Whether what goes in a place is text of the inline code there. At the edges of the code that's
    /// so only if `is_typed`.
    fn is_in_code(
        &self,
        range: &Range<usize>,
        formats: Option<Formats>,
        mode: ViewMode,
        is_typed: bool,
    ) -> bool {
        let around = self.formats_replaced(range).filter(|_| !range.is_empty());
        let around = around.or(formats);
        let around = around.unwrap_or_else(|| self.formats_at(range.start, mode));
        let index = self.block_at(range.end);
        let is_inside = self.inline(&(index..index + 1)).is_some_and(|inline| {
            let is_code = |index: Option<usize>| {
                let atom = index.and_then(|index| inline.atoms.get(index));
                atom.is_some_and(Atom::is_code)
            };
            is_code(inline.index_at(range.start).checked_sub(1))
                && is_code(Some(inline.index_at(range.end)))
        });
        around.contains(Format::Code) && (is_typed || is_inside)
    }

    /// A line without text has no source that typing in faded mode should leave alone, and only the
    /// other mode knows what the text there is part of.
    fn mode_for(&self, block: &Block, mode: ViewMode) -> ViewMode {
        let content = self.text.get(block.content.clone());
        if content.is_some_and(markdown::is_blank) {
            ViewMode::Hidden
        } else {
            mode
        }
    }

    /// A pasted paragraph that joins the text of a block.
    fn pasted_text(&self, block: &Block, text: &str, ending: &str) -> Option<Pasted> {
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let line = is_heading.then(|| one_line(text, true));
        let lead = self.indentation(&block.containers);
        let text = line.as_deref().unwrap_or(text);
        if is_only_symbols(&Self::new(text.into())) {
            return Some(Pasted::plain(text, ending));
        }
        Pasted::inline(text, false, &lead, ending, &self.text)
    }

    fn side_of(&self, offset: usize, mode: ViewMode) -> Option<Side> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        if !can_join(block) {
            let start = self
                .fence(block)
                .map_or(block.source.start, |fence| fence.start);
            let is_before = mode == ViewMode::Faded && offset <= start;
            return Some(if is_before { Side::Before } else { Side::After });
        }
        let inline = self.inline(&(index..index + 1))?;
        let (before, after) = inline.atoms.split_at_checked(inline.index_at(offset))?;
        let is_text = |atom: &Atom| !markdown::is_blank(&atom.shown);
        Some(
            match (before.iter().any(is_text), after.iter().any(is_text)) {
                (true, true) => Side::Between,
                (true, false) => Side::After,
                (false, true) => Side::Before,
                (false, false) => Side::Alone,
            },
        )
    }

    /// Pastes blocks at a place that isn't in some code or a table.
    fn paste_blocks(
        &self,
        offset: usize,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Placed> {
        let text = trimmed(text);
        // The references in the first and last paragraph can have their definitions in between.
        let has_references = text.contains('[') && text.contains("]:");
        let below = if has_references {
            [ending, ending, &text.replace('\n', ending)].concat()
        } else {
            String::new()
        };
        let mut section = Self::new([self.text.as_str(), &below].concat());
        section.line = self.line;
        let placed = section.place_blocks(offset, &text, ending, mode, formats);
        // Code that has only indentation could end up in a list above it.
        let placed = placed.or_else(|| {
            let (section, offset) = section.with_fences_beside(offset)?;
            section.place_blocks(offset, &text, ending, mode, formats)
        })?;
        let own = placed.section.text.strip_suffix(&below)?;
        Some(Placed {
            section: Self::new(own.into()),
            ..placed
        })
    }

    /// The section with fences around the code beside a place that has only indentation, and where
    /// the place is then.
    fn with_fences_beside(&self, offset: usize) -> Option<(Self, usize)> {
        let index = self.block_at(offset);
        let last = self.next_shown(index + 1) + 1;
        let beside = index.saturating_sub(1)..last.min(self.blocks.len());
        let (section, place) = self.with_fences(beside, false)?;
        let offset = place(offset);
        Some((section, offset))
    }

    fn place_blocks(
        &self,
        offset: usize,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Placed> {
        let offset = self.outside_symbol(offset, mode);
        let block = self.blocks.get(self.block_at(offset))?;
        let is_text = can_join(block);
        let is_before = |own: &Container| has_marker(own) && offset <= own.source.start;
        let is_above_marker = is_text && block.containers.iter().any(is_before);
        let offset = if is_text && !is_above_marker {
            offset.max(block.content.start)
        } else {
            offset
        };
        // The indentation of a line doesn't show, and goes with the line.
        let line_start = self.after_lead(offset, &block.containers);
        let offset = if is_text && line_start < offset && self.is_blank_between(line_start..offset)
        {
            line_start
        } else {
            offset
        };
        let side = self.side_of(offset, mode)?;
        let is_at_start = block.source.start == 0 && matches!(side, Side::Before | Side::Alone);
        let mut paste = Blocks::new(text.into(), is_at_start);
        let innermost = block.containers.last().filter(|_| is_text);
        let first = paste.section.blocks.first()?;
        if innermost.is_some_and(is_item) && first.containers.first().is_some_and(is_item) {
            let items = self.paste_items(offset, side, &paste, ending, mode, formats);
            let items = items.or_else(|| {
                let (section, offset) = self.with_fences_beside(offset)?;
                section.paste_items(offset, side, &paste, ending, mode, formats)
            });
            // Some symbols can need a backslash, which only hidden mode adds.
            let hidden = ViewMode::Hidden;
            let items =
                items.or_else(|| self.paste_items(offset, side, &paste, ending, hidden, formats));
            if items.is_some() {
                return items;
            }
        }
        if innermost.is_some_and(|innermost| innermost.kind == ContainerKind::Quote) {
            paste = paste.without_quotes();
        }
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let end = paste.section.text.len();
        if !is_text
            || is_above_marker && side == Side::Before
            || side == Side::Before && paste.first.is_none() && is_heading
        {
            let spot = self.spot_beside(offset, side)?;
            return self.with_blocks(&spot, paste.text(0..end), ending, mode);
        }

        let mode_here = self.mode_for(block, mode);
        let around = formats.unwrap_or_else(|| self.formats_at(offset, mode_here));
        // Only one line can be in the code there.
        let around = around.without(Format::Code);
        let formats =
            (formats.is_some() || around != self.formats_at(offset, mode_here)).then_some(around);
        let joined = |range: &Option<Range<usize>>, block: &Block| -> Option<Option<Pasted>> {
            let Some(range) = range.clone() else {
                return Some(None);
            };
            let text = paste.text(range);
            self.pasted_text(block, text.trim_end_matches([' ', '\t']), ending)
                .map(Some)
        };
        let paragraph = Block {
            kind: BlockKind::Paragraph,
            ..block.clone()
        };
        let first = joined(&paste.first, block)?;
        let last = joined(&paste.last, &paragraph)?;
        let after_first = paste.first.as_ref().map_or(0, |first| first.end);
        let before_last = paste.last.as_ref().map_or(end, |last| last.start);

        if side == Side::Between || side == Side::Before && first.is_some() {
            let parts = [first.as_ref(), last.as_ref()];
            let (split, place) = self.split(offset, parts, ending, mode, around)?;
            let blocks = paste.text(after_first..before_last).trim_matches('\n');
            if blocks.is_empty() {
                return Some(split);
            }
            let below = split.section.block_at(place);
            // In faded mode, what's left of the second paragraph can be in other containers.
            let above = split.section.blocks.get(..below)?.iter();
            let above = above.rev().find(|above| above.kind != BlockKind::Blank)?;
            let spot = Spot {
                range: place..place,
                gone: below..below,
                containers: above.containers.get(..block.containers.len())?.to_vec(),
                side: Side::Before,
            };
            let mut placed = split.section.with_blocks(&spot, blocks, ending, mode)?;
            if last.is_some() {
                let added = placed
                    .section
                    .text
                    .len()
                    .checked_sub(split.section.text.len())?;
                placed.cursor = split.cursor + added;
                placed.formats = split.formats;
            }
            return Some(placed);
        }
        // Blocks don't go on in a paragraph, so the line that the cursor is on is a blank one.
        let mut placed = Placed {
            section: Self::new(self.text.clone()),
            cursor: offset,
            formats,
        };
        if side == Side::Before {
            if let Some(last) = &last {
                placed = placed.with(Typed::Pasted(last), mode_here);
            }
            let blocks = paste.text(0..before_last).trim_matches('\n');
            let start = placed.section.blocks.get(placed.section.block_at(offset))?;
            // Only text can come right after the check box of a task, so other blocks go above that.
            let mut spots = [offset, start.source.start].into_iter();
            let with_blocks = spots.find_map(|place| {
                let spot = placed.section.spot_beside(place, Side::Before)?;
                let section = &placed.section;
                section.with_blocks(&spot, blocks, ending, mode)
            })?;
            if last.is_none() {
                return Some(with_blocks);
            }
            let added = with_blocks.section.text.len();
            let added = added.checked_sub(placed.section.text.len())?;
            return Some(Placed {
                cursor: placed.cursor + added,
                formats: placed.formats,
                ..with_blocks
            });
        }
        let mut side = side;
        if let Some(first) = &first {
            placed = placed.with(Typed::Pasted(first), mode_here);
            side = Side::After;
        } else if side == Side::Alone {
            placed.formats = None;
            let letter = placed.with(Typed::Text("x"), mode_here);
            let sides = [letter.cursor.checked_sub(1)?, letter.cursor]
                .map(|place| letter.section.side_of(place, mode_here));
            // A letter can join text that a blank line seems to be apart from.
            if sides == [Some(Side::Before), Some(Side::After)] {
                placed = letter;
            } else {
                side = Side::After;
            }
        }
        let mut spot = placed.section.spot_beside(placed.cursor, side)?;
        let blocks = paste.text(after_first..end).trim_matches('\n');
        let section = &placed.section;
        section
            .with_blocks(&spot, blocks, ending, mode)
            .or_else(|| {
                // A scene break right after a dash would be one with that, so it can't start an item.
                let item = spot
                    .containers
                    .pop_if(|own| side == Side::Alone && is_item(own))?;
                spot.range.start = item.source.start;
                section.with_blocks(&spot, blocks, ending, mode)
            })
    }

    /// The end of the symbols that a place is inside, which hidden mode has no place in.
    fn outside_symbol(&self, offset: usize, mode: ViewMode) -> usize {
        let block = self.blocks.get(self.block_at(offset));
        let spans = block.filter(|block| can_join(block) && mode == ViewMode::Faded);
        let spans = spans.map_or(&[][..], |block| &block.spans);
        let is_around = |span: &&Span| {
            span.shown != Shown::Text && span.source.start < offset && offset < span.source.end
        };
        let around = spans.iter().find(is_around);
        around.map_or(offset, |around| around.source.end)
    }

    /// Where blocks go that are above, below or in place of the one at `offset`. In faded mode the
    /// place can be before the markers of list items, and blocks above are too.
    fn spot_beside(&self, offset: usize, side: Side) -> Option<Spot> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let start = block.source.start + self.prefix_length(block);
        // The spaces after a marker say how far what's below has to be indented.
        let is_fenced = self.fence(block).is_some();
        let start = if side == Side::Before && (is_fenced || can_join(block)) {
            markdown::skip_spaces(&self.text, start)
        } else {
            start
        };
        let mut containers = block.containers.clone();
        if side == Side::After {
            return Some(Spot {
                range: block.source.end..block.source.end,
                gone: index + 1..index + 1,
                containers,
                side,
            });
        }
        if side == Side::Alone {
            let start = match containers.last_mut() {
                Some(item) if is_item(item) && starts_in(item, block) => {
                    item.kind = without_box(item);
                    markdown::skip_item_marker(&self.text, item.source.start, &item.kind)
                }
                _ => start,
            };
            return Some(Spot {
                range: start..block.source.end,
                gone: index..index + 1,
                containers,
                side,
            });
        }
        let is_below = |own: &Container| {
            has_marker(own) && starts_in(own, block) && offset <= own.source.start
        };
        let outer = containers.iter().position(is_below);
        let outer = outer.filter(|_| offset < start);
        let place = outer.and_then(|outer| containers.get(outer));
        let place = place.map_or(start, |item| item.source.start);
        containers.truncate(outer.unwrap_or(containers.len()));
        let line_start = self.after_lead(place, &containers);
        let place = if self.is_blank_between(line_start..place) {
            line_start
        } else {
            place
        };
        Some(Spot {
            range: place..place,
            gone: index..index,
            containers,
            side,
        })
    }

    /// The place in a line after the symbols and indentation of what it's in, without more spaces.
    fn after_lead(&self, offset: usize, containers: &[Container]) -> usize {
        let start = markdown::line_start(&self.text, offset);
        let lead = self.indentation(containers);
        let line = self.text.get(start..).unwrap_or("");
        if line.starts_with(&lead) {
            start + lead.len()
        } else {
            markdown::skip_line_prefix(&self.text, start, containers)
        }
    }

    fn is_blank_between(&self, range: Range<usize>) -> bool {
        self.text.get(range).is_some_and(markdown::is_blank)
    }

    /// Puts blocks at a place, with blank lines around them. Returns `None` if markdown reads them
    /// as others there, or reads the ones around them as others.
    fn with_blocks(&self, spot: &Spot, text: &str, ending: &str, mode: ViewMode) -> Option<Placed> {
        let blank = self.blank_line(&spot.containers);
        let lead = self.indentation(&spot.containers);
        let apart = [ending, &blank, ending, &lead].concat();
        let is_filled = |index: Option<usize>| {
            let block = index.and_then(|index| self.blocks.get(index));
            block.is_some_and(|block| block.kind != BlockKind::Blank)
        };
        let mut containers = spot.containers.iter();
        let is_first =
            containers.any(|own| has_marker(own) && self.starts_item(spot.gone.start, own));
        let mut range = spot.range.clone();
        let before = if spot.side == Side::After {
            apart.clone()
        } else if is_filled(spot.gone.start.checked_sub(1)) && !is_first {
            range.start = markdown::line_start(&self.text, range.start);
            [&blank, ending, &lead].concat()
        } else {
            String::new()
        };
        let after = match spot.side {
            Side::Before | Side::Between => apart,
            _ if is_filled(Some(spot.gone.end)) => [ending, &blank].concat(),
            _ => String::new(),
        };
        let containers = spot.containers.iter().map(|own| (false, own.clone()));
        let containers: Vec<_> = containers.collect();
        let own = Blocks::new(text.into(), spot.range.start == 0).section;
        // Indented code can't be right below a list, which would take it in.
        let fenced = own.with_fences(0..own.blocks.len(), false);
        let fenced = fenced.map(|(fenced, _)| fenced);
        let below = match spot.side {
            Side::Before => range.end,
            _ => self.start_of_next(spot.gone.end),
        };
        let [end, end_below] = self.ends_above(range.end, below)?;
        // A list has to be as far from the margin as one that's right below it, or that nests in it.
        let next = markdown::skip_spaces(&self.text, self.start_of_next(spot.gone.end));
        let indentation = markdown::column(&self.text, next);
        let indentation = indentation.saturating_sub(markdown::column(&lead, lead.len()));
        let indentation = if indentation > 3 { 0 } else { indentation };
        let ways = [Some(own), fenced].into_iter().flatten();
        let mut ways = ways.flat_map(|own| {
            let ends = [(0, end), (indentation, end), (0, end_below)].into_iter();
            ends.map(move |(indentation, end)| (own.text.clone(), indentation, end))
        });
        ways.find_map(|(own, indentation, (end, between))| {
            let own = Blocks::new(own, spot.range.start == 0).section;
            let pasted = shapes(&own.blocks, true).map(|(kind, own)| {
                let containers = containers.iter().cloned();
                (kind, containers.chain(own).collect())
            });
            let above = shapes(self.blocks.get(..spot.gone.start)?, false);
            let below = shapes(self.blocks.get(spot.gone.end..)?, false).map(|(kind, own)| {
                let own = own.into_iter().map(|own| {
                    let mut new = containers.iter();
                    let new = new.find(|(_, new)| new.source == own.1.source);
                    new.cloned().unwrap_or(own)
                });
                (kind, own.collect())
            });
            let wanted: Vec<Shape> = above.chain(pasted).chain(below).collect();
            let indentation = " ".repeat(indentation);
            let lead = [lead.as_str(), &indentation].concat();
            let text = with_lead(own.text.trim_matches('\n'), &lead, ending);
            let text = [indentation, text].concat();
            let cursor = range.start + before.len() + text.len();
            let text = [&before, &text, &after, between].concat();
            self.placed(range.start..end, text, cursor, &wanted, mode)
        })
    }

    fn start_of_next(&self, index: usize) -> usize {
        let next = self.blocks.get(self.next_shown(index));
        next.map_or(self.text.len(), |next| next.source.start)
    }

    /// Where a range can end that's above some block, and what's then left out between them. The
    /// indentation of the block can put it in a list that's pasted above it, so it goes if it has to.
    fn ends_above(&self, end: usize, below: usize) -> Option<[(usize, &str); 2]> {
        let between = self.text.get(end..below)?;
        let below = markdown::skip_spaces(&self.text, below);
        Some([(end, ""), (below, between)])
    }

    /// The section with some text in place of a range, if its blocks are the wanted ones.
    fn placed(
        &self,
        range: Range<usize>,
        text: String,
        cursor: usize,
        wanted: &[Shape],
        mode: ViewMode,
    ) -> Option<Placed> {
        let section = self.with_edits(&vec![(range, text)]);
        let blocks: Vec<Shape> = shapes(&section.blocks, false).collect();
        (outline(&blocks) == outline(wanted)).then(|| Placed {
            cursor: section.end_of_text(cursor, mode),
            section,
            formats: None,
        })
    }

    /// The end of the last character that hidden mode shows before the end of some markdown.
    fn end_of_text(&self, offset: usize, mode: ViewMode) -> usize {
        let index = self.block_at(offset);
        let is_line = self
            .blocks
            .get(index)
            .is_none_or(|block| !block.holds_formatting());
        if mode == ViewMode::Faded || is_line {
            return match mode {
                ViewMode::Hidden => self.on_screen(offset),
                ViewMode::Faded => offset,
            };
        }
        let inline = self.inline(&(index..index + 1));
        let last = inline.and_then(|inline| {
            let atoms = inline.atoms.get(..inline.index_at(offset))?;
            let last = atoms.iter().rfind(|atom| !atom.is_hidden)?;
            Some(last.source.as_ref()?.end)
        });
        last.unwrap_or(offset)
    }

    /// Makes two paragraphs of some text, with what's pasted at the end of the first and at the start
    /// of the second. Also returns where the second starts.
    fn split(
        &self,
        offset: usize,
        [first, last]: [Option<&Pasted>; 2],
        ending: &str,
        mode: ViewMode,
        formats: Formats,
    ) -> Option<(Placed, usize)> {
        if mode == ViewMode::Faded {
            return self.split_in_source(offset, [first, last], ending, formats);
        }
        let plan = |section: &Self, range: &Range<usize>| {
            section.plan_to_split(range.start, [first, last], formats, ending)
        };
        let split = self.write_plan(plan, &(offset..offset), Typed::Nothing, formats)?;
        let section = self.with_edits(&split.edits);
        let below = section.blocks.get(section.block_at(split.cursor))?;
        let place = section.after_lead(below.source.start, &below.containers);
        let placed = Placed {
            cursor: split.cursor,
            formats: Some(formats),
            section,
        };
        Some((placed, place))
    }

    /// The same in faded mode, which leaves the rest of the source as it is.
    fn split_in_source(
        &self,
        offset: usize,
        [first, last]: [Option<&Pasted>; 2],
        ending: &str,
        formats: Formats,
    ) -> Option<(Placed, usize)> {
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let containers = &block.containers;
        let mut placed = Placed {
            section: Self::new(self.text.clone()),
            cursor: offset,
            formats: Some(formats),
        };
        if let Some(first) = first {
            placed = placed.with(Typed::Pasted(first), ViewMode::Faded);
        }
        let Placed {
            section, cursor, ..
        } = placed;
        let outside = section.outside_symbols(cursor);
        let is_kept = if outside < cursor { first } else { last };
        let place = if is_kept.is_some() { cursor } else { outside };
        let (close, open) = section.split_symbols(place);
        let mut range = place..place;
        let line_start = markdown::line_start(&section.text, place);
        let line_end = markdown::line_end(&section.text, place);
        let is_blank = |range| section.text.get(range).is_some_and(markdown::is_blank);
        let text_start = markdown::skip_line_prefix(&section.text, line_start, containers);
        if first.is_none() && is_blank(text_start.min(place)..place) {
            let above = section.text.get(..line_start)?;
            range.start = above.strip_suffix('\n').unwrap_or(above).len();
            let above = above.get(..range.start)?;
            range.start = above.strip_suffix('\r').unwrap_or(above).len();
        } else if last.is_none() && is_blank(place..line_end) {
            let next = line_end + markdown::line_break(&section.text, line_end);
            range.end = markdown::skip_line_prefix(&section.text, next, containers);
        }
        let text_start = markdown::skip_spaces(&section.text, range.end);
        let mut spaces = section.text.get(range.end..text_start)?;
        if last.is_some() {
            spaces = "";
        }
        range.end += spaces.len();
        // This much indentation would make code of it.
        if markdown::column(spaces, spaces.len()) > 3 {
            spaces = "";
        }
        let blank = self.blank_line(containers);
        let lead = self.indentation(containers);
        let above = [&close, ending, &blank, ending, &lead].concat();
        let below = range.start + above.len();
        let start = below + spaces.len() + open.len();
        let mut edits = vec![(range, [&above, spaces, &open].concat())];
        let next = self.blocks.get(index + 1);
        let is_below = next.is_some_and(|next| next.kind != BlockKind::Blank);
        if matches!(block.kind, BlockKind::Heading(_)) && is_below && line_end < section.text.len()
        {
            // The text of a heading would go on in the line below it once it's a paragraph.
            edits.push((line_end..line_end, [ending, &blank].concat()));
        }
        let section = section.with_edits(&edits);
        let mut placed = Placed {
            section,
            cursor: start + cursor.saturating_sub(place),
            formats: Some(formats),
        };
        if let Some(last) = last {
            placed = placed.with(Typed::Pasted(last), ViewMode::Faded);
        }
        Some((placed, below))
    }

    /// Pastes list items among the ones of the list that a place is in. What comes after them goes
    /// right below, in what the list is in.
    fn paste_items(
        &self,
        offset: usize,
        side: Side,
        paste: &Blocks,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Placed> {
        let own = self.blocks.get(self.block_at(offset))?.containers.last()?;
        let is_first = self.starts_item(self.block_at(offset), own);
        let stays = is_first && matches!(side, Side::Before | Side::Alone);
        let mut section = Self::new(self.text.clone());
        let mut cursor = offset;
        if !stays {
            section.line = self.line;
            let line = section.end_line(offset, ending, mode, formats, false);
            section = section.with_edits(&line.edits);
            cursor = line.cursor;
        }
        let index = section.block_at(cursor);
        let block = section.blocks.get(index)?;
        let (item, outer) = block.containers.split_last()?;
        if !is_item(item) || !section.starts_item(index, item) {
            return None;
        }
        let (items, rest) = paste.items();
        let rest = rest.trim_matches('\n');
        let below = section.blocks.get(section.next_shown(index + 1));
        let holds_more = below.is_some_and(|below| below.containers.contains(item));
        // What's below in the item can't stay in one that's above the rest of the paste.
        let stays_below = !rest.is_empty() && holds_more && section.is_empty_marker(index);
        let is_empty = section.is_empty_marker(index) && !stays_below;
        let marker = item.source.start;
        let source = section.text.get(marker..)?;
        let digits = source.len()
            - source
                .trim_start_matches(|own: char| own.is_ascii_digit())
                .len();
        let number: Option<u64> = source.get(..digits)?.parse().ok();
        let symbol = source.get(digits..)?.chars().next()?;
        let lead = section.item_lead(marker, outer);
        let blank = section.blank_line(outer);
        let is_loose = section.is_loose_at(index);
        let apart = [ending, &blank, ending].concat();
        let between = if is_loose { &apart } else { ending };

        let count = u64::try_from(items.len()).ok()?;
        let texts = (0..).zip(&items).map(|(index, item): (u64, &Item)| {
            let number = number.map(|number| number.saturating_add(index).to_string());
            let marker = format!("{}{symbol} ", number.unwrap_or_default());
            let lead = [lead.as_str(), &" ".repeat(marker.len())].concat();
            marker + &with_lead(&item.lines.join("\n"), &lead, ending)
        });
        let texts: Vec<String> = texts.collect();
        let mut text = texts.join(&[between, &lead].concat());
        if !rest.is_empty() {
            let lead = section.indentation(outer);
            text.extend([apart.as_str(), &lead]);
            text.push_str(&with_lead(rest, &lead, ending));
        }
        let end = marker + text.len();
        let below = section.blocks.get(index + 1);
        let blank_line = [ending, &blank].concat();
        let mut blank_lines = vec![""];
        let range = if is_empty {
            let is_blank = below.is_none_or(|below| below.kind == BlockKind::Blank);
            if !is_blank {
                // Symbols right below text can make a heading of it.
                blank_lines.push(&blank_line);
            }
            let joins_text = below.is_some_and(|below| below.kind == BlockKind::Paragraph)
                && !section.has_marker_at(index + 1);
            if !is_blank && (joins_text || !rest.is_empty()) {
                blank_lines.remove(0);
            }
            marker..block.source.end
        } else {
            text.push_str(if rest.is_empty() { between } else { &apart });
            text.push_str(&lead);
            text.push_str(&match number {
                Some(number) if !stays => number.saturating_add(count).to_string(),
                _ => source.get(..digits)?.to_string(),
            });
            if stays_below {
                text.extend([symbol, ' ']);
                marker..markdown::skip_spaces(&section.text, section.start_of_next(index + 1))
            } else {
                marker..marker + digits
            }
        };

        let outer_shape: Vec<_> = outer.iter().map(|own| (false, own.clone())).collect();
        let list_number = number.map(|_| 0);
        let as_items = |(kind, mut own): Shape| {
            if let Some((_, first)) = own.first_mut()
                && items.iter().any(|item| item.container == *first)
                && let ContainerKind::Item { number, .. } = &mut first.kind
            {
                *number = list_number;
            }
            (kind, outer_shape.iter().cloned().chain(own).collect())
        };
        let pasted: Vec<Shape> = shapes(&paste.section.blocks, true).map(as_items).collect();
        // What was nested in the empty item is in the last new one.
        let last = pasted.iter().rev().find_map(|(_, own)| {
            let own = own.get(outer.len())?;
            is_item(&own.1).then(|| own.clone())
        });
        let gone = (false, item.clone());
        let first_below = index + usize::from(is_empty || stays_below);
        let below = shapes(section.blocks.get(first_below..)?, false);
        let below = below.map(|(kind, own)| {
            let own = own.into_iter().map(|own| match &last {
                Some(last) if is_empty && own == gone => last.clone(),
                _ => own,
            });
            (kind, own.collect())
        });
        let above = shapes(section.blocks.get(..index)?, false);
        let wanted: Vec<Shape> = above.chain(pasted).chain(below).collect();
        let next = if is_empty {
            section.start_of_next(index + 1)
        } else {
            range.end
        };
        let ends = section.ends_above(range.end, next)?;
        let ends = ends.get(..if is_empty { 2 } else { 1 })?.iter();
        let mut ways = ends.flat_map(|end| blank_lines.iter().map(move |blank| (end, blank)));
        ways.find_map(|((range_end, between), blank)| {
            let text = [text.as_str(), blank, between].concat();
            section.placed(range.start..*range_end, text, end, &wanted, mode)
        })
    }

    /// What comes before the marker of an item that starts a line.
    fn item_lead(&self, marker: usize, outer: &[Container]) -> String {
        let lead = self.indentation(outer);
        let line = markdown::line_start(&self.text, marker);
        let is_after_label = outer.iter().any(|own| {
            matches!(own.kind, ContainerKind::Footnote { .. }) && line <= own.source.start
        });
        if is_after_label {
            return lead;
        }
        let column = markdown::column(&self.text, marker);
        let indentation = column.saturating_sub(markdown::column(&lead, lead.len()));
        lead + &" ".repeat(indentation)
    }

    /// Whether a block has the first text of an item, which can be on the line below its marker.
    fn starts_item(&self, index: usize, item: &Container) -> bool {
        let above = index.checked_sub(1);
        self.starts_at(index, item) || above.is_some_and(|above| self.is_empty_marker(above))
    }

    /// Whether there are blank lines between a list item and the ones beside it.
    fn is_loose_at(&self, index: usize) -> bool {
        let is_blank = |index: usize| {
            let block = self.blocks.get(index);
            block.is_some_and(|block| block.kind == BlockKind::Blank)
        };
        let is_list = |above: usize, below: usize| {
            let pair = self.blocks.get(above).zip(self.blocks.get(below));
            pair.is_some_and(|(above, below)| are_in_one_list(&above.containers, &below.containers))
        };
        let above = (0..index).rfind(|above| !is_blank(*above));
        let above = above.filter(|above| is_list(*above, index));
        if let Some(above) = above {
            return above + 1 < index;
        }
        let below = self.next_shown(index + 1);
        index + 1 < below && is_list(index, below)
    }
}
