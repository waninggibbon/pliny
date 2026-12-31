use std::{collections::BTreeSet, ops::Range};

use unicode_segmentation::UnicodeSegmentation as _;

use crate::markdown::{
    self, Block, BlockKind, ContainerKind, Format, Formats, Link, NodeKind, Reference, RunKind,
    Shown,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomKind {
    Text,
    /// An image or a footnote's label.
    Object,
    LineBreak,
    /// Everything between two blocks: the line break and the symbols on either side of it.
    BlockBreak,
    /// A character in a block that can't hold formatting.
    Fixed,
}

/// One character on screen, with the symbols that belong to it, such as an escaping backslash.
#[derive(Clone, Debug)]
pub(crate) struct Atom {
    pub kind: AtomKind,
    /// What it is in markdown.
    pub text: String,
    pub shown: String,
    /// The formatting it should have. Until something changes, this is what it has.
    pub formats: Formats,
    /// Which of [`Inline::links`] it's in.
    pub link: Option<usize>,
    /// Which stretch of raw HTML, math or bare address it's in. Symbols inside one mean nothing.
    pub literal: Option<usize>,
    /// Where it is in the draft, or `None` if it's new.
    pub source: Option<Range<usize>>,
    /// The offset in the draft where its place on screen starts, if it was there.
    pub screen_start: usize,
    /// Set for a space that doesn't show, because it's between a block's symbols and its text, or
    /// starts a later line of a list item. An edit beside it can make it show.
    pub is_hidden: bool,
}

impl Atom {
    pub fn new(kind: AtomKind, text: String, formats: Formats, link: Option<usize>) -> Self {
        Self {
            kind,
            shown: match kind {
                AtomKind::LineBreak | AtomKind::BlockBreak => "\n".into(),
                _ => text.clone(),
            },
            text,
            formats,
            link,
            literal: None,
            source: None,
            screen_start: 0,
            is_hidden: false,
        }
    }

    pub fn is_space(&self) -> bool {
        self.text == self.shown && self.shown.chars().all(char::is_whitespace) || self.is_break()
    }

    pub fn is_break(&self) -> bool {
        matches!(self.kind, AtomKind::LineBreak | AtomKind::BlockBreak)
    }

    pub fn is_punctuation(&self) -> bool {
        self.kind == AtomKind::Text
            && !self.shown.chars().any(char::is_alphanumeric)
            && !joins_character_before(&self.shown)
    }

    pub fn is_code(&self) -> bool {
        self.formats.contains(Format::Code)
    }

    fn is_plain(&self) -> bool {
        self.formats == Formats::default() && self.link.is_none() && self.literal.is_none()
    }

    /// Whether a command counts this when it asks if all of the selection has a format.
    pub fn counts_for(&self, format: Format) -> bool {
        self.can_have(format) && !self.is_space()
    }

    fn can_have(&self, format: Format) -> bool {
        match self.kind {
            AtomKind::Text => format != Format::Code || self.literal.is_none(),
            AtomKind::Object | AtomKind::LineBreak => format != Format::Code,
            AtomKind::BlockBreak | AtomKind::Fixed => false,
        }
    }
}

/// The label of a footnote reference such as `[^1]`. Capitals make no difference.
pub(crate) fn reference_label(markdown: &str) -> Option<String> {
    let label = markdown.strip_prefix("[^")?.strip_suffix(']')?;
    Some(label.to_lowercase())
}

/// Whether this is an accent, or something else that a reader sees as part of another character.
fn joins_character_before(text: &str) -> bool {
    !text.is_ascii() && format!("a{text}").graphemes(true).count() == 1
}

#[derive(Clone, Debug)]
pub(crate) struct InlineLink {
    pub link: Link,
    pub open: String,
    pub close: String,
    /// The markdown between the symbols, as it is in the draft.
    pub label: String,
    /// Set for an address between `<` and `>`, which is its own label.
    pub is_address: bool,
    pub reference: Option<Reference>,
    /// Where it is in the draft, with its symbols, and the formatting around it.
    pub source: Range<usize>,
    formats: Formats,
}

impl InlineLink {
    /// A link written as `[text](address)`, or `[text](address "title")` with a title. Returns
    /// `None` for an empty address or one with a control character, which markdown can't write.
    pub fn to(address: &str, title: &str) -> Option<Self> {
        let is_writable = !address.is_empty() && !address.contains(char::is_control);
        if !is_writable || title.contains(char::is_control) {
            return None;
        }
        let escaped = escape(address, &['\\', '<', '>', '"']);
        let needs_brackets = address.contains(|character: char| {
            character.is_whitespace() || matches!(character, '(' | ')')
        });
        let destination = if needs_brackets {
            format!("<{escaped}>")
        } else {
            escaped
        };
        let title_part = if title.is_empty() {
            String::new()
        } else {
            format!(" \"{}\"", escape(title, &['\\', '"']))
        };
        Some(Self {
            link: Link {
                address: address.to_string(),
                title: title.to_string(),
            },
            open: "[".into(),
            close: format!("]({destination}{title_part})"),
            label: String::new(),
            is_address: false,
            reference: None,
            source: 0..0,
            formats: Formats::default(),
        })
    }
}

/// Puts a backslash before each of some characters.
fn escape(text: &str, characters: &[char]) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if characters.contains(&character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// A place between two spans, and what is open there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stop {
    pub offset: usize,
    pub formats: Formats,
    pub link: Option<usize>,
}

/// The text of one or more blocks as characters that each know their formatting, without the
/// symbols that give it to them.
#[derive(Clone, Debug)]
pub(crate) struct Inline {
    pub atoms: Vec<Atom>,
    pub links: Vec<InlineLink>,
    /// In order. There is one where each block's content starts, so there is always one.
    stops: Vec<Stop>,
    /// The part of the draft it covers.
    pub source: Range<usize>,
    pub is_in_table: bool,
}

impl Inline {
    pub fn new<'a>(
        text: &str,
        blocks: impl IntoIterator<Item = &'a Block, IntoIter: Clone + DoubleEndedIterator>,
    ) -> Option<Self> {
        let blocks = blocks.into_iter();
        let mut ends = blocks.clone();
        let first = ends.next()?;
        let last = ends.next_back().unwrap_or(first);
        let mut inline = Self {
            atoms: Vec::new(),
            links: Vec::new(),
            stops: Vec::new(),
            source: room(text, first).start..room(text, last).end,
            is_in_table: matches!(first.kind, BlockKind::TableCell { .. }),
        };
        let mut previous: Option<&Block> = None;
        for block in blocks {
            if let Some(previous) = previous {
                let source = room(text, previous).end..room(text, block).start;
                inline.atoms.push(Atom {
                    kind: AtomKind::BlockBreak,
                    shown: "\n".into(),
                    source: Some(source.clone()),
                    screen_start: previous.source.end,
                    ..Atom::new(
                        AtomKind::BlockBreak,
                        text.get(source)?.into(),
                        Formats::default(),
                        None,
                    )
                });
            }
            inline.push_block(text, block)?;
            previous = Some(block);
        }
        Some(inline)
    }

    fn push_block(&mut self, text: &str, block: &Block) -> Option<()> {
        let first_link = self.links.len();
        let is_fixed = !block.holds_formatting();
        let room = room(text, block);
        self.stops.push(Stop {
            offset: room.start,
            formats: Formats::default(),
            link: None,
        });
        let lead = room.start..block.content.start;
        self.push_hidden_spaces(text, lead, Formats::default(), None);
        // Symbols that belong to the next atom, such as a backslash.
        let mut symbols_start = None;
        let mut follows_line_break = false;
        let mut literal = None;
        let mut label_start = 0;
        let is_content = |source: &Range<usize>| {
            block.content.start <= source.start && source.end <= block.content.end
        };
        for span in block.spans.iter().filter(|span| is_content(&span.source)) {
            let source = text.get(span.source.clone())?;
            let start = symbols_start.unwrap_or(span.source.start);
            let link = span.link.map(|link| first_link + link);
            match &span.shown {
                Shown::Symbol if follows_line_break => {
                    // A quote's symbols belong to the line break, and a backslash to what's next. So
                    // does the indentation of code, which has no other use for it.
                    let prefix = source.strip_suffix('\\').unwrap_or(source);
                    let end = span.source.start + prefix.len();
                    let symbols = if is_fixed {
                        prefix
                    } else {
                        prefix.trim_end_matches([' ', '\t'])
                    };
                    let needed = usize::from(!symbols.is_empty() && symbols.len() < prefix.len());
                    let symbols = prefix.get(..symbols.len() + needed)?;
                    let line_break = self.atoms.last_mut()?;
                    line_break.text.push_str(symbols);
                    let start = span.source.start + symbols.len();
                    line_break.source.as_mut()?.end = start;
                    self.push_hidden_spaces(text, start..end, span.formats, link);
                    if end < span.source.end {
                        symbols_start = Some(end);
                        follows_line_break = false;
                    }
                }
                Shown::Symbol => symbols_start = Some(start),
                Shown::Open(node) => {
                    let node = block.nodes.get(*node)?;
                    let is_literal = node.kind == NodeKind::Literal;
                    if is_literal {
                        literal = Some(span.source.end);
                    }
                    if let Some(link) = node.link {
                        label_start = span.source.end;
                        self.links.push(InlineLink {
                            link: block.links.get(link)?.clone(),
                            open: source.into(),
                            close: String::new(),
                            label: String::new(),
                            is_address: is_literal,
                            reference: block.references.get(link)?.clone(),
                            source: span.source.clone(),
                            formats: span.formats,
                        });
                    }
                    follows_line_break = false;
                }
                Shown::Close(node) => {
                    literal = None;
                    if let Some(link) = block.nodes.get(*node)?.link {
                        let link = self.links.get_mut(first_link + link)?;
                        link.label = text.get(label_start..span.source.start)?.into();
                        link.close = source.into();
                        link.source.end = span.source.end;
                    }
                    follows_line_break = false;
                }
                Shown::Text | Shown::Replaced(_) => {
                    let kind = |shown: &str| match span.kind {
                        _ if is_fixed => AtomKind::Fixed,
                        _ if shown == "\n" => AtomKind::LineBreak,
                        RunKind::Image { .. } | RunKind::FootnoteReference => AtomKind::Object,
                        _ => AtomKind::Text,
                    };
                    let mut push = |shown: &str, source: Range<usize>, screen_start| {
                        self.atoms.push(Atom {
                            kind: kind(shown),
                            text: text.get(source.clone())?.into(),
                            shown: shown.into(),
                            formats: span.formats,
                            link,
                            literal,
                            source: Some(source),
                            screen_start,
                            is_hidden: false,
                        });
                        Some(())
                    };
                    if let Shown::Replaced(shown) = &span.shown {
                        push(shown, start..span.source.end, span.source.start)?;
                    } else {
                        let mut start = start;
                        for (offset, character) in source.char_indices() {
                            let screen_start = span.source.start + offset;
                            let end = screen_start + character.len_utf8();
                            push(character.encode_utf8(&mut [0; 4]), start..end, screen_start)?;
                            start = end;
                        }
                    }
                    symbols_start = None;
                    follows_line_break = self.atoms.last().is_some_and(|atom| atom.shown == "\n");
                }
            }
            // The parser can read the halves of a run such as `***` as symbols of their own.
            let is_run = matches!(span.shown, Shown::Open(_) | Shown::Close(_))
                && source.bytes().all(|byte| matches!(byte, b'*' | b'_'));
            if is_run && let Some(outside) = self.stops.last().copied() {
                self.stops.extend((1..source.len()).map(|length| Stop {
                    offset: span.source.start + length,
                    ..outside
                }));
            }
            self.stops.push(Stop {
                offset: span.source.end,
                formats: span.formats,
                link,
            });
        }
        let trail = block.content.end..room.end;
        self.push_hidden_spaces(text, trail, Formats::default(), None);
        symbols_start.is_none().then_some(())
    }

    /// Makes the indentation of each line the same as in some wanted text. It doesn't show, and
    /// which of it belongs to a list item depends on what's around it.
    pub fn match_indentation(&mut self, wanted: &Self) {
        // A space that starts some code has the backtick before it.
        let is_in_code = |atom: &Atom| atom.is_code() && !atom.is_hidden;
        let is_space = |atom: &Atom| matches!(atom.shown.as_str(), " " | "\t") && !is_in_code(atom);
        let spaces = |atoms: &[Atom]| atoms.iter().take_while(|atom| is_space(atom)).count();
        let mut atoms = std::mem::take(&mut self.atoms).into_iter();
        let mut missing = 0;
        let mut is_start = false;
        for (index, atom) in wanted.atoms.iter().enumerate() {
            is_start &= is_space(atom);
            if is_start && missing > 0 && (atom.is_hidden || atom.text.is_empty()) {
                missing -= 1;
                let before = self.atoms.last().and_then(|before| before.source.as_ref());
                let place = before.map_or(self.source.start, |source| source.end);
                self.atoms.push(Atom {
                    source: Some(place..place),
                    ..atom.clone()
                });
                continue;
            }
            self.atoms.extend(atoms.next());
            if atom.is_break() {
                let line = wanted.atoms.get(index + 1..).unwrap_or(&[]);
                let count = spaces(line);
                let hidden = atoms.as_slice().iter().take_while(|atom| atom.is_hidden);
                let hidden = hidden.count();
                let is_empty = line.get(count).is_none_or(Atom::is_break);
                // On an empty line, spaces show if they aren't needed for the list item it's in.
                let actual = if is_empty {
                    spaces(atoms.as_slice())
                } else {
                    hidden
                };
                missing = count.saturating_sub(actual);
                is_start = true;
                if count < line.len() || line.is_empty() {
                    let extra = hidden.saturating_sub(count);
                    atoms.by_ref().take(extra).for_each(drop);
                }
            }
        }
        self.atoms.extend(atoms);
    }

    fn push_hidden_spaces(
        &mut self,
        text: &str,
        source: Range<usize>,
        formats: Formats,
        link: Option<usize>,
    ) {
        let spaces = text.get(source.clone()).unwrap_or("").char_indices();
        self.atoms.extend(spaces.map(|(index, space)| {
            let start = source.start + index;
            Atom {
                source: Some(start..start + space.len_utf8()),
                screen_start: start,
                is_hidden: true,
                ..Atom::new(AtomKind::Text, space.into(), formats, link)
            }
        }));
    }

    /// How many atoms come before a place in the draft.
    pub fn index_at(&self, offset: usize) -> usize {
        self.atoms
            .partition_point(|atom| atom.screen_start < offset)
    }

    /// What is open at a place in the draft.
    pub fn stop_at(&self, offset: usize) -> Option<Stop> {
        let after = self.stops.partition_point(|stop| stop.offset <= offset);
        self.stops.get(after.saturating_sub(1)).copied()
    }

    /// The places between two atoms, which differ in what is open there. There is at least one.
    pub fn stops_before(&self, atom: usize) -> impl Iterator<Item = Stop> {
        let before = atom
            .checked_sub(1)
            .and_then(|before| self.source_of(before));
        let start = before.map_or(self.source.start, |source| source.end);
        let after = self.source_of(atom);
        let end = after.map_or(self.source.end, |source| source.start);
        let first = self.stop_at(start).map(|stop| Stop {
            offset: start,
            ..stop
        });
        let stops = self.stops.iter().copied();
        let rest = stops.filter(move |stop| start < stop.offset && stop.offset <= end);
        first.into_iter().chain(rest)
    }

    pub fn source_of(&self, atom: usize) -> Option<&Range<usize>> {
        self.atoms.get(atom)?.source.as_ref()
    }

    /// Where the symbols before each atom are in the draft, and the ones after the last.
    pub fn gaps(&self) -> Vec<Range<usize>> {
        let end = self.source.end..self.source.end;
        let sources = self.atoms.iter().filter_map(|atom| atom.source.clone());
        let mut start = self.source.start;
        let gaps = sources.chain([end]).map(|source| {
            let gap = start..source.start;
            start = source.end;
            gap
        });
        gaps.collect()
    }

    /// Whether nothing, not even a symbol, is between two atoms of the same code.
    fn is_inside_code(&self, atom: usize) -> bool {
        let pair = atom
            .checked_sub(1)
            .and_then(|before| self.atoms.get(before));
        pair.zip(self.atoms.get(atom))
            .is_some_and(|(before, after)| {
                before.is_code()
                    && after.is_code()
                    && before.source.as_ref().map(|source| source.end)
                        == after.source.as_ref().map(|source| source.start)
            })
    }

    /// What to type with between two atoms in hidden mode.
    pub fn formats_before(&self, atom: usize) -> Formats {
        let is_shown = |atom: &&Atom| !atom.is_hidden;
        let before = self.atoms.iter().take(atom).rfind(is_shown);
        let like = before.or_else(|| self.atoms.iter().skip(atom).find(is_shown));
        let formats = like.map_or(Formats::default(), |atom| atom.formats);
        if self.is_inside_code(atom) {
            formats
        } else {
            formats.without(Format::Code)
        }
    }

    /// The formatting of the last atom before a place in the same block, not counting spaces.
    pub fn last_formats(&self, atom: usize) -> Option<Formats> {
        let before = self.atoms.iter().take(atom).rev();
        let mut in_block = before.take_while(|atom| atom.kind != AtomKind::BlockBreak);
        in_block
            .find(|atom| !atom.is_space())
            .map(|atom| atom.formats)
    }

    pub fn replace(&mut self, removed: Range<usize>, atoms: Vec<Atom>) {
        let is_cut = |literal: Option<usize>| {
            let in_literal = |atom: Option<&Atom>| atom.is_some_and(|atom| atom.literal == literal);
            let before = removed.start.checked_sub(1);
            literal.is_some()
                && (in_literal(before.and_then(|before| self.atoms.get(before)))
                    && in_literal(self.atoms.get(removed.start))
                    || self
                        .atoms
                        .iter()
                        .skip(removed.start)
                        .take(removed.len())
                        .any(|atom| atom.literal == literal))
        };
        let rest = |atom: &Atom| Atom {
            literal: atom.literal.filter(|literal| !is_cut(Some(*literal))),
            ..atom.clone()
        };
        self.atoms = self
            .atoms
            .iter()
            .take(removed.start)
            .map(rest)
            .chain(atoms)
            .chain(self.atoms.iter().skip(removed.end).map(rest))
            .collect();
        // Spaces at the ends of a link's text go outside it, so a link without other text goes away.
        for link in 0..self.links.len() {
            let in_link = |atom: &&mut Atom| atom.link == Some(link);
            let is_space = |atom: &&mut Atom| atom.is_space();
            let first = self.atoms.iter_mut().filter(in_link).take_while(is_space);
            first.for_each(|atom| atom.link = None);
            let last = self
                .atoms
                .iter_mut()
                .rev()
                .filter(in_link)
                .take_while(is_space);
            last.for_each(|atom| atom.link = None);
        }
        // Before a blank line, a line break's backslash would show.
        let mut is_before_blank = true;
        for atom in self.atoms.iter_mut().rev() {
            if atom.is_break() {
                if is_before_blank && let Some(line_break) = atom.text.strip_prefix('\\') {
                    atom.text = line_break.into();
                }
                is_before_blank = !atom.text.starts_with('\\');
            } else if !matches!(atom.shown.as_str(), " " | "\t") {
                is_before_blank = false;
            }
        }
    }

    /// Writes the references to some footnotes as text, which is what markdown makes of them without
    /// the footnote. Returns the new index of each atom, and of the end.
    pub fn spell_references(&mut self, labels: &BTreeSet<String>) -> Vec<usize> {
        let mut atoms = Vec::with_capacity(self.atoms.len());
        let mut places = Vec::with_capacity(self.atoms.len() + 1);
        for atom in &self.atoms {
            places.push(atoms.len());
            let label = reference_label(&atom.text).filter(|_| atom.kind == AtomKind::Object);
            match label.filter(|label| labels.contains(label)) {
                Some(_) => atoms.extend(atom.text.char_indices().map(|(offset, character)| {
                    let source = atom.source.as_ref().map(|source| source.start + offset);
                    Atom {
                        kind: AtomKind::Text,
                        text: character.into(),
                        shown: character.into(),
                        source: source.map(|start| start..start + character.len_utf8()),
                        screen_start: atom.screen_start + offset,
                        ..atom.clone()
                    }
                })),
                None => atoms.push(atom.clone()),
            }
        }
        places.push(atoms.len());
        self.atoms = atoms;
        places
    }

    /// Makes text of some links. The ones in `cut` lose their brackets, and the others show them.
    /// Returns the new index of each atom, and of the end.
    pub fn spell_links(&mut self, links: &BTreeSet<usize>, cut: &BTreeSet<usize>) -> Vec<usize> {
        let mut atoms: Vec<Atom> = Vec::with_capacity(self.atoms.len());
        let mut places = Vec::with_capacity(self.atoms.len() + 1);
        let is_spelled = |link: &usize| links.contains(link) && !cut.contains(link);
        let symbols = |link: usize, is_open: bool| {
            let link = self.links.get(link);
            let text = link.map_or("", |link| if is_open { &link.open } else { &link.close });
            text.char_indices().filter_map(move |(offset, symbol)| {
                let link = link?;
                let start = if is_open {
                    link.source.start
                } else {
                    link.source.end - text.len()
                };
                let start = start + offset;
                Some(Atom {
                    source: Some(start..start + symbol.len_utf8()),
                    screen_start: start,
                    ..Atom::new(AtomKind::Text, symbol.into(), link.formats, None)
                })
            })
        };
        let mut open = None;
        for atom in &self.atoms {
            let link = atom.link.filter(is_spelled);
            if open != link {
                atoms.extend(open.into_iter().flat_map(|open| symbols(open, false)));
            }
            places.push(atoms.len());
            if open != link {
                atoms.extend(link.into_iter().flat_map(|link| symbols(link, true)));
            }
            open = link;
            atoms.push(Atom {
                link: atom.link.filter(|link| !links.contains(link)),
                ..atom.clone()
            });
        }
        atoms.extend(open.into_iter().flat_map(|open| symbols(open, false)));
        places.push(atoms.len());
        self.atoms = atoms;
        places
    }

    pub fn set_format(&mut self, atoms: &Range<usize>, format: Format, is_on: bool) {
        let mut atoms = atoms.clone();
        if format == Format::Code && is_on {
            atoms = self.without_outer_spaces(&atoms);
        }
        for atom in self.atoms_mut(&atoms) {
            if !is_on {
                atom.formats = atom.formats.without(format);
            } else if atom.can_have(format) {
                atom.formats = atom.formats.with(format);
            }
        }
        self.end_code_at_breaks(&atoms);
    }

    /// Takes the line breaks out of the code that some atoms are in or beside, with the indentation
    /// after them.
    pub fn end_code_at_breaks(&mut self, atoms: &Range<usize>) {
        let is_other = |atom: &Atom| !atom.is_code();
        let start = self.atoms.iter().take(atoms.start).rposition(is_other);
        let end = self.atoms.iter().skip(atoms.end).position(is_other);
        let start = start.map_or(0, |start| start + 1);
        let end = end.map_or(self.atoms.len(), |end| atoms.end + end);
        for atom in self.atoms_mut(&(start..end)) {
            if atom.is_break() || atom.is_hidden {
                atom.formats = atom.formats.without(Format::Code);
            }
        }
    }

    fn atoms_mut(&mut self, atoms: &Range<usize>) -> impl Iterator<Item = &mut Atom> {
        self.atoms.iter_mut().skip(atoms.start).take(atoms.len())
    }

    fn without_outer_spaces(&self, atoms: &Range<usize>) -> Range<usize> {
        let is_kept = |index: &usize| {
            let atom = self.atoms.get(*index);
            atom.is_some_and(|atom| !atom.is_space() || atom.is_code())
        };
        let first = atoms.clone().find(is_kept);
        let last = atoms.clone().rfind(is_kept);
        first
            .zip(last)
            .map_or(atoms.start..atoms.start, |(first, last)| first..last + 1)
    }

    /// Gives the spaces before some new text its formatting, if the text before them has it too.
    /// Returns which spaces those are.
    pub fn continue_through_spaces(&mut self, start: usize, formats: Formats) -> Range<usize> {
        let before = self.atoms.get(..start).unwrap_or(&[]);
        let last = before
            .iter()
            .rposition(|atom| !atom.is_space() || atom.kind == AtomKind::BlockBreak);
        let Some((index, last)) = last.and_then(|last| Some((last, before.get(last)?.formats)))
        else {
            return start..start;
        };
        let spaces = index + 1..start;
        for format in [Format::Bold, Format::Italic, Format::Strikethrough] {
            if formats.contains(format) && last.contains(format) {
                self.set_format(&spaces, format, true);
            }
        }
        spaces
    }

    /// Whether formatting has to end at a line break, because a blank line or another block is on
    /// one side of it.
    pub fn ends_paragraph(&self, atom: usize) -> bool {
        self.atoms.get(atom).is_some_and(|found| {
            // The symbols where code or a link starts or ends keep a line from being blank.
            let is_same =
                |atom: &Atom| atom.is_code() == found.is_code() && atom.link == found.link;
            let is_blank = |mut line: Box<dyn Iterator<Item = &Atom> + '_>| {
                line.find(|atom| !matches!(atom.shown.as_str(), " " | "\t") || !is_same(atom))
                    .map_or(!found.is_code() && found.link.is_none(), |atom| {
                        atom.is_break() && is_same(atom)
                    })
            };
            found.kind == AtomKind::BlockBreak
                || found.is_break()
                    && (is_blank(Box::new(self.atoms.iter().take(atom).rev()))
                        || is_blank(Box::new(self.atoms.iter().skip(atom + 1))))
        })
    }

    /// The atoms given and the formatted ones that touch them, up to plain text on either side.
    /// Where something was deleted, the spaces that are left don't count as text.
    pub fn formatted_stretch(&self, near: &Range<usize>) -> Range<usize> {
        let is_space = |atom: &&Atom| near.is_empty() && atom.is_space() && !atom.is_break();
        let is_formatted = |atom: &&Atom| !atom.is_plain();
        let above = self.atoms.iter().take(near.start).rev();
        let spaces = above.clone().take_while(is_space).count();
        let formatted = above.skip(spaces).take_while(is_formatted).count();
        let start = near.start.saturating_sub(spaces + formatted);
        let below = self.atoms.iter().skip(near.end);
        let spaces = below.clone().take_while(is_space).count();
        let formatted = below.skip(spaces).take_while(is_formatted).count();
        start..near.end + spaces + formatted
    }

    /// The formats of a space that the characters on both sides of it have too. There are none at
    /// the start or end of a line.
    pub fn formats_inside(&self, index: usize) -> Formats {
        self.around_space(index)
            .map_or(Formats::default(), |[above, space, below]| {
                let around = above.formats.intersection(below.formats);
                space.formats.intersection(around)
            })
    }

    /// The link that a space is in the middle of.
    pub fn link_inside(&self, index: usize) -> Option<usize> {
        let [above, space, below] = self.around_space(index)?;
        space
            .link
            .filter(|_| above.link == space.link && below.link == space.link)
    }

    /// The characters on both sides of the spaces at a place on one line, with one of the spaces
    /// between them.
    fn around_space(&self, index: usize) -> Option<[&Atom; 3]> {
        let space = self.atoms.get(index).filter(|atom| atom.is_space())?;
        let is_end = |atom: &&Atom| !atom.is_space() || atom.is_break();
        let above = self.atoms.iter().take(index).rfind(is_end)?;
        let below = self.atoms.iter().skip(index).find(is_end)?;
        let is_line = !above.is_break() && !below.is_break();
        is_line.then_some([above, space, below])
    }

    /// Whether a place has a footnote reference before it and a link after it. Markdown reads the
    /// brackets of the two as one link, so nothing keeps both.
    pub fn is_between_note_and_link(&self, place: usize) -> bool {
        let note = place.checked_sub(1).and_then(|note| self.atoms.get(note));
        let Some((note, linked)) = note.zip(self.atoms.get(place)) else {
            return false;
        };
        // Formatting that only one of them has puts symbols between them. Code goes inside the link.
        let atoms = self.atoms.iter().skip(place);
        let formats = atoms
            .take_while(|atom| atom.link == linked.link)
            .fold(linked.formats, |shared, atom| {
                shared.intersection(atom.formats)
            });
        let link = linked.link.and_then(|link| self.links.get(link));
        note.kind == AtomKind::Object
            && reference_label(&note.text).is_some()
            && note.formats == formats.without(Format::Code)
            && note.link != linked.link
            && link.is_some_and(|link| link.open.starts_with('['))
    }

    /// Whether symbols can't go right before an atom, because it's the middle of an address, raw
    /// HTML, math, or what a reader sees as one character.
    pub fn is_joined(&self) -> Vec<bool> {
        let shown: String = self.atoms.iter().map(|atom| atom.shown.as_str()).collect();
        let mut starts = shown
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .peekable();
        let mut offset = 0;
        let mut previous: Option<&Atom> = None;
        let mut joined = Vec::with_capacity(self.atoms.len());
        for atom in &self.atoms {
            while starts.next_if(|start| *start < offset).is_some() {}
            let starts_character = starts.peek() == Some(&offset);
            joined.push(previous.is_some_and(|previous| {
                let is_address =
                    |link: usize| self.links.get(link).is_some_and(|link| link.is_address);
                atom.literal.is_some() && atom.literal == previous.literal
                    || atom.link.is_some_and(is_address) && atom.link == previous.link
                    || !starts_character
                        && !previous.is_space()
                        && atom.formats == previous.formats
                        && atom.link == previous.link
            }));
            offset += atom.shown.len();
            previous = Some(atom);
        }
        joined
    }
}

/// The source of a block's content with the spaces on either side that don't show, except the ones
/// its symbols need.
pub(crate) fn room(text: &str, block: &Block) -> Range<usize> {
    if !block.holds_formatting() {
        return block.content.clone();
    }
    let part = |range: Range<usize>| text.get(range).unwrap_or("");
    let lead = part(block.source.start..block.content.start);
    let symbols = lead.trim_end_matches([' ', '\t']).len();
    let has_only_quotes = part(block.source.start..block.source.start + symbols)
        .chars()
        .all(|character| matches!(character, '>' | ' ' | '\t'));
    let needed = match block.containers.last() {
        Some(last) if has_only_quotes && last.kind != ContainerKind::Quote => {
            let width = indentation(text, block);
            let mut places = lead.char_indices().map(|(place, _)| place);
            let is_inside =
                |place: &usize| markdown::column(text, block.source.start + place) >= width;
            let place = places.find(is_inside).unwrap_or(lead.len());
            place.max(symbols + usize::from(symbols > 0))
        }
        _ if symbols > 0 => symbols + 1,
        _ => 0,
    };
    let tail = part(block.content.end..block.source.end);
    let spaces = tail.len() - tail.trim_start_matches(' ').len();
    let start = block.content.start.min(block.source.start + needed);
    let mut end = block.content.end + spaces.saturating_sub(1);
    // The spaces in an empty table cell can all come before its content.
    let is_cell = matches!(block.kind, BlockKind::TableCell { .. });
    if is_cell && block.content.is_empty() && spaces == 0 {
        end = end.saturating_sub(1).max(start);
    }
    start..end
}

/// How far the text of a list item or footnote is from the start of its first line.
fn indentation(text: &str, block: &Block) -> usize {
    let mut containers = block.containers.iter().rev();
    let length = containers.find_map(|container| {
        let start = container.source.start;
        let marker = match &container.kind {
            ContainerKind::Item { .. } => markdown::item_marker_width(text, start),
            // CommonMark has no footnotes. The parser wants four spaces, whatever the label.
            ContainerKind::Footnote { .. } => 4,
            ContainerKind::Quote | ContainerKind::Table => return None,
        };
        Some(markdown::column(text, start) + marker)
    });
    length.unwrap_or(0)
}
