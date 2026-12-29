use std::{
    borrow::Cow,
    ops::Range,
    sync::{Arc, OnceLock},
};

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::{
    ViewBlock,
    block_list::{Group, Placed},
};

/// Formatting that a command can turn on and off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Bold,
    Italic,
    Strikethrough,
    Code,
}

impl Format {
    pub const ALL: [Self; 4] = [Self::Bold, Self::Italic, Self::Strikethrough, Self::Code];

    fn bit(self) -> u8 {
        match self {
            Self::Bold => 1,
            Self::Italic => 2,
            Self::Strikethrough => 4,
            Self::Code => 8,
        }
    }
}

/// A set of formats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Formats(u8);

impl Formats {
    pub fn contains(self, format: Format) -> bool {
        self.0 & format.bit() != 0
    }

    #[must_use]
    pub fn with(self, format: Format) -> Self {
        Self(self.0 | format.bit())
    }

    #[must_use]
    pub fn without(self, format: Format) -> Self {
        Self(self.0 & !format.bit())
    }

    #[must_use]
    pub(crate) fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub(crate) fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub(crate) fn without_all(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub(crate) fn count(self) -> u32 {
        self.0.count_ones()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    Default,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph,
    /// From 1 to 6.
    Heading(u8),
    Code {
        language: String,
    },
    /// The header is row 0.
    TableCell {
        row: usize,
        column: usize,
        alignment: Alignment,
    },
    /// The line under a table's header. It's in the view only when symbols show.
    TableRule,
    SceneBreak,
    /// A line with nothing on it.
    Blank,
    /// Frontmatter.
    Properties,
    /// Markdown that shows as its source, such as raw HTML or the address a link refers to.
    Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ContainerKind {
    Quote,
    Item {
        /// The number to show, or `None` for a bullet.
        number: Option<u64>,
        /// Whether a to-do item is done, or `None` if it isn't one.
        done: Option<bool>,
    },
    Footnote {
        label: String,
    },
    Table,
}

/// A quote, list item, footnote or table that a block is inside.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Container {
    pub kind: ContainerKind,
    /// Two blocks are in the same container only if this is the same too.
    pub source: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub address: String,
    pub title: String,
}

/// Where a link like `[this]` or `[this][label]` gets its address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reference {
    pub label: String,
    /// The index of the definition among all that the section uses.
    pub definition: usize,
}

/// A line like `[label]: address "title"`. If several have the same label, only the first counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Definition {
    pub label: String,
    pub address: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunKind {
    /// Text that spelling, quotes and writing checks can read.
    Prose,
    /// Code, frontmatter, an address, or markdown that shows as its source.
    Literal,
    /// Markdown symbols, which only faded mode shows.
    Symbol,
    /// One character stands for the whole image.
    Image {
        address: String,
        description: String,
    },
    /// The text is the footnote's label.
    FootnoteReference,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// The source itself.
    Text,
    /// This text in place of the source.
    Replaced(String),
    Symbol,
    /// The symbols that start one of the block's nodes.
    Open(usize),
    /// The symbols that end one of the block's nodes.
    Close(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub source: Range<usize>,
    pub shown: Shown,
    pub kind: RunKind,
    pub formats: Formats,
    pub link: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NodeKind {
    Format(Format),
    Link,
    /// Raw HTML, math or a bare address. Symbols inside one mean nothing.
    Literal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    pub kind: NodeKind,
    pub link: Option<usize>,
}

/// The spans of all blocks cover the source in order, except for the line breaks between blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub kind: BlockKind,
    /// From the outside in.
    pub containers: Vec<Container>,
    pub source: Range<usize>,
    /// The source without the symbols that start and end the block, such as a heading's `#`.
    pub content: Range<usize>,
    pub spans: Vec<Span>,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    /// One for each link, or `None` if the link has its own address.
    pub references: Vec<Option<Reference>>,
}

impl Placed for Block {
    type About = Contents;

    fn moved(&self, by: usize) -> Self {
        let place = |range: &Range<usize>| moved(range, by);
        let containers = self.containers.iter().map(|container| Container {
            kind: container.kind.clone(),
            source: place(&container.source),
        });
        let spans = self.spans.iter().map(|span| Span {
            source: place(&span.source),
            ..span.clone()
        });
        Self {
            containers: containers.collect(),
            source: place(&self.source),
            content: place(&self.content),
            spans: spans.collect(),
            ..self.clone()
        }
    }
}

/// A place that's some bytes further on. The number wraps around for one further back.
pub(crate) fn moved(range: &Range<usize>, by: usize) -> Range<usize> {
    range.start.wrapping_add(by)..range.end.wrapping_add(by)
}

/// What a group of blocks has that the rest of the section can depend on.
#[derive(Debug, Default)]
pub(crate) struct Contents {
    /// The label of each footnote in the group.
    pub footnotes: Vec<String>,
    /// How many bytes of addresses and titles its links get from definitions. The parser stops
    /// making links of references once a text has too many.
    pub referred: usize,
    /// What the group looks like in each mode, once a view has it.
    pub hidden: OnceLock<Arc<Group<ViewBlock>>>,
    pub faded: OnceLock<Arc<Group<ViewBlock>>>,
}

impl Block {
    /// Whether the content is text that can hold bold, links and so on.
    pub fn holds_formatting(&self) -> bool {
        matches!(
            self.kind,
            BlockKind::Paragraph
                | BlockKind::Heading(_)
                | BlockKind::TableCell { .. }
                | BlockKind::Blank
        )
    }
}

const IMAGE: &str = "\u{fffc}";

#[cfg(test)]
thread_local! {
    /// How many bytes each call of the parser got on this thread.
    pub(crate) static PARSED: std::cell::RefCell<Vec<usize>> = std::cell::RefCell::default();
}

/// What the rest of a section has that changes how a part of it reads.
#[derive(Default)]
pub(crate) struct Surroundings<'a> {
    /// Every definition that the section uses.
    pub definitions: &'a [Definition],
    /// Which of them are in the part.
    pub own_definitions: Range<usize>,
    /// The labels of the footnotes outside the part.
    pub footnotes: Vec<&'a str>,
}

/// What the parser finds in a section or a part of it.
#[derive(Default)]
pub(crate) struct Reading {
    /// The first one starts where the part does.
    pub groups: Vec<Group<Block>>,
    /// The definitions in the part that the section uses, in order, and where they are.
    pub definitions: Vec<(Definition, Range<usize>)>,
}

/// Reads a part of a section, which has to start and end where a group of blocks does. The
/// frontmatter ends at `base`, or that's 0 if there's none.
///
/// Returns `None` if the part's end or its surroundings don't read as they should.
pub(crate) fn read(
    text: &str,
    part: Range<usize>,
    base: usize,
    surroundings: &Surroundings<'_>,
) -> Option<Reading> {
    let start = part.start.max(base);
    let own = text.get(start..part.end)?;
    let (lead, trail) = surroundings.around(own);
    let is_alone = lead.is_empty() && trail.is_empty();
    // A part after others starts below a blank line.
    let has_line = is_alone && start > base;
    let source = if is_alone {
        Cow::Borrowed(text.get(start - usize::from(has_line)..part.end)?)
    } else {
        Cow::Owned([&lead, own, &trail].concat())
    };
    let own_start = if has_line { 1 } else { lead.len() };
    let own_end = own_start + own.len();
    let in_section = |offset: usize| (offset.min(own_end) + start).checked_sub(own_start);
    #[cfg(test)]
    PARSED.with_borrow_mut(|parsed| parsed.push(source.len()));

    let mut builder = Builder {
        text: text.get(..part.end)?,
        blocks: Vec::new(),
        containers: Vec::new(),
        every_container: Vec::new(),
        list_numbers: Vec::new(),
        leaf: None,
        table: Table::default(),
        reference: None,
    };
    if part.start < base {
        builder.properties(0..base);
    }
    // The parser would treat a scene break as the start of frontmatter anywhere in the draft.
    let parsed = with_line_feeds(&source);
    let is_changed = matches!(parsed, Cow::Owned(_));
    let mut events = Parser::new_ext(&parsed, options()).into_offset_iter();
    let mut definitions = Vec::new();
    if source.contains('[') {
        for (label, definition) in events.reference_definitions().iter() {
            if (own_start..own_end).contains(&definition.span.start) {
                let place = in_section(definition.span.start)?..in_section(definition.span.end)?;
                let definition = Definition {
                    label: label.into(),
                    address: definition.dest.to_string(),
                    title: definition.title.as_deref().unwrap_or_default().into(),
                };
                definitions.push((definition, place));
            }
        }
        definitions.sort_by_key(|(_, place)| place.start);
        let definitions = events.reference_definitions();
        let is_known = |(index, definition): (usize, &Definition)| {
            let found = definitions.get(&definition.label);
            found.is_some_and(|found| {
                let is_own = (own_start..own_end).contains(&found.span.start);
                !is_own && found.dest.parse() == Ok(index)
            })
        };
        if !surroundings.outer_definitions().all(is_known) {
            return None;
        }
    }

    let footnotes = surroundings.footnotes.iter();
    let mut footnotes = footnotes.filter(|_| own.contains("[^"));
    let mut starts = vec![part.start];
    let mut contents = vec![Contents::default()];
    let mut depth = 0_usize;
    let mut has_started = lead.is_empty();
    let mut charged = 0;
    while let Some((mut event, range)) = events.next() {
        let is_start = matches!(event, Event::Start(_));
        let is_outermost = depth == 0;
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        has_started |= is_outermost && range.start >= own_start;
        if !has_started {
            if let Event::Start(Tag::FootnoteDefinition(label)) = &event
                && footnotes.next().copied() != Some(&**label)
            {
                return None;
            }
            continue;
        }
        let place = in_section(range.start)?..in_section(range.end)?;
        if is_outermost && (is_start || matches!(event, Event::Rule)) {
            if range.start >= own_end {
                break;
            }
            let last = starts.last().copied().unwrap_or_default();
            let group = group_start(text, place.start).filter(|group| *group > last);
            if let Some(group) = group {
                starts.push(group);
                contents.push(Contents::default());
            }
        }
        let contents = contents.last_mut()?;
        match &mut event {
            Event::Start(Tag::FootnoteDefinition(label)) => {
                contents.footnotes.push(label.to_string());
            }
            Event::Start(
                Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }
                | Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                },
            ) if is_reference(*link_type) => {
                charged += dest_url.len() + title.len();
                let found = events.reference_definitions().get(id)?;
                let index = if (own_start..own_end).contains(&found.span.start) {
                    let start = in_section(found.span.start)?;
                    let own = definitions.partition_point(|(_, place)| place.start < start);
                    surroundings.own_definitions.start + own
                } else {
                    let index: usize = found.dest.parse().ok()?;
                    let definition = surroundings.definitions.get(index)?;
                    *dest_url = definition.address.clone().into();
                    *title = definition.title.clone().into();
                    index
                };
                contents.referred += dest_url.len() + title.len();
                builder.reference = Some(Reference {
                    label: id.to_string(),
                    definition: index,
                });
            }
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) => builder.reference = None,
            Event::Text(shown)
            | Event::Code(shown)
            | Event::Html(shown)
            | Event::InlineHtml(shown)
                if is_changed && parsed.get(range.clone()) == Some(&**shown) =>
            {
                *shown = source.get(range.clone())?.to_string().into();
            }
            _ => {}
        }
        builder.event(event, place);
    }
    let is_part = part != (0..text.len());
    if footnotes.next().is_some() || is_part && charged >= most_referred(source.len()) {
        return None;
    }
    builder.finish_leaf();
    let blocks = fill_lines(
        builder.text,
        part.start,
        builder.blocks,
        &builder.every_container,
    );
    let mut blocks = blocks.into_iter().peekable();
    let ends = starts.iter().skip(1).copied().chain([usize::MAX]);
    let groups = starts.iter().zip(ends).zip(contents);
    let groups = groups.map(|((start, end), about)| Group {
        start: *start,
        blocks: std::iter::from_fn(|| blocks.next_if(|block| block.source.start < end)).collect(),
        about,
    });
    Some(Reading {
        groups: groups.collect(),
        definitions,
    })
}

impl Surroundings<'_> {
    fn outer_definitions(&self) -> impl Iterator<Item = (usize, &Definition)> {
        let definitions = self.definitions.iter().enumerate();
        definitions.filter(|(index, _)| !self.own_definitions.contains(index))
    }

    /// Markdown to put before and after a part, so that its references find what they refer to. The
    /// index of a definition stands for its address.
    fn around(&self, own: &str) -> (String, String) {
        let (mut lead, mut trail) = (String::new(), String::new());
        if own.contains("[^") {
            for label in &self.footnotes {
                lead.push_str(&format!("[^{label}]: x\n\n"));
            }
        }
        if own.contains('[') {
            for (index, definition) in self.outer_definitions() {
                let is_above = index < self.own_definitions.start;
                let side = if is_above { &mut lead } else { &mut trail };
                side.push_str(&format!("[{}]: {index}\n", definition.label));
            }
        }
        if !lead.is_empty() {
            lead = ["***\n\n", &lead, "\n***\n\n"].concat();
        }
        (lead, trail)
    }
}

/// Where the line starts that something outside all containers starts on, if a group of blocks can
/// start there.
///
/// What's above and what's below such a place don't change how the other reads, apart from what
/// [`Surroundings`] has:
///
/// - The parser goes through a text from start to end. Below a blank line, at a block that's in no
///   container, it has closed everything above.
/// - Whatever it looks ahead for in what's above, such as the end of a link's label, has to come
///   before a blank line. What can go on below one is still open then, so the block wouldn't be
///   outside all containers.
/// - The line can't start with `[`. The parser reports a footnote inside another one as if it were
///   outside, though it reads differently by itself.
fn group_start(text: &str, offset: usize) -> Option<usize> {
    let rest = text.get(offset..)?;
    let mark = offset + rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
    let above = text.get(..mark)?;
    let start = above.rfind('\n')? + 1;
    let before = above.get(..start - 1)?;
    let last_line = before.get(before.rfind('\n').map_or(0, |line_break| line_break + 1)..)?;
    let line = text.get(mark..line_end(text, mark))?;
    let is_group = is_blank(last_line)
        && above.get(start..).is_some_and(is_only_spaces)
        && !line.starts_with('[');
    is_group.then_some(start)
}

/// How many bytes of addresses and titles the parser puts in place of references in a text of some
/// length, before it leaves the rest as text.
pub(crate) fn most_referred(length: usize) -> usize {
    length.max(100_000)
}

fn is_reference(link_type: LinkType) -> bool {
    matches!(
        link_type,
        LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut
    )
}

/// Whether a text could start with frontmatter, going by its first two lines.
pub(crate) fn can_have_frontmatter(text: &str) -> bool {
    let mut lines = text.split('\n');
    let first = lines.next().and_then(|first| first.strip_prefix("---"));
    let is_space = |character: char| character.is_ascii_whitespace();
    first.is_some_and(|first| first.chars().all(is_space))
        && lines.next().is_some_and(|second| !is_blank(second))
}

/// Whether some text is a link between `<` and `>`, as a web or mail address is.
pub(crate) fn is_address(text: &str) -> bool {
    let text = ["<", text, ">"].concat();
    let is_link = |(event, range): (Event<'_>, Range<usize>)| {
        matches!(event, Event::Start(Tag::Link { .. })) && range == (0..text.len())
    };
    Parser::new(&text).into_offset_iter().any(is_link)
}

/// Whether some markdown has a definition for the links with a label.
pub(crate) fn defines(text: &str, label: &str) -> bool {
    #[cfg(test)]
    PARSED.with_borrow_mut(|parsed| parsed.push(text.len()));
    let base = frontmatter(text).map_or(0, |frontmatter| frontmatter.end);
    let text = with_line_feeds(text.get(base..).unwrap_or(""));
    let parser = Parser::new_ext(&text, options());
    parser.reference_definitions().get(label).is_some()
}

/// The same text with a line feed in place of each carriage return that isn't followed by one.
/// The parser doesn't always take a lone carriage return for a line ending, as CommonMark does,
/// and can drop the line after it: https://github.com/pulldown-cmark/pulldown-cmark/issues/1202
/// and https://github.com/pulldown-cmark/pulldown-cmark/issues/1056. Both are one byte, so the
/// parser's offsets still fit the text, but text it reports has line feeds in their place.
pub(crate) fn with_line_feeds(text: &str) -> Cow<'_, str> {
    let is_lone = |(index, character): &(usize, char)| {
        *character == '\r' && byte(text, index + 1) != Some(b'\n')
    };
    if !text.char_indices().any(|place| is_lone(&place)) {
        return Cow::Borrowed(text);
    }
    let characters = text
        .char_indices()
        .map(|place| if is_lone(&place) { '\n' } else { place.1 });
    Cow::Owned(characters.collect())
}

pub(crate) fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
}

/// Whether the parser counts a character as punctuation when it decides which symbols can open or
/// close. Its table isn't public.
pub(crate) fn is_punctuation(character: char) -> bool {
    if character.is_ascii() {
        return character.is_ascii_punctuation();
    }
    // A star between a letter and punctuation can't open.
    let text = format!("a*{character}a*");
    !Parser::new(&text).any(|event| matches!(event, Event::Start(Tag::Emphasis)))
}

pub(crate) fn frontmatter(text: &str) -> Option<Range<usize>> {
    if !can_have_frontmatter(text) {
        return None;
    }
    #[cfg(test)]
    PARSED.with_borrow_mut(|parsed| parsed.push(text.len()));
    let options = options() | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let text = with_line_feeds(text);
    let (event, range) = Parser::new_ext(&text, options).into_offset_iter().next()?;
    (matches!(event, Event::Start(Tag::MetadataBlock(_))) && range.start == 0).then_some(range)
}

/// The length of the line break that starts at an offset, or 0.
pub(crate) fn line_break(text: &str, offset: usize) -> usize {
    match text.as_bytes().get(offset..) {
        Some([b'\r', b'\n', ..]) => 2,
        Some([b'\r' | b'\n', ..]) => 1,
        _ => 0,
    }
}

pub(crate) fn line_start(text: &str, offset: usize) -> usize {
    text.get(..offset)
        .and_then(|before| before.rfind(['\n', '\r']))
        .map_or(0, |line_break| line_break + 1)
}

/// The end of a line, before its line break.
pub(crate) fn line_end(text: &str, offset: usize) -> usize {
    text.get(offset..)
        .and_then(|after| after.find(['\n', '\r']))
        .map_or(text.len(), |length| offset + length)
}

fn without_line_break(text: &str, range: &Range<usize>) -> usize {
    let line = text.get(range.clone()).unwrap_or("");
    let length = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix(['\n', '\r']))
        .map_or(line.len(), str::len);
    range.start + length
}

/// The end of a link or image like `[this][]`. The parser leaves the `[]` out of its range.
fn after_empty_label(text: &str, end: usize) -> usize {
    let after = text.get(end..).unwrap_or("");
    end + if after.starts_with("[]") { 2 } else { 0 }
}

pub(crate) fn skip_spaces(text: &str, offset: usize) -> usize {
    let after = text.get(offset..).unwrap_or("");
    offset + (after.len() - after.trim_start_matches([' ', '\t']).len())
}

/// Whether markdown reads some text as nothing. Other spaces, such as an em space, are text.
pub(crate) fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|character| matches!(character, ' ' | '\t' | '\n' | '\r'))
}

fn byte(text: &str, offset: usize) -> Option<u8> {
    text.as_bytes().get(offset).copied()
}

fn is_only_spaces(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
}

fn is_indented(containers: &[Container]) -> bool {
    containers
        .iter()
        .any(|container| !matches!(container.kind, ContainerKind::Quote | ContainerKind::Table))
}

/// Skips a quote's `>` and the space after it.
fn skip_quote_marker(text: &str, offset: usize) -> Option<usize> {
    let marker = skip_spaces(text, offset);
    if byte(text, marker) != Some(b'>') {
        return None;
    }
    let after = marker + 1;
    let has_space = matches!(byte(text, after), Some(b' ' | b'\t'));
    Some(after + usize::from(has_space))
}

/// How long the start of a line is up to and including its last quote mark, out of so many.
pub(crate) fn after_quotes(line: &str, quotes: usize) -> usize {
    let marks = line.char_indices();
    let marks = marks.take_while(|(_, character)| matches!(character, ' ' | '\t' | '>'));
    let marks = marks
        .filter(|(_, character)| *character == '>')
        .take(quotes);
    marks.last().map_or(0, |(index, _)| index + 1)
}

/// Skips the quote markers and list indentation that start a later line of a block.
pub(crate) fn skip_line_prefix(text: &str, line_start: usize, containers: &[Container]) -> usize {
    let mut offset = line_start;
    for container in containers {
        match container.kind {
            ContainerKind::Quote => match skip_quote_marker(text, offset) {
                Some(after) => offset = after,
                None => break,
            },
            ContainerKind::Item { .. } | ContainerKind::Footnote { .. } => {
                offset = skip_spaces(text, offset);
            }
            ContainerKind::Table => {}
        }
    }
    if is_indented(containers) {
        offset = skip_spaces(text, offset);
    }
    offset
}

#[derive(Default)]
struct Table {
    alignments: Vec<Alignment>,
    row: usize,
    cells: Vec<Leaf>,
}

/// A block whose text is still being read.
struct Leaf {
    kind: BlockKind,
    /// The text of a tight list item has no paragraph of its own.
    is_implicit: bool,
    range: Range<usize>,
    spans: Vec<Span>,
    nodes: Vec<Node>,
    open_nodes: Vec<usize>,
    links: Vec<Link>,
    references: Vec<Option<Reference>>,
    /// The end of the last thing the parser reported.
    read_to: usize,
    image: Option<Image>,
}

struct Image {
    depth: usize,
    range: Range<usize>,
    address: String,
    description: String,
}

impl Leaf {
    fn new(kind: BlockKind, range: Range<usize>) -> Self {
        Self {
            kind,
            is_implicit: false,
            read_to: range.start,
            range,
            spans: Vec::new(),
            nodes: Vec::new(),
            open_nodes: Vec::new(),
            links: Vec::new(),
            references: Vec::new(),
            image: None,
        }
    }

    fn formats(&self) -> Formats {
        self.open_nodes
            .iter()
            .filter_map(|node| self.nodes.get(*node))
            .fold(Formats::default(), |formats, node| match node.kind {
                NodeKind::Format(format) => formats.with(format),
                _ => formats,
            })
    }

    fn link(&self) -> Option<usize> {
        self.open_nodes
            .iter()
            .rev()
            .find_map(|node| self.nodes.get(*node)?.link)
    }

    fn push(&mut self, source: Range<usize>, shown: Shown, kind: RunKind) {
        self.read_to = self.read_to.max(source.end);
        self.spans.push(Span {
            source,
            shown,
            kind,
            formats: self.formats(),
            link: self.link(),
        });
    }

    fn open(&mut self, kind: NodeKind, symbols: Range<usize>, link: Option<Link>) {
        let node = self.nodes.len();
        let link = link.map(|link| {
            self.links.push(link);
            self.links.len() - 1
        });
        self.nodes.push(Node { kind, link });
        self.open_nodes.push(node);
        self.push(symbols, Shown::Open(node), RunKind::Symbol);
    }

    fn close(&mut self, symbols: Range<usize>) {
        if let Some(node) = self.open_nodes.pop() {
            self.push(symbols, Shown::Close(node), RunKind::Symbol);
        }
    }

    /// Adds text that can cross lines, without the symbols that start each line.
    fn push_lines(&mut self, text: &str, range: Range<usize>, containers: &[Container]) {
        let mut offset = range.start;
        while offset < range.end {
            let end = line_end(text, offset).min(range.end);
            if offset < end {
                self.push(offset..end, Shown::Text, RunKind::Literal);
            }
            let after = (end + line_break(text, end)).min(range.end);
            if end < after {
                self.push_line_break(text, end..after, RunKind::Literal);
                let start = skip_line_prefix(text, after, containers).min(range.end);
                if after < start {
                    self.push(after..start, Shown::Symbol, RunKind::Symbol);
                }
                offset = start;
            } else {
                offset = end;
            }
        }
    }

    fn push_line_break(&mut self, text: &str, range: Range<usize>, kind: RunKind) {
        let shown = if text.get(range.clone()) == Some("\n") {
            Shown::Text
        } else {
            Shown::Replaced("\n".into())
        };
        self.push(range, shown, kind);
    }

    fn literal(&mut self, text: &str, range: Range<usize>, containers: &[Container]) {
        self.open(NodeKind::Literal, range.start..range.start, None);
        self.push_lines(text, range.clone(), containers);
        self.close(range.end..range.end);
    }

    /// `shown` is the code as the parser reports it.
    fn code(&mut self, text: &str, shown: &str, range: Range<usize>, containers: &[Container]) {
        let source = text.get(range.clone()).unwrap_or("");
        let ticks = source.len() - source.trim_start_matches('`').len();
        let mut inner = range.start + ticks..range.end.saturating_sub(ticks);
        let has_text = shown.bytes().any(|byte| byte != b' ');
        if has_text && let Some(unpadded) = without_padding(text, &inner, containers) {
            inner = unpadded;
        }
        self.open(
            NodeKind::Format(Format::Code),
            range.start..inner.start,
            None,
        );
        if matches!(self.kind, BlockKind::TableCell { .. }) {
            let mut start = inner.start;
            let content = text.get(inner.clone()).unwrap_or("");
            for (escape, _) in content.match_indices("\\|") {
                let escape = inner.start + escape;
                self.push_lines(text, start..escape, containers);
                self.push(escape..escape + 1, Shown::Symbol, RunKind::Symbol);
                start = escape + 1;
            }
            self.push_lines(text, start..inner.end, containers);
        } else {
            self.push_lines(text, inner.clone(), containers);
        }
        self.close(inner.end..range.end);
    }
}

/// Leaves out the one space or line break at each end that inline code drops.
fn without_padding(
    text: &str,
    code: &Range<usize>,
    containers: &[Container],
) -> Option<Range<usize>> {
    let break_length = line_break(text, code.start);
    let start = if break_length > 0 {
        skip_line_prefix(text, code.start + break_length, containers)
    } else if byte(text, code.start) == Some(b' ') {
        code.start + 1
    } else {
        return None;
    };
    let last_line = line_start(text, code.end);
    let has_only_prefix =
        code.start < last_line && skip_line_prefix(text, last_line, containers) >= code.end;
    let end = if has_only_prefix {
        without_line_break(text, &(code.start..last_line))
    } else if text.get(code.clone())?.ends_with(' ') {
        code.end - 1
    } else {
        return None;
    };
    (start <= end).then_some(start..end)
}

struct Builder<'a> {
    text: &'a str,
    blocks: Vec<Block>,
    containers: Vec<Container>,
    every_container: Vec<Container>,
    list_numbers: Vec<Option<u64>>,
    leaf: Option<Leaf>,
    table: Table,
    /// For the link that starts next.
    reference: Option<Reference>,
}

impl Builder<'_> {
    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        if let Some(leaf) = &mut self.leaf
            && let Some(image) = &mut leaf.image
        {
            match event {
                Event::Start(Tag::Image { .. }) => image.depth += 1,
                Event::End(TagEnd::Image) if image.depth == 0 => {
                    if let Some(image) = leaf.image.take() {
                        leaf.push(
                            image.range,
                            Shown::Replaced(IMAGE.into()),
                            RunKind::Image {
                                address: image.address,
                                description: image.description,
                            },
                        );
                    }
                }
                Event::End(TagEnd::Image) => image.depth -= 1,
                Event::Text(text) | Event::Code(text) => image.description.push_str(&text),
                _ => {}
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range),
            Event::Text(text) => self.push_text(&text, range),
            Event::Code(code) => {
                let (text, containers) = (self.text, self.containers.clone());
                self.leaf(&range).code(text, &code, range, &containers);
            }
            Event::InlineMath(_) | Event::DisplayMath(_) | Event::InlineHtml(_) => {
                let (text, containers) = (self.text, self.containers.clone());
                self.leaf(&range).literal(text, range, &containers);
            }
            Event::FootnoteReference(label) => self.leaf(&range).push(
                range,
                Shown::Replaced(label.into_string()),
                RunKind::FootnoteReference,
            ),
            Event::SoftBreak | Event::HardBreak => {
                let leaf = self.leaf(&range);
                leaf.read_to = leaf.read_to.max(range.end);
            }
            Event::Rule => {
                self.finish_leaf();
                let source = line_start(self.text, range.start)
                    ..line_end(self.text, without_line_break(self.text, &range));
                self.blocks.push(symbol_block(source, &self.containers));
            }
            Event::TaskListMarker(is_done) => {
                if let Some(Container {
                    kind: ContainerKind::Item { done, .. },
                    source,
                }) = self.containers.last_mut()
                {
                    *done = Some(is_done);
                    let source = source.clone();
                    let item = self
                        .every_container
                        .iter_mut()
                        .rev()
                        .find(|container| container.source == source);
                    if let Some(Container {
                        kind: ContainerKind::Item { done, .. },
                        ..
                    }) = item
                    {
                        *done = Some(is_done);
                    }
                }
            }
            Event::Html(_) => {}
        }
    }

    /// The block being read, which starts here if a tight list item has none yet.
    fn leaf(&mut self, range: &Range<usize>) -> &mut Leaf {
        self.leaf.get_or_insert_with(|| Leaf {
            is_implicit: true,
            ..Leaf::new(BlockKind::Paragraph, range.clone())
        })
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        let first = |length: usize| range.start..range.start + length;
        match tag {
            Tag::Emphasis => {
                self.leaf(&range)
                    .open(NodeKind::Format(Format::Italic), first(1), None);
            }
            Tag::Strong => {
                self.leaf(&range)
                    .open(NodeKind::Format(Format::Bold), first(2), None);
            }
            Tag::Strikethrough => {
                let length = self.strikethrough_length(&range);
                self.leaf(&range).open(
                    NodeKind::Format(Format::Strikethrough),
                    first(length),
                    None,
                );
            }
            Tag::Link {
                link_type,
                dest_url,
                title,
                ..
            } => {
                let kind = match link_type {
                    LinkType::Autolink | LinkType::Email => NodeKind::Literal,
                    _ => NodeKind::Link,
                };
                let link = Link {
                    address: dest_url.into_string(),
                    title: title.into_string(),
                };
                let reference = self.reference.take();
                let leaf = self.leaf(&range);
                leaf.references.push(reference);
                leaf.open(kind, first(1), Some(link));
            }
            Tag::Image {
                link_type,
                dest_url,
                ..
            } => {
                let end = match link_type {
                    LinkType::Collapsed => after_empty_label(self.text, range.end),
                    _ => range.end,
                };
                self.leaf(&range).image = Some(Image {
                    depth: 0,
                    range: range.start..end,
                    address: dest_url.into_string(),
                    description: String::new(),
                });
            }
            Tag::Paragraph => self.start_leaf(BlockKind::Paragraph, range),
            Tag::Heading { level, .. } => {
                self.start_leaf(BlockKind::Heading(level as u8), range);
            }
            Tag::CodeBlock(kind) => {
                let language = match kind {
                    CodeBlockKind::Fenced(language) => language.into_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.start_leaf(BlockKind::Code { language }, range);
            }
            Tag::HtmlBlock => {
                self.finish_leaf();
                let end = line_end(self.text, without_line_break(self.text, &range));
                self.push_source_lines(line_start(self.text, range.start)..end);
            }
            Tag::BlockQuote(_) => self.start_container(ContainerKind::Quote, range),
            Tag::List(number) => {
                self.finish_leaf();
                self.list_numbers.push(number);
            }
            Tag::Item => {
                let number = self.list_numbers.last().copied().flatten();
                if let Some(Some(next)) = self.list_numbers.last_mut() {
                    *next = next.saturating_add(1);
                }
                // The parser takes the columns of the indentation off the marker's offset. A tab is
                // several, so that can be the line break or quote mark before it.
                let before = |character| matches!(character, ' ' | '\t' | '\r' | '\n' | '>');
                let item = self.text.get(range.clone()).unwrap_or("");
                let start = range.end - item.trim_start_matches(before).len();
                let item = ContainerKind::Item { number, done: None };
                self.start_container(item, start..range.end);
            }
            Tag::FootnoteDefinition(label) => {
                let label = label.into_string();
                self.start_container(ContainerKind::Footnote { label }, range);
            }
            Tag::Table(alignments) => {
                self.start_container(ContainerKind::Table, range);
                self.table = Table {
                    alignments: alignments.into_iter().map(Alignment::from).collect(),
                    row: 0,
                    cells: Vec::new(),
                };
            }
            Tag::TableHead | Tag::TableRow => self.finish_leaf(),
            Tag::TableCell => {
                let column = self.table.cells.len();
                let kind = BlockKind::TableCell {
                    row: self.table.row,
                    column,
                    alignment: self
                        .table
                        .alignments
                        .get(column)
                        .copied()
                        .unwrap_or(Alignment::Default),
                };
                self.start_leaf(kind, range);
            }
            Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd, range: Range<usize>) {
        // In a heading, the parser can count the spaces after some symbols as part of them.
        let source = self.text.get(range.clone()).unwrap_or("");
        let end = range.start + source.trim_end_matches([' ', '\t']).len();
        let last = |length: usize| end.saturating_sub(length)..end;
        match tag {
            TagEnd::Emphasis => self.leaf(&range).close(last(1)),
            TagEnd::Strong => self.leaf(&range).close(last(2)),
            TagEnd::Strikethrough => {
                let length = self.strikethrough_length(&range);
                self.leaf(&range).close(last(length));
            }
            TagEnd::Link => {
                let (text, containers) = (self.text, self.containers.clone());
                let leaf = self.leaf(&range);
                let is_empty = leaf
                    .spans
                    .last()
                    .is_some_and(|span| matches!(span.shown, Shown::Open(_)));
                if is_empty {
                    // Nothing on screen would stand for a link without text.
                    leaf.spans.pop();
                    leaf.open_nodes.pop();
                    leaf.nodes.pop();
                    leaf.links.pop();
                    leaf.references.pop();
                    leaf.literal(text, range, &containers);
                } else {
                    let is_line_start = line_start(text, leaf.read_to) == leaf.read_to;
                    let end = if is_line_start {
                        skip_line_prefix(text, leaf.read_to, &containers)
                    } else {
                        leaf.read_to
                    };
                    let end = skip_spaces(text, end).min(range.end.saturating_sub(1));
                    let is_short = text.get(end..range.end) == Some("]");
                    leaf.close(
                        end..if is_short {
                            after_empty_label(text, range.end)
                        } else {
                            range.end
                        },
                    );
                }
            }
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock => self.finish_leaf(),
            TagEnd::BlockQuote(_) | TagEnd::Item | TagEnd::FootnoteDefinition | TagEnd::Table => {
                self.finish_leaf();
                self.containers.pop();
            }
            TagEnd::List(_) => {
                self.list_numbers.pop();
            }
            TagEnd::TableCell => {
                if let Some(leaf) = self.leaf.take() {
                    self.table.cells.push(leaf);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                self.finish_row(&range);
                self.table.row += 1;
            }
            TagEnd::HtmlBlock
            | TagEnd::Image
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn strikethrough_length(&self, range: &Range<usize>) -> usize {
        let source = self.text.get(range.clone()).unwrap_or("");
        if source.starts_with("~~") { 2 } else { 1 }
    }

    fn start_container(&mut self, kind: ContainerKind, source: Range<usize>) {
        self.finish_leaf();
        let container = Container { kind, source };
        self.containers.push(container.clone());
        self.every_container.push(container);
    }

    fn start_leaf(&mut self, kind: BlockKind, range: Range<usize>) {
        self.finish_leaf();
        self.leaf = Some(Leaf::new(kind, range));
    }

    fn push_text(&mut self, shown: &str, range: Range<usize>) {
        // The parser reports part of a tab, or indentation before raw HTML, as text from nowhere.
        if range.is_empty() {
            return;
        }
        let text = self.text;
        let leaf = self.leaf(&range);
        let is_code = matches!(leaf.kind, BlockKind::Code { .. });
        let is_literal = is_code
            || leaf.open_nodes.iter().any(|node| {
                leaf.nodes
                    .get(*node)
                    .is_some_and(|node| node.kind == NodeKind::Literal)
            });
        let kind = if is_literal {
            RunKind::Literal
        } else {
            RunKind::Prose
        };
        let has_carriage_return =
            is_code && shown.starts_with('\n') && range.start > leaf.read_to && {
                let before = range.start.saturating_sub(1);
                byte(text, before) == Some(b'\r')
            };
        let mut range = range;
        let mut shown = shown;
        if has_carriage_return {
            let after = range.start + 1;
            leaf.push(
                range.start - 1..after,
                Shown::Replaced("\n".into()),
                kind.clone(),
            );
            range.start = after;
            shown = shown.get(1..).unwrap_or("");
        }
        if range.is_empty() {
            return;
        }
        if text.get(range.clone()) == Some(shown) {
            leaf.push(range, Shown::Text, kind);
        } else {
            leaf.push(range, Shown::Replaced(shown.into()), kind);
        }
    }

    fn properties(&mut self, range: Range<usize>) {
        let first_end = line_end(self.text, range.start);
        let start = first_end + line_break(self.text, first_end);
        let last = line_start(self.text, without_line_break(self.text, &range));
        let mut leaf = Leaf::new(BlockKind::Properties, range);
        if start < last {
            let end = without_line_break(self.text, &(start..last));
            leaf.push_lines(self.text, start..end, &[]);
        }
        self.leaf = Some(leaf);
        self.finish_leaf();
    }

    fn push_source_lines(&mut self, source: Range<usize>) {
        let containers = &self.containers;
        self.blocks
            .push(source_block(self.text, source, containers));
    }

    fn finish_leaf(&mut self) {
        let Some(mut leaf) = self.leaf.take() else {
            return;
        };
        let end = if leaf.is_implicit {
            leaf.read_to
        } else {
            without_line_break(self.text, &leaf.range)
        };
        let mut source = line_start(self.text, leaf.range.start)..line_end(self.text, end);
        if matches!(leaf.kind, BlockKind::Code { .. }) {
            if self.is_open_fence(&leaf) {
                source.end = self.text.len();
            } else {
                self.drop_last_line_break(&mut leaf);
            }
        }
        self.push_block(leaf, source);
    }

    /// Whether the last line of the text is an empty line of some code that has no closing fence. The
    /// parser leaves that out.
    fn is_open_fence(&self, leaf: &Leaf) -> bool {
        let first_line = line_end(self.text, leaf.range.start);
        let is_fenced = leaf
            .spans
            .first()
            .is_none_or(|span| first_line < span.source.start);
        let line = leaf.spans.last().map_or_else(
            || first_line + line_break(self.text, first_line),
            |last| last.source.end,
        );
        let start = skip_line_prefix(self.text, line, &self.containers);
        let is_empty = self.text.get(start..).is_some_and(is_only_spaces);
        is_fenced && is_empty && (self.containers.is_empty() || start > line)
    }

    /// The line break after the last line of code belongs to the fence, or to nothing.
    fn drop_last_line_break(&self, leaf: &mut Leaf) {
        let Some(last) = leaf.spans.last_mut() else {
            return;
        };
        let end = without_line_break(self.text, &last.source);
        if end == last.source.start {
            leaf.spans.pop();
        } else {
            last.source.end = end;
        }
    }

    fn finish_row(&mut self, row: &Range<usize>) {
        let cells = std::mem::take(&mut self.table.cells);
        let row_end = line_end(self.text, without_line_break(self.text, row));
        // The parser adds the cells a short row leaves out, after the end of the row.
        let cells: Vec<Leaf> = cells
            .into_iter()
            .enumerate()
            .filter(|(index, cell)| {
                let is_written =
                    byte(self.text, cell.range.start) == Some(b'|') || !cell.range.is_empty();
                *index == 0 || (is_written && cell.range.start < row_end)
            })
            .map(|(_, cell)| cell)
            .collect();
        let mut starts: Vec<usize> = cells
            .iter()
            .skip(1)
            .map(|cell| cell.range.start.saturating_sub(1))
            .collect();
        let last_end = cells.last().map_or(row_end, |cell| cell.range.end);
        let rest = last_end.min(row_end)..row_end;
        let has_more_cells = self
            .text
            .get(rest.clone())
            .is_some_and(|rest| rest.contains(|character| !matches!(character, '|' | ' ' | '\t')));
        starts.push(if has_more_cells { rest.start } else { row_end });
        let mut start = line_start(self.text, row.start);
        for (cell, end) in cells.into_iter().zip(starts) {
            self.push_block(cell, start..end);
            start = end;
        }
        if has_more_cells {
            self.push_source_lines(rest);
        }
    }

    /// Fills in what the parser left out, which is spaces, line breaks and symbols.
    fn push_block(&mut self, leaf: Leaf, source: Range<usize>) {
        let containers = self.containers.clone();
        let mut filler = Filler {
            text: self.text,
            containers: &containers,
            formats: Formats::default(),
            link: None,
            spans: Vec::new(),
        };
        let is_empty = leaf.spans.is_empty();
        let mut offset = source.start;
        let mut content = source.end..source.end;
        for (index, span) in leaf.spans.into_iter().enumerate() {
            let gap = offset..span.source.start.max(offset);
            if index == 0 {
                content.start = filler.push_lead(&leaf.kind, gap);
            } else {
                filler.push_gap(&leaf.kind, gap);
            }
            offset = span.source.end;
            filler.formats = span.formats;
            filler.link = span.link;
            filler.spans.push(span);
        }
        if is_empty {
            content.start = filler.push_empty(&leaf.kind, source.clone());
            content.end = filler.push_tail(&leaf.kind, content.start..source.end);
        } else {
            content.end = filler.push_tail(&leaf.kind, offset..source.end);
        }
        self.blocks.push(Block {
            kind: leaf.kind,
            spans: filler.spans,
            nodes: leaf.nodes,
            links: leaf.links,
            references: leaf.references,
            containers,
            source,
            content,
        });
    }
}

const FOOTNOTE_INDENTATION: usize = 4;

/// Adds a block for each line from `start` on that no block has yet.
fn fill_lines(
    text: &str,
    start: usize,
    blocks: Vec<Block>,
    every_container: &[Container],
) -> Vec<Block> {
    let mut filled: Vec<Block> = Vec::with_capacity(blocks.len());
    let mut blocks = blocks.into_iter().peekable();
    let mut offset = start;
    let mut open: Vec<&Container> = Vec::new();
    let mut later = every_container.iter().peekable();
    loop {
        if let Some(block) = blocks.next_if(|block| block.source.start <= offset) {
            let end = block.source.end;
            filled.push(block);
            let after = end + line_break(text, end);
            if after == end && blocks.peek().is_none() {
                return filled;
            }
            offset = after;
            continue;
        }
        let end = line_end(text, offset);
        while let Some(container) = later.next_if(|container| container.source.start <= end) {
            open.push(container);
        }
        // Only an indented line can go on with a list item or footnote that has ended.
        let is_empty = |part: &str| part.trim_matches(['\n', '\r', ' ', '\t', '>']).is_empty();
        let mut is_inside = text.get(offset..end).is_some_and(is_empty);
        let last_start = open.last().map_or(0, |last| last.source.start);
        open.retain(|container| {
            let is_blank = text.get(container.source.end..offset).is_some_and(is_empty);
            let is_open = container.source.end > offset
                || is_inside
                    && is_blank
                    && last_start < container.source.end
                    && can_go_on(text, container);
            is_inside &= is_open;
            is_open
        });
        let next = blocks.peek().map_or(&[][..], |block| &block.containers);
        let next_start = later.peek().map(|container| container.source.start);
        let goes_on = |container: &Container| {
            next.contains(container) || next_start.is_some_and(|next| next < container.source.end)
        };
        filled.push(line_block(text, offset..end, &open, goes_on));
        let after = end + line_break(text, end);
        if after == end {
            return filled;
        }
        offset = after;
    }
}

/// Whether indented text below a blank line is part of a list item or footnote. An item without
/// text ends there.
fn can_go_on(text: &str, container: &Container) -> bool {
    let start = skip_item_marker(text, container.source.start, &container.kind);
    match container.kind {
        ContainerKind::Footnote { .. } => true,
        ContainerKind::Item { .. } => {
            let content = text.get(start..container.source.end).unwrap_or("");
            !is_blank(content)
        }
        ContainerKind::Quote | ContainerKind::Table => false,
    }
}

/// `open` is every container whose source reaches this line, and `goes_on` says whether something
/// after it is in one.
fn line_block(
    text: &str,
    line: Range<usize>,
    open: &[&Container],
    goes_on: impl Fn(&Container) -> bool,
) -> Block {
    let mut containers = Vec::new();
    let mut start = line.start;
    let mut starts_item = false;
    for container in open {
        let starts_here = container.source.start >= line.start;
        let after = match &container.kind {
            ContainerKind::Quote => skip_quote_marker(text, start),
            ContainerKind::Table => {
                containers.push((*container).clone());
                return Block {
                    kind: BlockKind::TableRule,
                    ..symbol_block(line, &containers)
                };
            }
            kind if starts_here => {
                starts_item = true;
                Some(skip_item_marker(text, container.source.start, kind))
            }
            _ => {
                let after = skip_spaces(text, start).min(line.end);
                let marker = container.source.start;
                let needed = match container.kind {
                    ContainerKind::Footnote { .. } => column(text, start) + FOOTNOTE_INDENTATION,
                    _ => column(text, marker) + item_marker_width(text, marker),
                };
                let mut places = start..=after;
                let own = places.find(|place| column(text, *place) >= needed);
                // Text typed on such a line would be in the list item or footnote.
                let is_indented = can_go_on(text, container) && own.is_some();
                let is_open = after < line.end || is_indented || goes_on(container);
                let after = own.filter(|_| after == line.end).unwrap_or(after);
                is_open.then_some(after)
            }
        };
        let Some(after) = after else {
            break;
        };
        start = after.min(line.end);
        containers.push((*container).clone());
    }
    if !text.get(start..line.end).is_some_and(is_only_spaces) {
        return source_block(text, line, &containers);
    }
    let mut block = symbol_block(line.start..start, &containers);
    if start < line.end {
        block.spans.push(Span {
            source: start..line.end,
            shown: Shown::Text,
            kind: RunKind::Prose,
            formats: Formats::default(),
            link: None,
        });
    }
    Block {
        kind: if starts_item {
            BlockKind::Paragraph
        } else {
            BlockKind::Blank
        },
        content: start..line.end,
        source: line,
        ..block
    }
}

/// How far the text of a list item is from the start of its marker, which `item` starts with.
pub(crate) fn item_marker_width(text: &str, start: usize) -> usize {
    let item = text.get(start..line_end(text, start)).unwrap_or("");
    let after = item.trim_start_matches(|character: char| character.is_ascii_digit());
    let after = after.get(1..).unwrap_or("");
    let marker = item.len() - after.len();
    let own = start + item.len() - after.trim_start_matches([' ', '\t']).len();
    let width = column(text, own) - column(text, start);
    let has_text = own < start + item.len();
    if has_text && width <= marker + 4 {
        width
    } else {
        marker + 1
    }
}

/// How many columns are before a place on its line. A tab goes to the next multiple of four.
pub(crate) fn column(text: &str, offset: usize) -> usize {
    let before = text.get(line_start(text, offset)..offset).unwrap_or("");
    before.chars().fold(0, |column, character| {
        column + if character == '\t' { 4 - column % 4 } else { 1 }
    })
}

/// Skips the symbols that start a list item or footnote, and the space after them.
pub(crate) fn skip_item_marker(text: &str, start: usize, kind: &ContainerKind) -> usize {
    let after = text.get(start..line_end(text, start)).unwrap_or("");
    let length = match kind {
        ContainerKind::Footnote { .. } => after.find("]:").map_or(0, |length| length + 2),
        _ => {
            let digits = after.len()
                - after
                    .trim_start_matches(|character: char| character.is_ascii_digit())
                    .len();
            digits + 1
        }
    };
    let marker = start + length;
    let end = if matches!(kind, ContainerKind::Item { done: Some(_), .. }) {
        skip_spaces(text, marker) + "[ ]".len()
    } else {
        marker
    };
    end + usize::from(matches!(byte(text, end), Some(b' ' | b'\t')))
}

fn symbol_block(source: Range<usize>, containers: &[Container]) -> Block {
    let mut spans = Vec::new();
    if !source.is_empty() {
        spans.push(Span {
            source: source.clone(),
            shown: Shown::Symbol,
            kind: RunKind::Symbol,
            formats: Formats::default(),
            link: None,
        });
    }
    Block {
        kind: BlockKind::SceneBreak,
        containers: containers.to_vec(),
        content: source.end..source.end,
        source,
        spans,
        nodes: Vec::new(),
        links: Vec::new(),
        references: Vec::new(),
    }
}

fn source_block(text: &str, source: Range<usize>, containers: &[Container]) -> Block {
    let mut leaf = Leaf::new(BlockKind::Source, source.clone());
    let start = skip_line_prefix(text, source.start, containers).min(source.end);
    if source.start < start {
        leaf.push(source.start..start, Shown::Symbol, RunKind::Symbol);
    }
    leaf.push_lines(text, start..source.end, containers);
    Block {
        kind: BlockKind::Source,
        containers: containers.to_vec(),
        content: start..source.end,
        source,
        spans: leaf.spans,
        nodes: Vec::new(),
        links: Vec::new(),
        references: Vec::new(),
    }
}

struct Filler<'a> {
    text: &'a str,
    containers: &'a [Container],
    formats: Formats,
    link: Option<usize>,
    spans: Vec<Span>,
}

impl Filler<'_> {
    fn push(&mut self, source: Range<usize>, shown: Shown) {
        if source.is_empty() {
            return;
        }
        let kind = if shown == Shown::Symbol {
            RunKind::Symbol
        } else {
            RunKind::Prose
        };
        self.spans.push(Span {
            source,
            shown,
            kind,
            formats: self.formats,
            link: self.link,
        });
    }

    /// Returns where the content starts.
    fn push_lead(&mut self, kind: &BlockKind, gap: Range<usize>) -> usize {
        let source = self.text.get(gap.clone()).unwrap_or("");
        let end = gap.end - usize::from(source.ends_with('\\'));
        let mut start = end;
        if *kind == BlockKind::Paragraph && !is_indented(self.containers) {
            let prefix = skip_line_prefix(self.text, gap.start, self.containers);
            if self.text.get(prefix..end).is_some_and(is_only_spaces) {
                start = prefix;
            }
        }
        self.push(gap.start..start, Shown::Symbol);
        self.push(start..end, Shown::Text);
        self.push(end..gap.end, Shown::Symbol);
        start
    }

    /// Returns where the content is, for a block without any.
    fn push_empty(&mut self, kind: &BlockKind, source: Range<usize>) -> usize {
        let content = match kind {
            BlockKind::TableCell { .. } => {
                let pipe = self
                    .text
                    .get(source.clone())
                    .and_then(|cell| cell.find('|'))
                    .map_or(source.start, |pipe| source.start + pipe + 1);
                let after = skip_spaces(self.text, pipe).min(source.end);
                // The last space is there to keep the text off the next pipe.
                let has_two = after.saturating_sub(pipe) > 1;
                after - usize::from(has_two && byte(self.text, after) == Some(b'|'))
            }
            BlockKind::Heading(_) | BlockKind::Paragraph => source.end,
            _ => {
                let first = line_end(self.text, source.start);
                let line = first + line_break(self.text, first);
                skip_line_prefix(self.text, line, self.containers).min(source.end)
            }
        };
        self.push(source.start..content, Shown::Symbol);
        content
    }

    fn push_gap(&mut self, kind: &BlockKind, gap: Range<usize>) {
        if matches!(kind, BlockKind::Code { .. }) {
            // The parser leaves out a carriage return that ends a line of code by itself.
            let after_break = (gap.start + line_break(self.text, gap.start)).min(gap.end);
            self.push(gap.start..after_break, Shown::Replaced("\n".into()));
            self.push(after_break..gap.end, Shown::Symbol);
            return;
        }
        let mut offset = gap.start;
        while offset < gap.end {
            let after_break = offset + line_break(self.text, offset);
            let after_spaces = skip_spaces(self.text, offset).min(gap.end);
            if offset < after_break {
                let shown = if self.text.get(offset..after_break) == Some("\n") {
                    Shown::Text
                } else {
                    Shown::Replaced("\n".into())
                };
                self.push(offset..after_break, shown);
                offset = skip_line_prefix(self.text, after_break, self.containers).min(gap.end);
                self.push(after_break..offset, Shown::Symbol);
            } else if offset < after_spaces {
                self.push(offset..after_spaces, Shown::Text);
                offset = after_spaces;
            } else {
                let after = self
                    .text
                    .get(offset..gap.end)
                    .and_then(|rest| rest.find([' ', '\t', '\r', '\n']))
                    .map_or(gap.end, |length| offset + length);
                self.push(offset..after, Shown::Symbol);
                offset = after;
            }
        }
    }

    /// Returns where the content ends.
    fn push_tail(&mut self, kind: &BlockKind, gap: Range<usize>) -> usize {
        let spaces = skip_spaces(self.text, gap.start).min(gap.end);
        let end = match kind {
            BlockKind::Heading(_) if spaces < gap.end && line_break(self.text, spaces) == 0 => {
                gap.start
            }
            BlockKind::Heading(_) => spaces,
            // A cell's last space is there to keep the text off the pipe.
            BlockKind::TableCell { .. }
                if gap.start < spaces && byte(self.text, spaces) == Some(b'|') =>
            {
                spaces - 1
            }
            BlockKind::TableCell { .. } => spaces,
            BlockKind::Paragraph => {
                self.push_gap(kind, gap.clone());
                return gap.end;
            }
            // The symbols before the last line of code are part of the line break above it.
            BlockKind::Code { .. } if line_start(self.text, gap.start) == gap.start => {
                let line = skip_line_prefix(self.text, gap.start, self.containers).min(gap.end);
                let rest = self.text.get(line..gap.end);
                let (line, end) = if rest.is_some_and(is_only_spaces) {
                    (line, gap.end)
                } else {
                    let line = skip_spaces(self.text, line).min(gap.end);
                    (line, line)
                };
                self.push(gap.start..line, Shown::Symbol);
                self.push(line..end, Shown::Text);
                self.push(end..gap.end, Shown::Symbol);
                return end;
            }
            _ => gap.start,
        };
        self.push(gap.start..end, Shown::Text);
        self.push(end..gap.end, Shown::Symbol);
        end
    }
}

impl From<pulldown_cmark::Alignment> for Alignment {
    fn from(alignment: pulldown_cmark::Alignment) -> Self {
        match alignment {
            pulldown_cmark::Alignment::None => Self::Default,
            pulldown_cmark::Alignment::Left => Self::Left,
            pulldown_cmark::Alignment::Center => Self::Center,
            pulldown_cmark::Alignment::Right => Self::Right,
        }
    }
}
