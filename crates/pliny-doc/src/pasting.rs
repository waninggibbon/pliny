use std::{cell::Cell, ops::Range};

use crate::{
    Container, ContainerKind, ViewMode,
    arrangement::are_in_one_list,
    blocks::{can_join, has_marker, is_cell, starts_in},
    formatting::{Replacement, Section, Typed, smallest_edit, stop_at},
    inline::{Atom, AtomKind, Inline, InlineLink},
    markdown::{self, Block, BlockKind, Format, Formats, NodeKind, Shown, Span},
};

/// What's pasted, with line feeds, and how to write it.
#[derive(Clone, Copy)]
struct Paste<'a> {
    text: &'a str,
    ending: &'a str,
    mode: ViewMode,
    formats: Option<Formats>,
    /// The formatting that a letter would have in place of it.
    around: Formats,
    /// Whether it takes the place of a whole list, so that items keep their own markers.
    is_new_list: bool,
    /// With this, a paste only finds out whether the text goes in as it is, in code, frontmatter
    /// or raw source. It sets this if so, and gives up early if not.
    is_source: Option<&'a Cell<bool>>,
}

impl Paste<'_> {
    fn asks_only_for_source(self) -> bool {
        self.is_source.is_some()
    }

    fn goes_in_as_source(self) {
        if let Some(is_source) = self.is_source {
            is_source.set(true);
        }
    }

    fn in_hidden_mode(self) -> Self {
        Self {
            mode: ViewMode::Hidden,
            ..self
        }
    }

    /// The last character on screen, if it's in a paragraph.
    fn last_atom(self, definitions: &str) -> Option<Atom> {
        let blocks = Blocks::new(trimmed(self.text), false);
        let paragraph = blocks.text(blocks.last.clone()?);
        let pasted = Pasted::inline(paragraph, false, "", self.ending, definitions)?;
        pasted.atoms.into_iter().next_back()
    }
}

/// What a paste has at one of its ends, for the text beside it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Nothing,
    Space,
    Line,
    Paragraph,
}

impl Edge {
    fn of(space: &str) -> Self {
        match space.matches('\n').count() {
            0 if space.is_empty() => Self::Nothing,
            0 => Self::Space,
            1 => Self::Line,
            _ => Self::Paragraph,
        }
    }
}

pub(crate) const LETTER: &str = "x";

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
        let guard = if is_in_table { "" } else { guard(text) };
        let section = Section::new(if is_in_table {
            format!("| {text} |\n| - |\n\n{definitions}")
        } else {
            format!("{guard}{text}\n\n{definitions}")
        });
        let inline = section.inline(&(0..1))?;
        let (mut atoms, mut gaps) = (Vec::new(), Vec::new());
        let mut gap = String::new();
        let mut own_gaps = inline.gaps().into_iter();
        let mut own_gap = || section.text.get(own_gaps.next()?);
        let spaces = Self::plain(before, ending);
        gaps.extend(spaces.atoms.iter().map(|_| String::new()));
        atoms.extend(spaces.atoms);
        for (index, atom) in inline.atoms.iter().enumerate() {
            // The gaps of a cell have the pipes in them.
            gap.push_str(
                own_gap()?.trim_start_matches(|own| is_in_table && matches!(own, '|' | ' ')),
            );
            if atom.is_hidden || index < guard.len() {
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

    /// The same with a space or line break at its ends. Line breaks have `lead` after them.
    fn with_edges(mut self, [start, end]: [Edge; 2], lead: &str) -> Self {
        let line_break = Atom {
            shown: "\n".into(),
            ..Atom::new(
                AtomKind::LineBreak,
                [&self.ending, lead].concat(),
                Formats::default(),
                None,
            )
        };
        let space = Atom::new(AtomKind::Text, " ".into(), Formats::default(), None);
        let atom = |edge, has_space: bool| match edge {
            Edge::Line => Some(line_break.clone()),
            Edge::Space if !has_space => Some(space.clone()),
            _ => None,
        };
        if let Some(atom) = atom(start, self.text.starts_with([' ', '\t'])) {
            self.text = [atom.text.as_str(), &self.text].concat();
            self.atoms.insert(0, atom);
            self.gaps.insert(0, String::new());
        }
        if let Some(atom) = atom(end, self.text.ends_with([' ', '\t'])) {
            self.text.push_str(&atom.text);
            self.atoms.push(atom);
            self.gaps.push(String::new());
        }
        self
    }

    fn has_links(&self) -> bool {
        !self.links.is_empty()
    }

    /// Whether some of it has formatting that's around it too, so that both have symbols for it.
    fn repeats(&self, around: Formats) -> bool {
        let mut atoms = self.atoms.iter();
        atoms.any(|atom| atom.formats.intersection(around) != Formats::default())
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
    /// The first and the last block, if they're paragraphs that can join other text. They can be
    /// the same one.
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
            let closed = closed.map(|(closed, _)| closed.text.clone());
            section = closed.map_or(section, Section::new);
        }
        let own = |block: Option<&Block>| {
            let is_text =
                |block: &&Block| block.kind == BlockKind::Paragraph && block.containers.is_empty();
            block.filter(is_text).map(|block| block.source.clone())
        };
        let first = own(section.blocks.first());
        let last = own(section.blocks.last());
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

    /// The first paragraph and the list items after it, if that's all there is.
    fn text_and_items(&self) -> Option<(&str, &str)> {
        let first = self.first.clone()?;
        let blocks = self.section.blocks.iter().skip(1);
        let mut below = blocks.filter(|block| block.kind != BlockKind::Blank);
        let items = below.clone().next()?.source.start;
        let is_in_item = |block: &Block| block.containers.first().is_some_and(is_item);
        let is_only_items = below.all(is_in_item);
        let text = self.text(first).trim_end_matches('\n');
        is_only_items.then(|| (text, self.text(items..self.section.text.len())))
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
pub(crate) fn without_columns(line: &str, columns: usize) -> String {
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
        return Some(own.text.clone());
    }
    let is_text = |own: &Block| own.kind == BlockKind::Paragraph && own.containers.is_empty();
    let is_one = own.blocks.len() == 1 && own.blocks.iter().all(is_text);
    is_one.then(|| own.text.clone())
}

/// A letter if some text is raw HTML that would start a block of its own without text before it.
pub(crate) fn guard(text: &str) -> &'static str {
    let section = Section::new(text.into());
    let is_html = section.blocks.first().is_some_and(|block| {
        let source = section.text.get(block.content.clone());
        block.kind == BlockKind::Source
            && source.is_some_and(|source| source.trim_start().starts_with('<'))
    });
    if is_html { LETTER } else { "" }
}

/// Whether some markdown is an empty heading, quote or list item.
pub(crate) fn is_only_symbols(section: &Section) -> bool {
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
fn one_line(text: &str, [start, end]: [Edge; 2], is_markdown: bool) -> String {
    let mut line = String::from(text);
    if text.contains('\n') {
        let lines = text.split('\n').filter(|line| !markdown::is_blank(line));
        let lines: Vec<&str> = lines.collect();
        let last = lines.len().saturating_sub(1);
        let lines = lines.into_iter().enumerate().map(|(index, line)| {
            let backslashes = line.len() - line.trim_end_matches('\\').len();
            let is_break = is_markdown && index < last && backslashes % 2 == 1;
            let line = line.strip_suffix('\\').filter(|_| is_break).unwrap_or(line);
            line.trim_matches([' ', '\t'])
        });
        line = lines.collect::<Vec<_>>().join(" ");
    }
    if start != Edge::Nothing && !line.starts_with([' ', '\t']) {
        line = [" ", &line].concat();
    }
    if end != Edge::Nothing && !line.ends_with([' ', '\t']) {
        line.push(' ');
    }
    line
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
fn shapes<'a>(
    blocks: impl IntoIterator<Item = &'a Block>,
    is_pasted: bool,
) -> impl Iterator<Item = Shape> {
    let filled = blocks
        .into_iter()
        .filter(|block| block.kind != BlockKind::Blank);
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

/// The marker of a list item, without the space after it.
struct ListMarker {
    number: Option<u64>,
    symbol: char,
    length: usize,
}

impl ListMarker {
    /// The marker that some markdown starts with.
    fn of(text: &str) -> Option<Self> {
        let digits = text.len()
            - text
                .trim_start_matches(|own: char| own.is_ascii_digit())
                .len();
        let symbol = text.get(digits..)?.chars().next()?;
        Some(Self {
            number: text.get(..digits)?.parse().ok(),
            symbol,
            length: digits + symbol.len_utf8(),
        })
    }

    /// The marker so many items further on in the list.
    fn text(&self, items: u64) -> String {
        let number = self.number.map(|number| number.saturating_add(items));
        let number = number.map_or(String::new(), |number| number.to_string());
        number + &self.symbol.to_string()
    }
}

/// The shapes of pasted blocks whose first ones are items for another list.
fn pasted_items(
    blocks: &Blocks,
    items: &[Item],
    list: &ListMarker,
    outer: &[Container],
) -> Vec<Shape> {
    let outer: Vec<_> = outer.iter().map(|own| (false, own.clone())).collect();
    let shapes = shapes(&blocks.section.blocks, true).map(|(kind, mut own)| {
        if let Some((_, first)) = own.first_mut()
            && items.iter().any(|item| item.container == *first)
            && let ContainerKind::Item { number, .. } = &mut first.kind
        {
            *number = list.number.map(|_| 0);
        }
        (kind, outer.iter().cloned().chain(own).collect())
    });
    shapes.collect()
}

/// What's on one side of a place in its block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Beside {
    Nothing,
    Text,
    /// A line break, with text past it.
    LineBreak,
}

/// Where new blocks go.
struct Spot {
    /// What they take the place of, and the blocks that go with that.
    range: Range<usize>,
    gone: Range<usize>,
    containers: Vec<Container>,
    side: Side,
}

/// What a paste is made of where it goes in some text.
struct Parts<'a> {
    /// What joins the text before the place, and the text after it.
    first: Option<Pasted>,
    last: Option<Pasted>,
    blocks: &'a str,
    /// Whether the text after the place starts a paragraph, with the cursor before it.
    is_apart: bool,
}

/// A section with some of a paste in it, and where that ends.
struct Placed {
    section: Section,
    cursor: usize,
    /// Whether the end is in a pasted block that doesn't join the text at the cursor.
    is_own_block: bool,
}

impl Placed {
    fn new(section: Section, cursor: usize) -> Self {
        Self {
            section,
            cursor,
            is_own_block: false,
        }
    }

    fn with(&self, typed: Typed<'_>, mode: ViewMode, formats: Option<Formats>) -> Self {
        let place = self.cursor..self.cursor;
        let typed = self.section.replace(place, typed, mode, formats);
        Self::new(self.section.with_edits(&typed.edits), typed.cursor)
    }

    /// The same with the cursor where a place in a shorter section is now, after what was added.
    fn with_cursor_after(self, shorter: &Section, cursor: usize) -> Option<Self> {
        let added = self.section.text.len().checked_sub(shorter.text.len())?;
        Some(Self::new(self.section, cursor + added))
    }
}

impl Section {
    /// Puts pasted markdown in place of a range. What it's made of is what markdown would read it
    /// as on its own. What's typed next has the formatting that it would have had without the paste.
    ///
    /// Returns `None` if no way to write it keeps all of the draft's words and blocks.
    pub fn paste(
        &self,
        range: Range<usize>,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Option<Replacement> {
        self.paste_noting(range, text, ending, mode, formats, None)
    }

    /// Whether a paste of this text in place of a range goes in as it is, because that's in code,
    /// frontmatter or raw source. Inline code counts where the text becomes part of it. This goes
    /// the way a paste does up to where the text would become anything else.
    pub fn pastes_as_source(
        &self,
        range: Range<usize>,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> bool {
        let is_source = Cell::new(false);
        let pasted = self.paste_noting(range, text, ending, mode, formats, Some(&is_source));
        pasted.is_some() && is_source.get()
    }

    fn paste_noting(
        &self,
        range: Range<usize>,
        text: &str,
        ending: &str,
        mode: ViewMode,
        formats: Option<Formats>,
        is_source: Option<&Cell<bool>>,
    ) -> Option<Replacement> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let text = &text.replace("\r\n", "\n").replace('\r', "\n");
        let around = self.formats_of_letter(&range, mode, formats);
        let paste = Paste {
            text,
            ending,
            mode,
            formats,
            around,
            is_new_list: false,
            is_source,
        };
        let (pasted, is_own_block) = self.paste_over(&range, paste)?;
        let around = if is_own_block {
            Formats::default()
        } else {
            around
        };
        let after = self.with_edits(&pasted.edits);
        let cursor = match mode {
            ViewMode::Hidden => pasted.cursor,
            ViewMode::Faded => after.after_pasted_symbols(pasted.cursor, paste, is_own_block),
        };
        let own = after.formats_at(cursor, mode);
        let formats = if own.contains(Format::Code) {
            around
        } else {
            around.without(Format::Code)
        };
        // In faded mode, more symbols can do harm if the ones there already format what's typed.
        let place = cursor..cursor;
        let is_formatted =
            || mode == ViewMode::Faded && after.formats_of_letter(&place, mode, None) == formats;
        let is_other = formats != own && after.can_format_at(cursor) && !is_formatted();
        Some(Replacement {
            cursor,
            formats: is_other.then_some(formats),
            ..pasted
        })
    }

    /// The end of the paste's own symbols that end formatting and links right after a place. Where
    /// only hidden mode's way to write a paste works, the cursor is before those.
    fn after_pasted_symbols(&self, offset: usize, paste: Paste<'_>, is_own_block: bool) -> usize {
        let Some(block) = self.blocks.get(self.block_at(offset)) else {
            return offset;
        };
        let spans = block.spans.iter();
        let spans = spans.skip_while(|span| span.source.start < offset);
        let mut closing = spans
            .map_while(|span| match span.shown {
                Shown::Close(node) => Some((block.nodes.get(node)?.kind, span.source.end)),
                _ => None,
            })
            .peekable();
        if closing.peek().is_none() {
            return offset;
        }
        let last = paste.last_atom(&self.text);
        let is_pasted = |kind| {
            last.as_ref().is_some_and(|last| match kind {
                NodeKind::Format(format) => {
                    last.formats.contains(format) && !paste.around.contains(format)
                }
                NodeKind::Link => last.link.is_some(),
                NodeKind::Literal => last.literal.is_some(),
            })
        };
        let closing = closing.filter(|(kind, _)| is_own_block || is_pasted(*kind));
        closing.last().map_or(offset, |(_, end)| end)
    }

    /// The formatting that a letter gets in place of a range. Symbols around a cursor can format
    /// that and not the place without it.
    fn formats_of_letter(
        &self,
        range: &Range<usize>,
        mode: ViewMode,
        formats: Option<Formats>,
    ) -> Formats {
        let typed = self.replace(range.clone(), Typed::Text("x"), mode, formats);
        let after = || self.with_edits(&typed.edits).formats_at(typed.cursor, mode);
        typed.formats.unwrap_or_else(after)
    }

    /// Also returns whether the paste ends in a block of its own.
    fn paste_over(&self, range: &Range<usize>, paste: Paste<'_>) -> Option<(Replacement, bool)> {
        let with_placed = |placed: Placed| Some((self.with_section(&placed), placed.is_own_block));
        if let Some(placed) = self.paste_whole(paste) {
            return with_placed(placed);
        }
        let place = match paste.mode {
            ViewMode::Hidden if !self.is_everything(range) => {
                self.on_screen(range.start)..self.on_screen(range.end)
            }
            _ => range.clone(),
        };
        if self.blocks_in(&place).len() == 1
            && !self.is_selected_beyond
            && let Some(pasted) = self.paste_in_block(&place, paste)
        {
            return Some((pasted, false));
        }
        if range.is_empty() && !self.is_selected_beyond {
            return with_placed(self.paste_at_cursor(place.start, paste)?);
        }
        if let Some(pasted) = self.paste_paragraph_over(range, paste) {
            return Some((pasted, false));
        }
        with_placed(self.paste_over_blocks(range, paste)?)
    }

    /// Makes a draft of a paste. A whole post stays as it is.
    fn paste_whole(&self, paste: Paste<'_>) -> Option<Placed> {
        let text = paste.text;
        if !self.text.is_empty() || markdown::is_blank(text) {
            return None;
        }
        let formats = paste.formats.unwrap_or_default();
        let is_formatted = formats != Formats::default() && as_paragraph(text).is_some();
        // Hidden mode would show nothing of a lone dash.
        let is_symbols =
            paste.mode == ViewMode::Hidden && is_only_symbols(&Self::new(trimmed(text)));
        if is_formatted || is_symbols {
            return None;
        }
        // Text that was copied with its indentation isn't code.
        let is_indented = text
            .lines()
            .all(|line| line.starts_with([' ', '\t']) || markdown::is_blank(line));
        let text = if is_indented {
            trimmed(text)
        } else {
            text.into()
        };
        let section = Self::new(text.replace('\n', paste.ending));
        let end = section.text.trim_end_matches(['\r', '\n']).len();
        Some(Placed {
            cursor: section.end_of_text(end, paste.mode),
            section,
            is_own_block: true,
        })
    }

    /// Pastes at a place that isn't in a block that can hold all of it.
    fn paste_at_cursor(&self, offset: usize, paste: Paste<'_>) -> Option<Placed> {
        let block = self.blocks.get(self.block_at(offset))?;
        let is_apart = || {
            let edges = self.edges_beside(&(offset..offset), paste.text);
            can_join(block) && edges.is_some_and(|edges| edges.contains(&Edge::Paragraph))
        };
        if markdown::is_blank(paste.text) && !is_apart() {
            return Some(Placed::new(Self::new(self.text.clone()), offset));
        }
        let is_shown = paste.mode == ViewMode::Hidden && can_join(block);
        let start = if is_shown { block.content.start } else { 0 };
        let placed = self.paste_blocks(offset.max(start), paste);
        // Some symbols can need a backslash, which only hidden mode adds.
        placed.or_else(|| self.paste_blocks(self.on_screen(offset), paste.in_hidden_mode()))
    }

    /// Pastes over a selection that isn't in one block, or that what's pasted splits the block of.
    fn paste_over_blocks(&self, range: &Range<usize>, paste: Paste<'_>) -> Option<Placed> {
        let items = self.items_selected(range, paste);
        let items = items.and_then(|items| self.without(&items, paste));
        let items = items.filter(|(left, cursor, _)| left.is_bare_item(left.block_at(*cursor)));
        let has_items = match paste.mode {
            ViewMode::Hidden => self.formats_replaced(range).is_some(),
            ViewMode::Faded => items.is_some(),
        };
        let (left, cursor, formats) = items.or_else(|| self.without(range, paste))?;
        let paste = Paste {
            formats,
            is_new_list: has_items && left.is_only_item(left.block_at(cursor)),
            ..paste
        };
        let (pasted, is_own_block) = left.paste_over(&(cursor..cursor), paste)?;
        Some(Placed {
            section: left.with_edits(&pasted.edits),
            cursor: pasted.cursor,
            is_own_block,
        })
    }

    /// The section without a selection, the place for the paste, and the formatting there.
    fn without(
        &self,
        range: &Range<usize>,
        paste: Paste<'_>,
    ) -> Option<(Self, usize, Option<Formats>)> {
        let deletion = self.replace(range.clone(), Typed::Nothing, paste.mode, paste.formats);
        if deletion.edits.is_empty() && self.shows_text(range, paste.mode) {
            return None;
        }
        let mut left = self.with_edits(&deletion.edits);
        left.line = self.line_after(range.start, &deletion, false);
        let mut cursor = deletion.cursor;
        let below = left.blocks.get(left.block_at(cursor))?;
        if !markdown::is_blank(paste.text) && !below.holds_formatting() || is_cell(below) {
            // The selection can end where some code or a table starts, and then a letter typed over it
            // goes above that.
            let typed = self.replace(range.clone(), Typed::Text("x"), paste.mode, None);
            let start = typed.cursor.checked_sub(1)?;
            let held = self.with_edits(&typed.edits);
            if can_join(held.blocks.get(held.block_at(start))?) {
                left = held.with_edits(&vec![(start..typed.cursor, String::new())]);
                cursor = start;
            }
        }
        if markdown::is_blank(&left.text) && !markdown::is_blank(paste.text) {
            left = Self::new(String::new());
        }
        let cursor = cursor.min(left.text.len());
        let formats = match paste.mode {
            ViewMode::Hidden => Some(paste.around),
            ViewMode::Faded => deletion.formats,
        };
        Some((left, cursor, formats))
    }

    /// Pastes one paragraph over a selection, in the block that a letter typed there would be in.
    /// The quote or list item around the selection can go with it.
    fn paste_paragraph_over(&self, range: &Range<usize>, paste: Paste<'_>) -> Option<Replacement> {
        let Paste { ending, mode, .. } = paste;
        let is_line_break = markdown::is_blank(paste.text) && paste.text.contains('\n');
        let letter = self.replace(range.clone(), Typed::Text("x"), mode, None);
        let typed = self.with_edits(&letter.edits);
        let start = letter.cursor.checked_sub(1)?;
        let block = typed.blocks.get(typed.block_at(start))?;
        let place = start..letter.cursor;
        let edges = typed.edges_beside(&place, paste.text)?;
        let paragraph = typed.as_joined_paragraph(&place, paste.text, edges);
        let paragraph = paragraph.filter(|_| !is_line_break)?;
        let formats = typed.formats_replaced(&place).unwrap_or_default();
        if can_join(block)
            && formats.contains(Format::Code)
            && let Some(text) = self.in_code(range, paste.text, edges)
        {
            paste.goes_in_as_source();
            let pasted = Pasted::plain(&text, ending);
            let typed = Typed::Pasted(&pasted);
            return Some(self.replace(range.clone(), typed, mode, paste.formats));
        }
        if paste.asks_only_for_source() || can_join(block) && edges.contains(&Edge::Paragraph) {
            return None;
        }
        let pasted = if is_cell(block) {
            let line = with_escaped_pipes(&one_line(&paragraph, edges, true));
            Pasted::inline(&line, true, "", ending, &self.text)?
        } else if can_join(block) {
            typed.pasted_text(block, &paragraph, edges, ending)?
        } else if !paste.text.contains('\n') {
            Pasted::plain(&paragraph, ending)
        } else {
            return None;
        };
        Some(self.replace(range.clone(), Typed::Pasted(&pasted), mode, paste.formats))
    }

    /// The text of a paste that's only a paragraph where it goes. Raw HTML is part of one if there's
    /// text before it on its line.
    fn as_joined_paragraph(
        &self,
        range: &Range<usize>,
        text: &str,
        edges: [Edge; 2],
    ) -> Option<String> {
        let is_after_text = || {
            let beside = self.beside(range);
            beside.is_some_and(|[before, _]| before == Beside::Text)
                && matches!(edges, [Edge::Nothing | Edge::Space, _])
        };
        as_paragraph(text).or_else(|| {
            let text = trimmed(text);
            let guard = guard(&text);
            let own = as_paragraph(&[guard, &text].concat());
            let own = own.filter(|_| !guard.is_empty() && is_after_text());
            own.map(|_| text)
        })
    }

    /// The part of a selection of whole list items after the marker of the first, which stays for
    /// pasted ones.
    fn items_selected(&self, range: &Range<usize>, paste: Paste<'_>) -> Option<Range<usize>> {
        let start = markdown::skip_spaces(&self.text, range.start);
        let block = self.blocks.get(self.block_at(start))?;
        let mut containers = block.containers.iter();
        let item = containers.rfind(|own| is_item(own) && own.source.start == start)?;
        let marker = markdown::skip_item_marker(&self.text, start, &item.kind);
        let line_end = markdown::line_end(&self.text, range.end);
        let is_whole = marker <= range.end && self.is_blank_between(range.end..line_end);
        let pasted = Blocks::new(trimmed(paste.text), false);
        let first = pasted.section.blocks.first()?.containers.first();
        (is_whole && first.is_some_and(is_item)).then_some(marker..range.end)
    }

    /// Whether a block is all of a list item, without text.
    fn is_bare_item(&self, index: usize) -> bool {
        let block = self.blocks.get(index);
        let item = block.and_then(|block| block.containers.last());
        let mut below = self.blocks.iter().skip(index + 1);
        item.is_some_and(|item| {
            is_item(item) && !below.any(|below| below.containers.contains(item))
        }) && self.is_empty_marker(index)
    }

    /// Whether a block is all of a list, without text.
    fn is_only_item(&self, index: usize) -> bool {
        let own = self.blocks.get(index).map(|block| &block.containers);
        let Some((own, outer)) = own.and_then(|own| Some((own, own.split_last()?.1))) else {
            return false;
        };
        let is_other =
            |other: &&Block| other.kind != BlockKind::Blank && other.containers.starts_with(outer);
        let above = self.blocks.iter().take(index).rfind(is_other);
        let below = self.blocks.iter().skip(index + 1).find(is_other);
        self.is_bare_item(index)
            && !above.is_some_and(|above| are_in_one_list(&above.containers, own))
            && !below.is_some_and(|below| are_in_one_list(own, &below.containers))
    }

    /// The edit that leaves some other text.
    fn with_section(&self, placed: &Placed) -> Replacement {
        let is_same = placed.section.text == self.text;
        let edit = || smallest_edit(0, &self.text, &placed.section.text);
        Replacement {
            edits: (!is_same).then(edit).into_iter().collect(),
            cursor: placed.cursor,
            substitution: None,
            formats: None,
        }
    }

    /// Pastes in one block, if that can hold all of it.
    fn paste_in_block(&self, range: &Range<usize>, paste: Paste<'_>) -> Option<Replacement> {
        let Paste {
            text, ending, mode, ..
        } = paste;
        let index = self.block_at(range.start);
        let block = self.blocks.get(index)?;
        let write =
            |typed: Typed<'_>, mode| self.replace(range.clone(), typed, mode, paste.formats);
        if is_cell(block) || block.kind == BlockKind::TableRule && range.is_empty() {
            if paste.asks_only_for_source() {
                return None;
            }
            let edges = self.edges_beside(range, text)?;
            let text = with_escaped_pipes(&one_line(text, edges, true));
            let pasted = Pasted::inline(&text, true, "", ending, &self.text)?;
            let replacement = write(Typed::Pasted(&pasted), mode);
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
                write(Typed::Pasted(&pasted), ViewMode::Hidden)
            });
        }
        if !block.holds_formatting()
            && !matches!(block.kind, BlockKind::SceneBreak | BlockKind::TableRule)
        {
            return self.paste_in_source(range, paste);
        }
        let is_line_break = markdown::is_blank(text) && text.contains('\n');
        if markdown::is_blank(text) && !is_line_break {
            return (!text.is_empty())
                .then(|| write(Typed::Pasted(&Pasted::plain(text, ending)), mode));
        }
        let edges = self.edges_beside(range, text)?;
        let paragraph = self.as_joined_paragraph(range, text, edges);
        let is_line = paragraph.as_ref().is_some_and(|own| !own.contains('\n'));
        if self.is_in_code(range, paste.formats, mode, is_line)
            && let Some(text) = self.in_code(range, text, edges)
        {
            paste.goes_in_as_source();
            // The symbols around the code may have to change.
            let mode = if text.contains('`') {
                ViewMode::Hidden
            } else {
                mode
            };
            return Some(write(Typed::Pasted(&Pasted::plain(&text, ending)), mode));
        }
        if paste.asks_only_for_source() {
            return None;
        }
        let is_joined = can_join(block) && range.is_empty() && !edges.contains(&Edge::Paragraph);
        let paragraph = paragraph.filter(|_| is_joined)?;
        if is_line_break {
            let is_heading = matches!(block.kind, BlockKind::Heading(_));
            return match edges {
                [Edge::Line, _] if is_heading => Some(write(Typed::Text(" "), mode)),
                [Edge::Line, _] => Some(write(Typed::LineBreak(ending), mode)),
                _ => None,
            };
        }
        let pasted = self.pasted_text(block, &paragraph, edges, ending)?;
        let stop = stop_at(&self.inline(&(index..index + 1))?, range.start, mode)?;
        let splits_link = stop.link.is_some() && pasted.has_links();
        let mode = if splits_link {
            ViewMode::Hidden
        } else {
            self.mode_for(block, mode)
        };
        let written = write(Typed::Pasted(&pasted), mode);
        let is_kept = mode == ViewMode::Hidden
            || !pasted.repeats(paste.around)
            || self.keeps_formats(range.start, &written, &pasted, paste.around);
        Some(if is_kept {
            written
        } else {
            write(Typed::Pasted(&pasted), ViewMode::Hidden)
        })
    }

    /// Whether everything has the formatting it should have after a paste at a place in a block.
    fn keeps_formats(
        &self,
        place: usize,
        written: &Replacement,
        pasted: &Pasted,
        around: Formats,
    ) -> bool {
        let after = self.with_edits(&written.edits);
        let [old, new] = [(self, place), (&after, written.cursor)].map(|(section, offset)| {
            let index = section.block_at(offset);
            section.inline(&(index..index + 1))
        });
        let (Some(old), Some(new)) = (old, new) else {
            return false;
        };
        let look = |atom: &Atom, around| (atom.shown.clone(), atom.formats.union(around));
        let own = |atom: &&Atom| !atom.is_space();
        let place = old.index_at(place);
        let (above, below) = old.atoms.split_at_checked(place).unwrap_or((&[], &[]));
        let above = above.iter().filter(own);
        let below = below.iter().filter(own);
        let wanted = above.map(|atom| look(atom, Formats::default()));
        let wanted = wanted.chain(
            pasted
                .atoms
                .iter()
                .filter(own)
                .map(|atom| look(atom, around)),
        );
        let wanted = wanted.chain(below.map(|atom| look(atom, Formats::default())));
        wanted.eq(new
            .atoms
            .iter()
            .filter(own)
            .map(|atom| look(atom, Formats::default())))
    }

    /// Pastes text as it is in some code, frontmatter or raw source.
    fn paste_in_source(&self, range: &Range<usize>, paste: Paste<'_>) -> Option<Replacement> {
        let index = self.block_at(range.start);
        let block = self.blocks.get(index)?;
        let fence = self.fence(block);
        let is_before = range.end < block.content.start && fence.is_some();
        let is_above = fence.is_some_and(|fence| range.end <= fence.start);
        if is_above || range.is_empty() && self.is_after_fence(range.start) {
            return None;
        }
        paste.goes_in_as_source();
        let pasted = Pasted::plain(paste.text, paste.ending);
        let typed = Typed::Pasted(&pasted);
        if paste.mode == ViewMode::Hidden {
            return Some(self.replace(range.clone(), typed, paste.mode, paste.formats));
        }
        // The opening fence can have one line of text after it.
        let is_info = is_before && !paste.text.contains('\n');
        let range = if is_info {
            range.clone()
        } else {
            self.on_screen(range.start)..self.on_screen(range.end)
        };
        let replacement = self.replace_source(range, typed);
        Some(self.with_longer_fence(index, replacement))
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
        let around = if range.is_empty() {
            formats.unwrap_or_else(|| self.formats_at(range.start, mode))
        } else {
            let letter = self.replace(range.clone(), Typed::Text("x"), mode, formats);
            let typed = self.with_edits(&letter.edits);
            let start = letter.cursor.saturating_sub(1);
            typed
                .formats_replaced(&(start..letter.cursor))
                .unwrap_or_default()
        };
        around.contains(Format::Code) && (is_typed || self.is_inside_code(range))
    }

    fn is_inside_code(&self, range: &Range<usize>) -> bool {
        let index = self.block_at(range.end);
        self.inline(&(index..index + 1)).is_some_and(|inline| {
            let is_code = |index: Option<usize>| {
                let atom = index.and_then(|index| inline.atoms.get(index));
                atom.is_some_and(Atom::is_code)
            };
            is_code(inline.index_at(range.start).checked_sub(1))
                && is_code(Some(inline.index_at(range.end)))
        })
    }

    /// What a paste is as inline code. A part of some code goes back in without its own symbols.
    /// Returns `None` if the paste brings code to a place that isn't inside some.
    fn in_code(&self, range: &Range<usize>, text: &str, edges: [Edge; 2]) -> Option<String> {
        let own = as_paragraph(text);
        let own = own.and_then(|own| Pasted::inline(&own, false, "", "\n", &self.text));
        let own = own.filter(|own| own.atoms.iter().any(Atom::is_code));
        if own.is_some() && !self.is_inside_code(range) {
            return None;
        }
        let is_code = |own: &Pasted| {
            own.atoms
                .iter()
                .all(|atom| atom.is_code() || atom.is_space())
        };
        let own = own
            .filter(is_code)
            .map(|own| own.shown().replace('\n', " "));
        Some(own.unwrap_or_else(|| trimmed(&one_line(text, edges, false))))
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

    /// A pasted paragraph that joins the text of a block, and what it has at its ends.
    fn pasted_text(
        &self,
        block: &Block,
        text: &str,
        edges: [Edge; 2],
        ending: &str,
    ) -> Option<Pasted> {
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let line = is_heading.then(|| one_line(text, edges, true));
        let edges = if is_heading {
            [Edge::Nothing; 2]
        } else {
            edges
        };
        let lead = self.indentation(&block.containers);
        let text = line.as_deref().unwrap_or(text);
        let pasted = if is_only_symbols(&Self::new(text.into())) {
            Pasted::plain(text, ending)
        } else {
            Pasted::inline(text, false, &lead, ending, &self.text)?
        };
        Some(pasted.with_edges(edges, &lead))
    }

    /// What the blocks that a range starts and ends in have before and after it. Spaces don't count.
    fn beside(&self, range: &Range<usize>) -> Option<[Beside; 2]> {
        let [first, last] = [range.start, range.end].map(|offset| self.block_at(offset));
        let above = self.inline(&(first..first + 1))?;
        let below = self.inline(&(last..last + 1))?;
        let before = above.atoms.get(..above.index_at(range.start))?;
        let after = below.atoms.get(below.index_at(range.end)..)?;
        let is_text = |atom: &&Atom| !markdown::is_blank(&atom.shown);
        let is_beside = |atom: &&Atom| is_text(atom) || atom.is_break();
        let beside = |has_text, nearest: Option<&Atom>| match nearest {
            Some(nearest) if has_text && nearest.is_break() => Beside::LineBreak,
            _ if has_text => Beside::Text,
            _ => Beside::Nothing,
        };
        Some([
            beside(
                before.iter().any(|atom| is_text(&atom)),
                before.iter().rfind(is_beside),
            ),
            beside(
                after.iter().any(|atom| is_text(&atom)),
                after.iter().find(is_beside),
            ),
        ])
    }

    /// What a paste has at its ends that have text beside them. Only line breaks are one end.
    fn edges_beside(&self, range: &Range<usize>, text: &str) -> Option<[Edge; 2]> {
        let is_space = |character: char| matches!(character, ' ' | '\t' | '\n');
        let start = text.len() - text.trim_start_matches(is_space).len();
        let (before, rest) = text.split_at_checked(start)?;
        let after = rest.get(rest.trim_end_matches(is_space).len()..)?;
        let edge = |space, beside: Beside| match (Edge::of(space), beside) {
            (_, Beside::Nothing) | (Edge::Line, Beside::LineBreak) => Edge::Nothing,
            (edge, _) => edge,
        };
        let [above, below] = self.beside(range)?;
        if rest.is_empty() {
            let is_between = edge(before, below) != Edge::Nothing;
            let edge = if is_between {
                edge(before, above)
            } else {
                Edge::Nothing
            };
            return Some([edge, Edge::Nothing]);
        }
        Some([edge(before, above), edge(after, below)])
    }

    fn side_of(&self, offset: usize, mode: ViewMode) -> Option<Side> {
        let block = self.blocks.get(self.block_at(offset))?;
        if !can_join(block) {
            let start = self
                .fence(block)
                .map_or(block.source.start, |fence| fence.start);
            let is_before = mode == ViewMode::Faded && offset <= start;
            return Some(if is_before { Side::Before } else { Side::After });
        }
        let beside = self.beside(&(offset..offset))?;
        Some(match beside.map(|beside| beside != Beside::Nothing) {
            [true, true] => Side::Between,
            [true, false] => Side::After,
            [false, true] => Side::Before,
            [false, false] => Side::Alone,
        })
    }

    /// Pastes blocks at a place that isn't in some code or a table.
    fn paste_blocks(&self, offset: usize, paste: Paste<'_>) -> Option<Placed> {
        // The references in the first and last paragraph can have their definitions in between.
        let has_references = paste.text.contains('[') && paste.text.contains("]:");
        let below = if has_references {
            let text = trimmed(paste.text).replace('\n', paste.ending);
            [paste.ending, paste.ending, &text].concat()
        } else {
            String::new()
        };
        let mut section = Self::new([self.text.as_str(), &below].concat());
        section.line = self.line;
        let placed = section.place_blocks(offset, paste);
        // Code that has only indentation could end up in a list above it.
        let placed = placed.or_else(|| {
            let (section, offset) = section.with_fences_beside(offset)?;
            section.place_blocks(offset, paste)
        })?;
        let own = Self::new(placed.section.text.strip_suffix(&below)?.into());
        // Hidden mode's place after a table can be the start of the next block, which can be in
        // the definitions below.
        let cursor = if placed.cursor > own.text.len() {
            own.end_of_text(own.text.len(), paste.mode)
        } else {
            placed.cursor
        };
        Some(Placed {
            section: own,
            cursor,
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

    /// Where blocks go when they're pasted at a place, and whether that's above the marker of the
    /// item or footnote there.
    fn place_for_blocks(&self, offset: usize, mode: ViewMode) -> Option<(usize, bool)> {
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
        let is_indented = is_text && line_start < offset;
        let offset = if is_indented && self.is_blank_between(line_start..offset) {
            line_start
        } else {
            offset
        };
        Some((offset, is_above_marker))
    }

    fn place_blocks(&self, offset: usize, paste: Paste<'_>) -> Option<Placed> {
        let (offset, is_above_marker) = self.place_for_blocks(offset, paste.mode)?;
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let side = self.side_of(offset, paste.mode)?;
        let is_at_start = block.source.start == 0 && matches!(side, Side::Before | Side::Alone);
        let mut blocks = Blocks::new(trimmed(paste.text), is_at_start);
        let innermost = block.containers.last().filter(|_| can_join(block));
        let first = blocks.section.blocks.first()?;
        let brings_items = first.containers.first().is_some_and(is_item);
        // On a blank line, what's below in the item stays in it.
        let holds_more = |item: &Container| {
            let below = self.blocks.get(self.next_shown(index + 1));
            side == Side::Alone
                && !self.starts_item(index, item)
                && below.is_some_and(|below| below.containers.contains(item))
        };
        if brings_items
            && !paste.asks_only_for_source()
            && innermost.is_some_and(|own| is_item(own) && !holds_more(own))
        {
            let items = self.paste_among_items(offset, side, &blocks, paste);
            if items.is_some() {
                return items;
            }
        }
        if innermost.is_some_and(is_item)
            && matches!(side, Side::After | Side::Between)
            && let Some((text, items)) = blocks.text_and_items()
            && let Some((line, _)) = self.paste_over(&(offset..offset), Paste { text, ..paste })
        {
            let items = Paste {
                text: items,
                ..paste
            };
            let section = self.with_edits(&line.edits);
            return section.paste_at_cursor(line.cursor, items);
        }
        if paste.asks_only_for_source() {
            return None;
        }
        if innermost.is_some_and(|innermost| innermost.kind == ContainerKind::Quote) {
            blocks = blocks.without_quotes();
        }
        let edges = self.edges_beside(&(offset..offset), paste.text)?;
        let edges = if can_join(block) {
            edges
        } else {
            [Edge::Nothing; 2]
        };
        let is_apart = edges[1] == Edge::Paragraph && blocks.last.is_some();
        // The text of a heading stays one, below what's pasted before it.
        let is_above_heading =
            matches!(block.kind, BlockKind::Heading(_)) && (blocks.first.is_none() || is_apart);
        if !can_join(block) || side == Side::Before && (is_above_marker || is_above_heading) {
            let spot = self.spot_beside(offset, side)?;
            let text = blocks.text(0..blocks.section.text.len());
            let placed = self.with_blocks(&spot, text, paste.ending, paste.mode)?;
            return if is_apart {
                placed.with_cursor_after(self, offset)
            } else {
                Some(placed)
            };
        }
        let mode = self.mode_for(block, paste.mode);
        let around = paste.formats;
        let around = around.unwrap_or_else(|| self.formats_at(offset, mode));
        // Only one line can be in the code there.
        let around = around.without(Format::Code);
        let parts = self.parts(block, side, &blocks, edges, paste.ending)?;
        match side {
            Side::Between => self.paste_between(offset, &parts, paste, around),
            Side::Before if parts.first.is_some() => {
                self.paste_between(offset, &parts, paste, around)
            }
            Side::Before => self.paste_above(offset, &parts, paste, around),
            Side::After | Side::Alone => self.paste_below(offset, side, &parts, paste, around),
        }
    }

    /// Works out which of some blocks join the text of a block.
    fn parts<'a>(
        &self,
        block: &Block,
        side: Side,
        blocks: &'a Blocks,
        [start, end]: [Edge; 2],
        ending: &str,
    ) -> Option<Parts<'a>> {
        let first = blocks.first.as_ref();
        let last = blocks.last.as_ref();
        let first = first.filter(|_| start != Edge::Paragraph);
        let has_text_after = matches!(side, Side::Between | Side::Before);
        let last = last.filter(|_| has_text_after && end != Edge::Paragraph);
        let is_one = first.is_some() && first == last;
        let last = last.filter(|_| !is_one);
        let joined = |range: &Range<usize>, block: &Block, edges| {
            let text = blocks.text(range.clone()).trim_end_matches([' ', '\t']);
            self.pasted_text(block, text, edges, ending)
        };
        let paragraph = Block {
            kind: BlockKind::Paragraph,
            ..block.clone()
        };
        let after_first = first.map_or(0, |first| first.end);
        let before_last = last.map_or(blocks.section.text.len(), |last| last.start);
        let end_of_first = if is_one { end } else { Edge::Nothing };
        let first = first.map(|first| joined(first, block, [start, end_of_first]));
        let last = last.map(|last| joined(last, &paragraph, [Edge::Nothing, end]));
        Some(Parts {
            first: if let Some(first) = first {
                Some(first?)
            } else {
                None
            },
            last: if let Some(last) = last {
                Some(last?)
            } else {
                None
            },
            blocks: blocks.text(after_first..before_last).trim_matches('\n'),
            is_apart: end == Edge::Paragraph && blocks.last.is_some(),
        })
    }

    /// Splits a paragraph around some blocks.
    fn paste_between(
        &self,
        offset: usize,
        parts: &Parts<'_>,
        paste: Paste<'_>,
        formats: Formats,
    ) -> Option<Placed> {
        let index = self.block_at(offset);
        let own = self.blocks.get(index)?;
        let has_links = |part: &Option<Pasted>| part.as_ref().is_some_and(Pasted::has_links);
        let stop = stop_at(&self.inline(&(index..index + 1))?, offset, paste.mode)?;
        let splits_link =
            stop.link.is_some() && (has_links(&parts.first) || has_links(&parts.last));
        let paste = if splits_link {
            paste.in_hidden_mode()
        } else {
            paste
        };
        let (split, place) = self.split(offset, parts, paste, formats)?;
        if parts.blocks.is_empty() {
            return Some(split);
        }
        let below = split.section.block_at(place);
        // In faded mode, what's left of the second paragraph can be in other containers.
        let above = split.section.blocks.range(..below)?;
        let above = above.rev().find(|above| above.kind != BlockKind::Blank)?;
        let spot = Spot {
            range: place..place,
            gone: below..below,
            containers: above.containers.get(..own.containers.len())?.to_vec(),
            side: Side::Before,
        };
        let section = &split.section;
        let placed = section.with_blocks(&spot, parts.blocks, paste.ending, paste.mode)?;
        if parts.last.is_some() || parts.is_apart {
            placed.with_cursor_after(section, split.cursor)
        } else {
            Some(placed)
        }
    }

    /// Pastes blocks before the first text of a block, which the last of them can join.
    fn paste_above(
        &self,
        offset: usize,
        parts: &Parts<'_>,
        paste: Paste<'_>,
        formats: Formats,
    ) -> Option<Placed> {
        let own = self.blocks.get(self.block_at(offset))?;
        let mut placed = Placed::new(Self::new(self.text.clone()), offset);
        if let Some(last) = &parts.last {
            let mode = self.mode_for(own, paste.mode);
            placed = placed.with(Typed::Pasted(last), mode, Some(formats));
        }
        let section = &placed.section;
        let start = section.blocks.get(section.block_at(offset))?.source.start;
        // Only text can come right after the check box of a task, so other blocks go above that.
        let with_blocks = [offset, start].into_iter().find_map(|place| {
            let spot = section.spot_beside(place, Side::Before)?;
            section.with_blocks(&spot, parts.blocks, paste.ending, paste.mode)
        })?;
        if parts.last.is_some() || parts.is_apart {
            with_blocks.with_cursor_after(section, placed.cursor)
        } else {
            Some(with_blocks)
        }
    }

    /// Pastes blocks after the last text of a block, which the first of them can join, or in place
    /// of one without text.
    fn paste_below(
        &self,
        offset: usize,
        side: Side,
        parts: &Parts<'_>,
        paste: Paste<'_>,
        formats: Formats,
    ) -> Option<Placed> {
        let own = self.blocks.get(self.block_at(offset))?;
        let mode = self.mode_for(own, paste.mode);
        let mut placed = Placed::new(Self::new(self.text.clone()), offset);
        let mut side = side;
        if let Some(first) = &parts.first {
            placed = placed.with(Typed::Pasted(first), mode, Some(formats));
            side = Side::After;
        } else if side == Side::Alone {
            let letter = placed.with(Typed::Text("x"), mode, None);
            let sides = [letter.cursor.checked_sub(1)?, letter.cursor]
                .map(|place| letter.section.side_of(place, mode));
            // A letter can join text that a blank line seems to be apart from.
            if sides == [Some(Side::Before), Some(Side::After)] {
                placed = letter;
            } else {
                side = Side::After;
            }
        }
        let section = &placed.section;
        let mut spot = section.spot_beside(placed.cursor, side)?;
        let with_blocks =
            |spot: &Spot| section.with_blocks(spot, parts.blocks, paste.ending, paste.mode);
        with_blocks(&spot).or_else(|| {
            // A scene break right after a dash would be one with that, so it can't start an item.
            let item = spot
                .containers
                .pop_if(|own| side == Side::Alone && is_item(own))?;
            spot.range.start = item.source.start;
            with_blocks(&spot)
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
                    let marker = item.source.start;
                    let after = markdown::skip_item_marker(&self.text, marker, &item.kind);
                    // The lines below are indented as far as the item's text, so more spaces
                    // after the marker stay, or code would start with the difference.
                    let column = markdown::column(&self.text, marker)
                        + markdown::item_marker_width(&self.text, marker);
                    let spaces = self.text.get(after..).unwrap_or("");
                    let spaces = spaces.len() - spaces.trim_start_matches(' ').len();
                    let wanted = column.saturating_sub(markdown::column(&self.text, after));
                    after + spaces.min(wanted)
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
        let line_start = markdown::line_start(&self.text, range.start);
        let before = if spot.side == Side::After {
            apart.clone()
        } else if is_filled(spot.gone.start.checked_sub(1)) && !is_first {
            range.start = line_start;
            [&blank, ending, &lead].concat()
        } else if self.is_blank_between(line_start..range.start) && !is_first {
            // A tab can be wider than the indentation that the other lines get.
            range.start = line_start;
            lead.clone()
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
            let above = shapes(self.blocks.range(..spot.gone.start)?, false);
            let below = shapes(self.blocks.range(spot.gone.end..)?, false).map(|(kind, own)| {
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
            is_own_block: true,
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
        parts: &Parts<'_>,
        paste: Paste<'_>,
        formats: Formats,
    ) -> Option<(Placed, usize)> {
        if paste.mode == ViewMode::Faded {
            return self.split_in_source(offset, parts, paste.ending, formats);
        }
        let plan = |section: &Self, range: &Range<usize>| {
            let parts = [parts.first.as_ref(), parts.last.as_ref()];
            section.plan_to_split(range.start, parts, formats, paste.ending)
        };
        let split = self.write_plan(plan, &(offset..offset), Typed::Nothing, formats)?;
        let section = self.with_edits(&split.edits);
        let below = section.blocks.get(section.block_at(split.cursor))?;
        let place = section.after_lead(below.source.start, &below.containers);
        Some((Placed::new(section, split.cursor), place))
    }

    /// The same in faded mode, which leaves the rest of the source as it is.
    fn split_in_source(
        &self,
        offset: usize,
        parts: &Parts<'_>,
        ending: &str,
        formats: Formats,
    ) -> Option<(Placed, usize)> {
        let (first, last) = (parts.first.as_ref(), parts.last.as_ref());
        let index = self.block_at(offset);
        let block = self.blocks.get(index)?;
        let containers = &block.containers;
        let mut placed = Placed::new(Self::new(self.text.clone()), offset);
        if let Some(first) = first {
            placed = placed.with(Typed::Pasted(first), ViewMode::Faded, Some(formats));
        }
        let Placed {
            section, cursor, ..
        } = placed;
        let outside = section.outside_symbols(cursor);
        let is_kept = if outside < cursor { first } else { last };
        let place = if is_kept.is_some() { cursor } else { outside };
        let (close, open) = section.split_symbols(place, last.map_or("", |last| &last.text));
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
        // Markdown doesn't end formatting right after a space, so the space goes after the symbols.
        let text_end = section.text.get(..range.start)?;
        let text_end = text_end.trim_end_matches([' ', '\t']).len();
        let spaces_before = section
            .text
            .get(text_end..range.start)
            .filter(|_| !close.is_empty())
            .unwrap_or("");
        range.start -= spaces_before.len();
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
        let above = [&close, spaces_before, ending, &blank, ending, &lead].concat();
        let below = range.start + above.len();
        // The symbols that start the formatting again come after the spaces, and the cursor before.
        let start = if spaces.is_empty() {
            below + open.len()
        } else {
            below
        };
        let mut edits = Vec::new();
        let next = self.blocks.get(index + 1);
        let is_below = next.is_some_and(|next| next.kind != BlockKind::Blank);
        if matches!(block.kind, BlockKind::Heading(_)) && is_below && line_end < section.text.len()
        {
            // The text of a heading would go on in the line below it once it's a paragraph.
            edits.push((line_end..line_end, [ending, &blank].concat()));
        }
        let cursor = start + cursor.saturating_sub(place);
        let split = |last: &str| {
            let text = [&above, spaces, &open, last].concat();
            let edits = [vec![(range.clone(), text)], edits.clone()].concat();
            Placed::new(section.with_edits(&edits), cursor + last.len())
        };
        let Some(last) = last else {
            return Some((split(""), below));
        };
        // Beside a space, the symbols start nothing without the text after them.
        let whole = Some(split(&last.text)).filter(|whole| {
            let formats_at = |offset| whole.section.formats_at(offset, ViewMode::Faded);
            !open.is_empty() && cursor == start && formats_at(whole.cursor) == formats
        });
        let typed = || split("").with(Typed::Pasted(last), ViewMode::Faded, Some(formats));
        Some((whole.unwrap_or_else(typed), below))
    }

    /// Pastes list items among the ones of the list that a place is in.
    fn paste_among_items(
        &self,
        offset: usize,
        side: Side,
        blocks: &Blocks,
        paste: Paste<'_>,
    ) -> Option<Placed> {
        let items = self.paste_items(offset, side, blocks, paste);
        let items = items.or_else(|| {
            let (section, offset) = self.with_fences_beside(offset)?;
            section.paste_items(offset, side, blocks, paste)
        });
        // Some symbols can need a backslash, which only hidden mode adds.
        items.or_else(|| self.paste_items(offset, side, blocks, paste.in_hidden_mode()))
    }

    /// Pastes list items before the item that the text after a place is in, or in place of that if
    /// it's empty. What comes after them goes right below, in what the list is in.
    fn paste_items(
        &self,
        offset: usize,
        side: Side,
        blocks: &Blocks,
        paste: Paste<'_>,
    ) -> Option<Placed> {
        let (section, index, is_new) = self.item_after(offset, side, paste)?;
        let block = section.blocks.get(index)?;
        let (item, outer) = block.containers.split_last()?;
        let (items, rest) = blocks.items();
        let rest = rest.trim_matches('\n');
        let marker = item.source.start;
        let list = ListMarker::of(section.text.get(marker..)?)?;
        let new_list = blocks.section.text.trim_start_matches([' ', '\t']);
        let new_list = ListMarker::of(new_list).filter(|_| paste.is_new_list);
        let list = new_list.unwrap_or(list);
        let apart = [paste.ending, &section.blank_line(outer), paste.ending].concat();
        let between = if section.is_loose_at(index) {
            &apart
        } else {
            paste.ending
        };
        let lead = section.item_lead(marker, outer);
        let texts = (0..).zip(&items).map(|(place, item): (u64, &Item)| {
            let marker = list.text(place) + " ";
            let lead = [lead.as_str(), &" ".repeat(marker.len())].concat();
            marker + &with_lead(&item.lines.join("\n"), &lead, paste.ending)
        });
        let texts: Vec<String> = texts.collect();
        let mut text = texts.join(&[between, &lead].concat());
        if !rest.is_empty() {
            let lead = section.indentation(outer);
            text.extend([apart.as_str(), &lead]);
            text.push_str(&with_lead(rest, &lead, paste.ending));
        }

        let below = section.blocks.get(section.next_shown(index + 1));
        let holds_more = below.is_some_and(|below| below.containers.contains(item));
        // What's below in the item can't stay in one that's above the rest of the paste.
        let stays_below = !rest.is_empty() && holds_more && section.is_empty_marker(index);
        let is_gone = section.is_empty_marker(index) && !stays_below;
        let pasted = pasted_items(blocks, &items, &list, outer);
        let first_below = index + usize::from(is_gone || stays_below);
        let above = shapes(section.blocks.range(..index)?, false);
        let below = shapes(section.blocks.range(first_below..)?, false);
        // What was nested in the empty item is in the last new one.
        let last = pasted.iter().rev().find_map(|(_, own)| {
            let own = own.get(outer.len())?;
            is_item(&own.1).then(|| own.clone())
        });
        let gone = (false, item.clone());
        let below = below.map(|(kind, own)| {
            let own = own.into_iter().map(|own| match &last {
                Some(last) if is_gone && own == gone => last.clone(),
                _ => own,
            });
            (kind, own.collect())
        });
        let wanted: Vec<Shape> = above.chain(pasted.iter().cloned()).chain(below).collect();

        let cursor = marker + text.len();
        let place =
            |range, text: &str| section.placed(range, text.into(), cursor, &wanted, paste.mode);
        if is_gone {
            let end = block.source.end;
            let ends = section.ends_above(end, section.start_of_next(index + 1))?;
            let blank_lines = section.blank_lines_below(index, !rest.is_empty(), paste.ending);
            let mut ways = ends
                .iter()
                .flat_map(|end| blank_lines.iter().map(move |blank| (end, blank)));
            return ways.find_map(|((end, between), blank)| {
                place(marker..*end, &[text.as_str(), blank, between].concat())
            });
        }
        let next = section.text.get(marker..)?;
        let next_marker = ListMarker::of(next)?;
        let marker_end = marker + next_marker.length;
        let next_marker = if is_new {
            next_marker.text(u64::try_from(items.len()).ok()?)
        } else {
            next.get(..next_marker.length)?.into()
        };
        text.push_str(if rest.is_empty() { between } else { &apart });
        text.extend([lead, next_marker]);
        let end = if stays_below {
            text.push(' ');
            markdown::skip_spaces(&section.text, section.start_of_next(index + 1))
        } else {
            marker_end
        };
        place(marker..end, &text)
    }

    /// The section with the text after a place in an item of its own, which block that is, and
    /// whether the item is a new one.
    fn item_after(
        &self,
        offset: usize,
        side: Side,
        paste: Paste<'_>,
    ) -> Option<(Self, usize, bool)> {
        let own = self.blocks.get(self.block_at(offset))?.containers.last()?;
        let is_first = self.starts_item(self.block_at(offset), own);
        let is_new = !is_first || !matches!(side, Side::Before | Side::Alone);
        let mut section = Self::new(self.text.clone());
        let mut cursor = offset;
        if is_new {
            section.line = self.line;
            let line = section.end_line(offset, paste.ending, paste.mode, paste.formats, false);
            section = section.with_edits(&line.edits);
            cursor = line.cursor;
        }
        let index = section.block_at(cursor);
        let item = section.blocks.get(index)?.containers.last()?;
        let is_start = is_item(item) && section.starts_item(index, item);
        is_start.then_some((section, index, is_new))
    }

    /// The blank lines to try below items that take the place of an empty one.
    fn blank_lines_below(&self, index: usize, has_rest: bool, ending: &str) -> Vec<String> {
        let below = self.blocks.get(index + 1);
        let Some(below) = below.filter(|below| below.kind != BlockKind::Blank) else {
            return vec![String::new()];
        };
        let outer = self
            .blocks
            .get(index)
            .map_or(&[][..], |block| &block.containers);
        let outer = outer.split_last().map_or(&[][..], |(_, outer)| outer);
        let blank_line = [ending, &self.blank_line(outer)].concat();
        let joins_text = below.kind == BlockKind::Paragraph && !self.has_marker_at(index + 1);
        if joins_text || has_rest {
            vec![blank_line]
        } else {
            // Symbols right below text can make a heading of it.
            vec![String::new(), blank_line]
        }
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
