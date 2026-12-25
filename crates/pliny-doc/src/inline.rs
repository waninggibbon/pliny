use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation as _;

use crate::markdown::{Block, BlockKind, Format, Formats, Link, NodeKind, RunKind, Shown};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomKind {
    Text,
    /// An image or a footnote's label.
    Object,
    /// A character of raw HTML, math or a bare address.
    Literal,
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
    /// Where it is in the draft, or `None` if it's new or its markdown has changed.
    pub source: Option<Range<usize>>,
    /// The offset in the draft where its place on screen starts, if it was there.
    pub screen_start: usize,
}

impl Atom {
    pub fn new(kind: AtomKind, text: String, formats: Formats) -> Self {
        Self {
            kind,
            shown: if kind == AtomKind::LineBreak {
                "\n".into()
            } else {
                text.clone()
            },
            text,
            formats,
            source: None,
            screen_start: 0,
        }
    }

    pub fn is_space(&self) -> bool {
        self.text == self.shown && self.shown.chars().all(char::is_whitespace)
            || matches!(self.kind, AtomKind::LineBreak | AtomKind::BlockBreak)
    }

    fn is_punctuation(&self) -> bool {
        self.kind != AtomKind::Object && !self.shown.chars().any(char::is_alphanumeric)
    }

    fn can_have(&self, format: Format) -> bool {
        match self.kind {
            AtomKind::Text => true,
            AtomKind::Object | AtomKind::Literal | AtomKind::LineBreak => format != Format::Code,
            AtomKind::BlockBreak | AtomKind::Fixed => false,
        }
    }

    /// Whether a command counts this when it asks if all of the selection has a format.
    pub fn counts_for(&self, format: Format) -> bool {
        self.can_have(format) && !self.is_space()
    }

    pub fn set_text(&mut self, text: String) {
        self.text = text;
        self.source = None;
    }
}

/// A pair of symbols and the atoms between them.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub kind: NodeKind,
    /// Counts atoms.
    pub atoms: Range<usize>,
    pub open: String,
    pub close: String,
    pub link: Option<Link>,
    /// Of two nodes around the same atoms, the one with the lower rank is outside.
    rank: i64,
    is_new: bool,
    /// Where the symbols are in the draft.
    source: Range<usize>,
}

impl Node {
    fn contains(&self, atom: usize) -> bool {
        self.atoms.contains(&atom)
    }

    fn touches(&self, atoms: &Range<usize>) -> bool {
        self.atoms.end >= atoms.start && self.atoms.start <= atoms.end
    }
}

/// How to place symbols, when there is more than one way to say the same thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Placement {
    /// Grow the formatting that the change touches. Otherwise it gets symbols of its own.
    pub grows: bool,
    /// Where two formats overlap, split the one that changed.
    pub splits_new: bool,
    /// Put new symbols outside the ones already there.
    pub is_outside: bool,
    /// Keep underscores where the formatting already uses them.
    pub keeps_underscores: bool,
}

impl Placement {
    /// Every way, starting with the one that changes the least.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..16u8).map(|flags| Self {
            grows: flags & 1 == 0,
            splits_new: flags & 2 == 0,
            is_outside: flags & 4 == 0,
            keeps_underscores: flags & 8 == 0,
        })
    }
}

/// The markdown an [`Inline`] stands for.
pub(crate) struct Written {
    pub text: String,
    /// Where each atom is, counting from the start of the text.
    pub atoms: Vec<Range<usize>>,
    /// Where each symbol pair's two halves are.
    pub symbols: Vec<Range<usize>>,
}

/// The text of one or more blocks, as characters and the symbol pairs around them.
///
/// Changing it changes nothing in the draft. [`Inline::edits`] gives the edits that would.
#[derive(Clone, Debug)]
pub(crate) struct Inline {
    pub atoms: Vec<Atom>,
    pub nodes: Vec<Node>,
    /// The part of the draft it covers.
    pub source: Range<usize>,
    is_in_table: bool,
}

impl Inline {
    pub fn new(text: &str, blocks: &[Block]) -> Option<Self> {
        let (first, last) = (blocks.first()?, blocks.last()?);
        let mut inline = Self {
            atoms: Vec::new(),
            nodes: Vec::new(),
            source: first.content.start..last.content.end,
            is_in_table: matches!(first.kind, BlockKind::TableCell { .. }),
        };
        let mut previous: Option<&Block> = None;
        for block in blocks {
            if let Some(previous) = previous {
                let source = previous.content.end..block.content.start;
                inline.atoms.push(Atom {
                    kind: AtomKind::BlockBreak,
                    text: text.get(source.clone())?.into(),
                    shown: "\n".into(),
                    formats: Formats::default(),
                    source: Some(source),
                    screen_start: previous.source.end,
                });
            }
            inline.push_block(text, block)?;
            previous = Some(block);
        }
        Some(inline)
    }

    fn push_block(&mut self, text: &str, block: &Block) -> Option<()> {
        let first_node = self.nodes.len();
        let is_fixed = !block.holds_formatting();
        // Symbols that belong to the next atom, such as a backslash.
        let mut symbols_start = None;
        let mut follows_line_break = false;
        let is_content = |source: &Range<usize>| {
            block.content.start <= source.start && source.end <= block.content.end
        };
        for span in block.spans.iter().filter(|span| is_content(&span.source)) {
            let source = text.get(span.source.clone())?;
            let start = symbols_start.unwrap_or(span.source.start);
            match &span.shown {
                Shown::Symbol if follows_line_break => {
                    // A quote's symbols belong to the line break, and a backslash to what's next.
                    let prefix = source.strip_suffix('\\').unwrap_or(source);
                    let end = span.source.start + prefix.len();
                    let line_break = self.atoms.last_mut()?;
                    line_break.text.push_str(prefix);
                    line_break.source.as_mut()?.end = end;
                    if end < span.source.end {
                        symbols_start = Some(end);
                        follows_line_break = false;
                    }
                }
                Shown::Symbol => symbols_start = Some(start),
                Shown::Open(node) => {
                    let node = block.nodes.get(*node)?;
                    self.nodes.push(Node {
                        kind: node.kind,
                        atoms: self.atoms.len()..self.atoms.len(),
                        open: source.into(),
                        close: String::new(),
                        link: node.link.and_then(|link| block.links.get(link)).cloned(),
                        rank: i64::try_from(self.nodes.len()).ok()?,
                        is_new: false,
                        source: span.source.clone(),
                    });
                    follows_line_break = false;
                }
                Shown::Close(node) => {
                    let node = self.nodes.get_mut(first_node + node)?;
                    node.atoms.end = self.atoms.len();
                    node.close = source.into();
                    node.source.end = span.source.end;
                    follows_line_break = false;
                }
                Shown::Text | Shown::Replaced(_) => {
                    let is_code = span.formats.contains(Format::Code);
                    let kind = |shown: &str| match span.kind {
                        _ if is_fixed => AtomKind::Fixed,
                        _ if shown == "\n" => AtomKind::LineBreak,
                        RunKind::Literal if !is_code => AtomKind::Literal,
                        RunKind::Image { .. } | RunKind::FootnoteReference => AtomKind::Object,
                        _ => AtomKind::Text,
                    };
                    if let Shown::Replaced(shown) = &span.shown {
                        self.atoms.push(Atom {
                            kind: kind(shown),
                            text: text.get(start..span.source.end)?.into(),
                            shown: shown.clone(),
                            formats: span.formats,
                            source: Some(start..span.source.end),
                            screen_start: span.source.start,
                        });
                    } else {
                        let mut start = start;
                        for (offset, character) in source.char_indices() {
                            let screen_start = span.source.start + offset;
                            let end = screen_start + character.len_utf8();
                            self.atoms.push(Atom {
                                kind: kind(character.encode_utf8(&mut [0; 4])),
                                text: text.get(start..end)?.into(),
                                shown: character.into(),
                                formats: span.formats,
                                source: Some(start..end),
                                screen_start,
                            });
                            start = end;
                        }
                    }
                    symbols_start = None;
                    follows_line_break = self.atoms.last().is_some_and(|atom| atom.shown == "\n");
                }
            }
        }
        symbols_start.is_none().then_some(())
    }

    /// How many atoms come before a place in the draft.
    pub fn index_at(&self, offset: usize) -> usize {
        self.atoms
            .partition_point(|atom| atom.screen_start < offset)
    }

    /// The nodes whose symbols are on either side of a place in the draft.
    pub fn nodes_around(&self, offset: usize) -> Vec<bool> {
        self.nodes
            .iter()
            .map(|node| {
                let (start, end) = (
                    node.source.start + node.open.len(),
                    node.source.end - node.close.len(),
                );
                let has_symbols = !node.open.is_empty();
                start <= offset && offset <= end && (has_symbols || start < offset && offset < end)
            })
            .collect()
    }

    /// The formats that some of the nodes give together.
    pub fn formats_in(&self, nodes: &[bool]) -> Formats {
        let nodes = self.nodes.iter().zip(nodes).filter(|(_, is_in)| **is_in);
        nodes.fold(Formats::default(), |formats, (node, _)| match node.kind {
            NodeKind::Format(format) => formats.with(format),
            _ => formats,
        })
    }

    /// The nodes that text typed before an atom can go in, starting with the best choice.
    ///
    /// Several symbols can be between two characters. If one of the places among them has the
    /// formats, no symbols have to move. Spaces go in no more nodes than they must, because
    /// formatting can't start or end with one.
    pub fn nodes_for(&self, atom: usize, formats: Option<Formats>) -> Vec<Vec<bool>> {
        let is_inside = |node: &Node| node.atoms.start < atom && atom < node.atoms.end;
        let before = atom
            .checked_sub(1)
            .and_then(|before| self.atoms.get(before));
        let start = before.and_then(|atom| atom.source.as_ref());
        let start = start.map_or(self.source.start, |source| source.end);
        let after = self.atoms.get(atom).and_then(|atom| atom.source.as_ref());
        let end = after.map_or(self.source.end, |source| source.start);
        let symbols = self
            .nodes
            .iter()
            .flat_map(|node| [node.source.start + node.open.len(), node.source.end]);
        let mut places: Vec<usize> = symbols
            .chain([start])
            .filter(|place| (start..=end).contains(place))
            .collect();
        places.sort_unstable();
        places.dedup();
        let has_formats = |nodes: &Vec<bool>| {
            let mut others = self
                .nodes
                .iter()
                .zip(nodes)
                .filter(|(node, _)| !matches!(node.kind, NodeKind::Format(_)));
            others.all(|(node, is_around)| *is_around == is_inside(node))
                && formats.is_none_or(|formats| self.formats_in(nodes) == formats)
        };
        let mut choices: Vec<Vec<bool>> = places
            .into_iter()
            .map(|place| self.nodes_around(place))
            .filter(has_formats)
            .collect();
        let inside = self.nodes.iter().map(is_inside).collect();
        if formats.is_none() {
            choices.insert(0, inside);
        } else {
            choices.push(inside);
        }
        choices
    }

    pub fn is_in_same_code(&self, first: usize, second: usize) -> bool {
        self.nodes.iter().any(|node| {
            node.kind == NodeKind::Format(Format::Code)
                && node.contains(first)
                && node.contains(second)
        })
    }

    pub fn link_of(&self, atom: usize) -> Option<&Link> {
        self.nodes
            .iter()
            .find_map(|node| node.link.as_ref().filter(|_| node.contains(atom)))
    }

    fn has_format(&self, atom: usize, format: Format) -> bool {
        self.nodes
            .iter()
            .any(|node| node.kind == NodeKind::Format(format) && node.contains(atom))
    }

    /// Puts atoms in place of others, without moving any symbols out of the way.
    ///
    /// `surrounding` says which nodes the new atoms go in, if they replace nothing.
    pub fn replace(&mut self, removed: Range<usize>, atoms: Vec<Atom>, surrounding: &[bool]) {
        let count = atoms.len();
        let index = |old: usize| {
            if old <= removed.start {
                old
            } else {
                old.max(removed.end) - removed.len()
            }
        };
        for (position, node) in self.nodes.iter_mut().enumerate() {
            let holds_new = if removed.is_empty() {
                surrounding.get(position).copied().unwrap_or(false)
            } else {
                node.contains(removed.start)
            };
            let (start, end) = (index(node.atoms.start), index(node.atoms.end));
            node.atoms = if holds_new {
                start..end + count
            } else if start >= removed.start {
                start + count..end + count
            } else {
                start..end
            };
        }
        self.nodes.retain(|node| !node.atoms.is_empty());
        self.atoms = self
            .atoms
            .iter()
            .take(removed.start)
            .cloned()
            .chain(atoms)
            .chain(self.atoms.iter().skip(removed.end).cloned())
            .collect();
    }

    /// Says which formatting some atoms should have. [`Inline::place_symbols`] makes it so.
    pub fn set_format(&mut self, atoms: Range<usize>, format: Format, is_on: bool) {
        let mut atoms = atoms;
        if format == Format::Code && is_on {
            atoms = self.without_outer_spaces(&atoms);
        }
        for atom in self.atoms_mut(&atoms) {
            if !atom.can_have(format) && is_on {
                continue;
            }
            let had_format = atom.formats.contains(format);
            atom.formats = if is_on {
                atom.formats.with(format)
            } else {
                atom.formats.without(format)
            };
            // Code shows a backslash or an entity as it is.
            if format == Format::Code && is_on && !had_format && atom.text.starts_with(['\\', '&'])
            {
                let text = atom.shown.clone();
                if atom.text != text {
                    atom.set_text(text);
                }
            }
        }
        if self.is_in_table && format == Format::Code && is_on {
            // A cell ends at a pipe without a backslash, even in code.
            for atom in self.atoms_mut(&atoms) {
                if atom.text == "|" {
                    atom.set_text("\\|".into());
                }
            }
        }
    }

    pub fn atoms_mut(&mut self, atoms: &Range<usize>) -> impl Iterator<Item = &mut Atom> {
        self.atoms.iter_mut().skip(atoms.start).take(atoms.len())
    }

    fn without_outer_spaces(&self, atoms: &Range<usize>) -> Range<usize> {
        // Symbols can start before the backslash of a line break, but not end after the break.
        // A space at either end of code has the code's own symbols beside it.
        let is_space = |atom: &Atom| atom.is_space() && !atom.formats.contains(Format::Code);
        let starts_with_space = |atom: &Atom| is_space(atom) && !atom.text.starts_with('\\');
        let atoms = self.trimmed(atoms, starts_with_space, true, false);
        self.trimmed(&atoms, is_space, false, true)
    }

    fn trimmed(
        &self,
        atoms: &Range<usize>,
        is_dropped: impl Fn(&Atom) -> bool,
        at_start: bool,
        at_end: bool,
    ) -> Range<usize> {
        let (mut start, mut end) = (atoms.start, atoms.end);
        while at_start && start < end && self.atoms.get(start).is_some_and(&is_dropped) {
            start += 1;
        }
        while at_end && start < end && self.atoms.get(end - 1).is_some_and(&is_dropped) {
            end -= 1;
        }
        start..end
    }

    /// Takes formatting off the punctuation at the ends of formatted text near some atoms.
    ///
    /// Markdown can't end bold after a full stop if a letter follows. Anything between letters
    /// and spaces works.
    pub fn drop_format_from_punctuation(
        &mut self,
        near: &Range<usize>,
        at_start: bool,
        at_end: bool,
    ) {
        for format in [Format::Bold, Format::Italic, Format::Strikethrough] {
            let zone = self.zone(near, format);
            for run in self.runs(&zone, format) {
                let kept = self.trimmed(
                    &run,
                    |atom| atom.is_space() || atom.is_punctuation(),
                    at_start,
                    at_end,
                );
                let kept = self.whole_characters(&run, &kept);
                for atom in self.atoms_mut(&(run.start..kept.start)) {
                    atom.formats = atom.formats.without(format);
                }
                for atom in self.atoms_mut(&(kept.end..run.end)) {
                    atom.formats = atom.formats.without(format);
                }
            }
        }
    }

    /// Widens part of a run so that no accent or emoji is cut in two.
    fn whole_characters(&self, run: &Range<usize>, part: &Range<usize>) -> Range<usize> {
        if part.is_empty() {
            return part.clone();
        }
        let atoms = self.atoms.iter().skip(run.start).take(run.len());
        let mut lengths = atoms.clone().map(|atom| atom.shown.len());
        let text: String = atoms.map(|atom| atom.shown.as_str()).collect();
        let mut whole = part.clone();
        let (mut index, mut offset) = (run.start, 0);
        for (start, character) in text.grapheme_indices(true) {
            let first = index;
            while offset < start + character.len() {
                let Some(length) = lengths.next() else {
                    return whole;
                };
                offset += length;
                index += 1;
            }
            if first < part.start && part.start < index {
                whole.start = first;
            }
            if first < part.end && part.end < index {
                whole.end = index;
            }
        }
        whole
    }

    /// The atoms given, and every run of the format that touches them.
    fn zone(&self, near: &Range<usize>, format: Format) -> Range<usize> {
        let mut zone = near.clone();
        loop {
            let wider = self
                .nodes
                .iter()
                .filter(|node| node.kind == NodeKind::Format(format) && node.touches(&zone))
                .fold(zone.clone(), |zone, node| {
                    zone.start.min(node.atoms.start)..zone.end.max(node.atoms.end)
                });
            if wider == zone {
                return zone;
            }
            zone = wider;
        }
    }

    /// The stretches of a range that should have a format.
    fn runs(&self, zone: &Range<usize>, format: Format) -> Vec<Range<usize>> {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for index in zone.clone() {
            let should_have = self
                .atoms
                .get(index)
                .is_some_and(|atom| atom.can_have(format) || atom.kind == AtomKind::LineBreak)
                && self
                    .atoms
                    .get(index)
                    .is_some_and(|atom| atom.formats.contains(format));
            if !should_have {
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.end == index => run.end = index + 1,
                _ => runs.push(index..index + 1),
            }
        }
        runs
    }

    /// Changes the symbol pairs near some atoms until every atom has the formatting it should.
    ///
    /// Returns `None` if the symbols would have to go inside raw HTML, math or an address.
    pub fn place_symbols(&mut self, near: &Range<usize>, placement: Placement) -> Option<()> {
        for format in Format::ALL {
            self.place_format(near, format, placement);
        }
        self.untangle(placement)?;
        self.fit_code_symbols();
        Some(())
    }

    fn place_format(&mut self, near: &Range<usize>, format: Format, placement: Placement) {
        let kind = NodeKind::Format(format);
        let zone = self.zone(near, format);
        let is_right = zone.clone().all(|index| {
            self.atoms.get(index).is_none_or(|atom| {
                atom.is_space() || self.has_format(index, format) == atom.formats.contains(format)
            })
        });
        let nearby = || {
            let nodes = self.nodes.iter();
            nodes.filter(|node| node.kind == kind && node.touches(near))
        };
        let has_loose_ends = nearby().any(|node| {
            let has_outer_spaces =
                format != Format::Code && self.without_outer_spaces(&node.atoms) != node.atoms;
            has_outer_spaces || nearby().any(|other| other.atoms.start == node.atoms.end)
        });
        if is_right && !has_loose_ends {
            return;
        }
        let is_in_zone = |node: &Node| node.kind == kind && node.touches(&zone);
        let before: Vec<Node> = self
            .nodes
            .iter()
            .filter(|node| is_in_zone(node))
            .cloned()
            .collect();
        let mut runs = self.runs(&zone, format);
        if !placement.grows {
            runs = runs
                .into_iter()
                .flat_map(|run| split_around(run, before.iter().map(|node| &node.atoms)))
                .collect();
        }
        if format != Format::Code {
            runs = runs
                .iter()
                .map(|run| self.without_outer_spaces(run))
                .filter(|run| !run.is_empty())
                .collect();
        }
        self.nodes.retain(|node| !is_in_zone(node));
        for run in runs {
            if let Some(node) = before.iter().find(|node| node.atoms == run) {
                self.nodes.push(node.clone());
                continue;
            }
            let grown = before
                .iter()
                .find(|node| node.atoms.start < run.end && run.start < node.atoms.end);
            let symbols = match format {
                Format::Bold => "**",
                Format::Italic => "*",
                Format::Strikethrough => "~~",
                Format::Code => "`",
            };
            let new_rank = if placement.is_outside {
                i64::MIN
            } else {
                i64::MAX
            };
            let kept = grown.filter(|_| placement.keeps_underscores);
            self.nodes.push(Node {
                kind,
                atoms: run,
                open: kept.map_or(symbols, |node| &node.open).into(),
                close: kept.map_or(symbols, |node| &node.close).into(),
                link: None,
                rank: grown.map_or(new_rank, |node| node.rank),
                is_new: true,
                source: 0..0,
            });
        }
    }

    /// Splits nodes until none overlap in part, and nothing is inside code.
    fn untangle(&mut self, placement: Placement) -> Option<()> {
        // Each split makes a node shorter, so this many are always enough.
        for _ in 0..=self.atoms.len().saturating_mul(self.nodes.len()) {
            let Some((split, at)) = self.find_tangle(placement)? else {
                return Some(());
            };
            let node = self.nodes.get(split)?.clone();
            let halves = [node.atoms.start..at, at..node.atoms.end];
            let is_code = node.kind == NodeKind::Format(Format::Code);
            let halves = halves
                .into_iter()
                .map(|half| {
                    if is_code {
                        half
                    } else {
                        self.without_outer_spaces(&half)
                    }
                })
                .filter(|half| !half.is_empty())
                .map(|atoms| Node {
                    atoms,
                    ..node.clone()
                });
            let others = self
                .nodes
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != split)
                .map(|(_, node)| node.clone());
            self.nodes = others.chain(halves).collect();
        }
        None
    }

    /// A node to split, and where. Returns the outer `None` if it can't be split.
    fn find_tangle(&self, placement: Placement) -> Option<Option<(usize, usize)>> {
        let is_code = |node: &Node| node.kind == NodeKind::Format(Format::Code);
        for (first_index, first) in self.nodes.iter().enumerate() {
            for (second_index, second) in self.nodes.iter().enumerate() {
                if first_index == second_index {
                    continue;
                }
                let (a, b) = (&first.atoms, &second.atoms);
                if is_code(first)
                    && !is_code(second)
                    && let Some(at) = [b.start, b.end]
                        .into_iter()
                        .find(|at| a.start < *at && *at < a.end)
                {
                    return Some(Some((first_index, at)));
                }
                if !(a.start < b.start && b.start < a.end && a.end < b.end) {
                    continue;
                }
                let can_split = |node: &Node| matches!(node.kind, NodeKind::Format(_));
                let splits_first = match (can_split(first), can_split(second)) {
                    (true, true) if first.is_new == second.is_new => false,
                    (true, true) => first.is_new == placement.splits_new,
                    (true, false) => true,
                    (false, true) => false,
                    (false, false) => return None,
                };
                return Some(Some(if splits_first {
                    (first_index, b.start)
                } else {
                    (second_index, a.end)
                }));
            }
        }
        Some(None)
    }

    /// Splits every node at the line breaks given, so that each line stands by itself.
    pub fn split_at(&mut self, line_breaks: &Range<usize>) {
        let nodes = std::mem::take(&mut self.nodes);
        self.nodes = nodes
            .into_iter()
            .flat_map(|node| {
                let is_code = node.kind == NodeKind::Format(Format::Code);
                let halves = [
                    node.atoms.start..node.atoms.end.min(line_breaks.start),
                    node.atoms.start.max(line_breaks.end)..node.atoms.end,
                ];
                halves
                    .into_iter()
                    .map(|half| {
                        if is_code || half.start >= half.end {
                            half
                        } else {
                            self.without_outer_spaces(&half)
                        }
                    })
                    .filter(|half| half.start < half.end)
                    .map(|atoms| Node {
                        atoms,
                        ..node.clone()
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
    }

    fn fit_code_symbols(&mut self) {
        for node in &mut self.nodes {
            if node.kind != NodeKind::Format(Format::Code) {
                continue;
            }
            let code: String = self
                .atoms
                .iter()
                .skip(node.atoms.start)
                .take(node.atoms.len())
                .map(|atom| atom.text.as_str())
                .collect();
            let runs: Vec<usize> = code
                .split(|character| character != '`')
                .map(str::len)
                .collect();
            let is_blank = code
                .bytes()
                .all(|byte| matches!(byte, b' ' | b'\n' | b'\r'));
            let touches_symbols = code.starts_with('`') || code.ends_with('`');
            let would_lose_spaces =
                code.starts_with([' ', '\n', '\r']) && code.ends_with([' ', '\n']) && !is_blank;
            let ticks = node.open.trim_end().len();
            let is_padded = node.open.len() > ticks;
            let fits = !runs.contains(&ticks)
                && (is_padded && !is_blank || !is_padded && !touches_symbols && !would_lose_spaces);
            if fits {
                continue;
            }
            let ticks = (1..).find(|ticks| !runs.contains(ticks)).unwrap_or(1);
            let ticks = "`".repeat(ticks);
            let padding = if touches_symbols || would_lose_spaces {
                " "
            } else {
                ""
            };
            node.open = format!("{ticks}{padding}");
            node.close = format!("{padding}{ticks}");
        }
    }

    /// Turns the symbols that end at a place in the draft, and their other halves, into text.
    ///
    /// Several pairs can end there, such as the stars in `***word***`. The new atoms have no
    /// source. Returns `None` if no symbols end there.
    pub fn with_symbols_as_text(&self, draft: &str, end: usize) -> Option<Self> {
        let symbols = |node: &Node| {
            [
                node.source.start..node.source.start + node.open.len(),
                node.source.end - node.close.len()..node.source.end,
            ]
        };
        let typed = self
            .nodes
            .iter()
            .find(|node| symbols(node).iter().any(|symbols| symbols.end == end))?;
        let around = typed.atoms.clone();
        let (freed, kept): (Vec<&Node>, Vec<&Node>) =
            self.nodes.iter().partition(|node| node.atoms == around);
        let mut atoms = self.atoms.clone();
        for symbols in freed.into_iter().flat_map(symbols) {
            for (offset, character) in draft.get(symbols.clone())?.char_indices() {
                atoms.push(Atom {
                    screen_start: symbols.start + offset,
                    ..Atom::new(AtomKind::Text, character.into(), Formats::default())
                });
            }
        }
        atoms.sort_by_key(|atom| atom.screen_start);
        let index = |offset: usize| atoms.partition_point(|atom| atom.screen_start < offset);
        let nodes: Vec<Node> = kept
            .into_iter()
            .map(|node| {
                let [open, close] = symbols(node);
                Node {
                    atoms: index(open.end)..index(close.start),
                    ..node.clone()
                }
            })
            .collect();
        for (index, atom) in atoms.iter_mut().enumerate() {
            atom.formats = nodes.iter().filter(|node| node.contains(index)).fold(
                Formats::default(),
                |formats, node| match node.kind {
                    NodeKind::Format(format) => formats.with(format),
                    _ => formats,
                },
            );
        }
        Some(Self {
            atoms,
            nodes,
            source: self.source.clone(),
            is_in_table: self.is_in_table,
        })
    }

    pub fn write(&self) -> Written {
        let mut nodes: Vec<&Node> = self.nodes.iter().collect();
        // From the outside in, for nodes that start at the same place.
        nodes.sort_by_key(|node| {
            let is_innermost = matches!(
                node.kind,
                NodeKind::Format(Format::Code) | NodeKind::Literal
            );
            (
                node.atoms.start,
                std::cmp::Reverse(node.atoms.end),
                is_innermost,
                node.rank,
            )
        });
        let mut written = Written {
            text: String::new(),
            atoms: Vec::with_capacity(self.atoms.len()),
            symbols: Vec::new(),
        };
        let mut open: Vec<&Node> = Vec::new();
        let mut nodes = nodes.into_iter().peekable();
        for index in 0..=self.atoms.len() {
            while let Some(node) = open.pop_if(|node| node.atoms.end <= index) {
                written.push_symbols(&node.close);
            }
            while let Some(node) = nodes.next_if(|node| node.atoms.start <= index) {
                written.push_symbols(&node.open);
                open.push(node);
            }
            if let Some(atom) = self.atoms.get(index) {
                let start = written.text.len();
                written.text.push_str(&atom.text);
                written.atoms.push(start..written.text.len());
            }
        }
        written
    }

    /// The smallest edits that turn the draft into what this stands for.
    pub fn edits(&self, draft: &str, written: &Written) -> Vec<(Range<usize>, String)> {
        let mut edits = Vec::new();
        let mut old_end = self.source.start;
        let mut new_end = 0;
        let unchanged = self
            .atoms
            .iter()
            .zip(&written.atoms)
            .filter_map(|(atom, new)| Some((atom.source.clone()?, new.clone())));
        let end = (
            self.source.end..self.source.end,
            written.text.len()..written.text.len(),
        );
        for (old, new) in unchanged.chain([end]) {
            let before = draft.get(old_end..old.start).unwrap_or("");
            let after = written.text.get(new_end..new.start).unwrap_or("");
            if before != after {
                edits.push(smallest_edit(old_end, before, after));
            }
            old_end = old.end;
            new_end = new.end;
        }
        edits
    }
}

impl Written {
    fn push_symbols(&mut self, symbols: &str) {
        let start = self.text.len();
        self.text.push_str(symbols);
        if !symbols.is_empty() {
            self.symbols.push(start..self.text.len());
        }
    }
}

/// Cuts a run into the ranges given and what's left between them.
fn split_around<'a>(
    run: Range<usize>,
    ranges: impl Iterator<Item = &'a Range<usize>>,
) -> Vec<Range<usize>> {
    let mut pieces = Vec::new();
    let mut start = run.start;
    for range in ranges {
        if range.start < start || range.end > run.end {
            continue;
        }
        pieces.push(start..range.start);
        pieces.push(range.clone());
        start = range.end;
    }
    pieces.push(start..run.end);
    pieces.retain(|piece| !piece.is_empty());
    pieces
}

fn smallest_edit(start: usize, before: &str, after: &str) -> (Range<usize>, String) {
    let prefix = shared_length(before.chars(), after.chars());
    let before = before.get(prefix..).unwrap_or("");
    let after = after.get(prefix..).unwrap_or("");
    let suffix = shared_length(before.chars().rev(), after.chars().rev());
    let removed = before.len() - suffix;
    let added = after.get(..after.len() - suffix).unwrap_or("");
    let start = start + prefix;
    (start..start + removed, added.into())
}

/// In bytes.
fn shared_length(first: impl Iterator<Item = char>, second: impl Iterator<Item = char>) -> usize {
    first
        .zip(second)
        .take_while(|(first, second)| first == second)
        .map(|(character, _)| character.len_utf8())
        .sum()
}
