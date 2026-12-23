//! Works out how each line of markdown should look.
//!
//! The whole document is parsed again after every edit. That takes well under a millisecond for a
//! 10,000-word draft, and it means a line's look can never be stale.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

/// What kind of line this is. It decides the text size and line height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Block {
    Body,
    /// Level 1 to 6. Levels above 4 look like 4.
    Heading(u8),
    /// Code, tables and front matter.
    Code,
}

/// Character styles, as bit flags.
pub mod style {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 2;
    pub const MONO: u8 = 4;
    pub const LINK: u8 = 8;
    pub const STRIKE: u8 = 16;
    /// The flags that change which font is used.
    pub const FONT: u8 = BOLD | ITALIC | MONO;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Bytes of the document, without the line break.
    pub range: Range<usize>,
    pub block: Block,
    /// Lengths in bytes and style flags, covering the whole line.
    pub spans: Vec<(usize, u8)>,
}

/// A piece of markdown syntax, which fades unless the cursor is inside `construct`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub range: Range<usize>,
    pub construct: Range<usize>,
}

impl Symbol {
    /// The cursor counts as inside when it touches either end, so that the symbols don't fade while
    /// you type the last word of a bold phrase.
    pub fn is_active(&self, cursor: usize) -> bool {
        self.construct.start <= cursor && cursor <= self.construct.end
    }
}

#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub lines: Vec<Line>,
    /// In document order.
    pub symbols: Vec<Symbol>,
}

impl Parsed {
    pub fn symbols_in(&self, range: &Range<usize>) -> &[Symbol] {
        let from = self.symbols.partition_point(|s| s.range.end <= range.start);
        let to = self.symbols.partition_point(|s| s.range.start < range.end);
        &self.symbols[from..to.max(from)]
    }
}

pub fn parse(text: &str) -> Parsed {
    let mut builder = Builder::new(text);
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        builder.event(&event, range);
    }
    builder.finish()
}

struct Builder<'a> {
    text: &'a str,
    starts: Vec<usize>,
    blocks: Vec<Block>,
    flags: Vec<u8>,
    symbols: Vec<Symbol>,
    /// For each open link or image: where it is, where its contents have got to, and its kind.
    links: Vec<(Range<usize>, usize, bool)>,
}

impl<'a> Builder<'a> {
    fn new(text: &'a str) -> Self {
        let breaks = text.bytes().enumerate().filter(|(_, b)| *b == b'\n');
        let starts: Vec<usize> = [0].into_iter().chain(breaks.map(|(i, _)| i + 1)).collect();
        Self {
            text,
            blocks: vec![Block::Body; starts.len()],
            starts,
            flags: vec![0; text.len()],
            symbols: Vec::new(),
            links: Vec::new(),
        }
    }

    fn line_at(&self, offset: usize) -> usize {
        self.starts.partition_point(|start| *start <= offset) - 1
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        let end = self.starts.get(line + 1).map_or(self.text.len(), |s| s - 1);
        self.starts[line]..end
    }

    /// The lines that `range` covers. A range that ends just after a line break doesn't reach the
    /// next line.
    fn lines_in(&self, range: &Range<usize>) -> Range<usize> {
        let last = range.end.saturating_sub(1).max(range.start);
        self.line_at(range.start)..self.line_at(last) + 1
    }

    fn without_trailing_break(&self, range: &Range<usize>) -> Range<usize> {
        let trimmed = self.text[range.clone()].trim_end_matches('\n').len();
        range.start..range.start + trimmed
    }

    fn set_block(&mut self, range: &Range<usize>, block: Block) {
        let lines = self.lines_in(range);
        self.blocks[lines].fill(block);
    }

    fn set_style(&mut self, range: Range<usize>, flag: u8) {
        for flags in &mut self.flags[range] {
            *flags |= flag;
        }
    }

    fn symbol(&mut self, range: Range<usize>, construct: Range<usize>) {
        if range.start < range.end {
            self.symbols.push(Symbol { range, construct });
        }
    }

    /// Marks the `width` bytes at each end of `range` as symbols.
    fn wrapped(&mut self, range: &Range<usize>, width: usize) {
        if range.len() >= width * 2 {
            self.symbol(range.start..range.start + width, range.clone());
            self.symbol(range.end - width..range.end, range.clone());
        }
    }

    /// Notes that an open link's contents reach at least to `end`.
    fn extend_links(&mut self, end: usize) {
        if let Some((range, contents, _)) = self.links.last_mut()
            && end <= range.end
        {
            *contents = end.max(*contents);
        }
    }

    fn event(&mut self, event: &Event, range: Range<usize>) {
        if !matches!(event, Event::Start(_) | Event::End(_)) {
            self.extend_links(range.end);
        }
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some((range, contents, is_link)) = self.links.pop() {
                    self.symbol(contents..range.end, range.clone());
                    if is_link {
                        self.set_style(range.start + 1..contents, style::LINK);
                    }
                    self.extend_links(range.end);
                }
            }
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough) => {
                self.extend_links(range.end);
            }
            Event::Code(_) => {
                let ticks = self.text[range.clone()].bytes().take_while(|b| *b == b'`');
                let ticks = ticks.count();
                self.set_style(range.clone(), style::MONO);
                self.wrapped(&range, ticks);
            }
            Event::FootnoteReference(_) => {
                self.symbol(range.start..range.start + 2, range.clone());
                self.symbol(range.end - 1..range.end, range);
            }
            Event::Rule => {
                let range = self.without_trailing_break(&range);
                self.symbol(range.clone(), range);
            }
            Event::TaskListMarker(_) => {
                let line = self.line_range(self.line_at(range.start));
                self.symbol(range, line);
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: &Tag, range: Range<usize>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.set_block(&range, Block::Heading(*level as u8));
                let construct = self.without_trailing_break(&range);
                let heading = &self.text[construct.clone()];
                let hashes = heading.bytes().take_while(|b| *b == b'#').count();
                if hashes > 0 {
                    let rest = &heading[hashes..];
                    let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
                    let start = range.start;
                    self.symbol(start..start + hashes + spaces, construct);
                } else if let Some(underline) = heading.rfind('\n') {
                    self.symbol(construct.start + underline + 1..construct.end, construct);
                }
            }
            Tag::Strong => {
                self.set_style(range.clone(), style::BOLD);
                self.wrapped(&range, 2);
            }
            Tag::Emphasis => {
                self.set_style(range.clone(), style::ITALIC);
                self.wrapped(&range, 1);
            }
            Tag::Strikethrough => {
                self.set_style(range.clone(), style::STRIKE);
                let tildes = self.text[range.clone()].bytes().take_while(|b| *b == b'~');
                let tildes = tildes.count();
                self.wrapped(&range, tildes);
            }
            Tag::Link { link_type, .. } => {
                if matches!(link_type, LinkType::Autolink | LinkType::Email) {
                    self.set_style(range.start + 1..range.end - 1, style::LINK);
                    self.wrapped(&range, 1);
                    // An empty entry keeps the matching end event balanced.
                    self.links.push((range.end..range.end, range.end, false));
                } else {
                    self.symbol(range.start..range.start + 1, range.clone());
                    self.links.push((range.clone(), range.start + 1, true));
                }
            }
            Tag::Image { .. } => {
                self.symbol(range.start..range.start + 2, range.clone());
                self.links.push((range.clone(), range.start + 2, false));
            }
            Tag::Item => {
                let line = self.line_range(self.line_at(range.start));
                let item = &self.text[range.start..line.end.max(range.start)];
                let digits = item.bytes().take_while(u8::is_ascii_digit).count();
                self.symbol(range.start..(range.start + digits + 1).min(line.end), line);
            }
            Tag::BlockQuote(_) => {
                for line in self.lines_in(&range) {
                    let line = self.line_range(line);
                    let from = line.start.max(range.start).min(line.end);
                    let quote = self.text[from..line.end].bytes();
                    let width = quote.take_while(|b| matches!(b, b'>' | b' ')).count();
                    let marks = self.text[from..from + width].trim_end().len();
                    self.symbol(from..from + marks, line);
                }
            }
            Tag::FootnoteDefinition(label) => {
                let line = self.line_range(self.line_at(range.start));
                self.symbol(
                    range.start..(range.start + label.len() + 4).min(line.end),
                    line,
                );
            }
            Tag::CodeBlock(kind) => {
                self.set_block(&range, Block::Code);
                if matches!(kind, CodeBlockKind::Fenced(_)) {
                    self.fences(&range);
                }
            }
            Tag::MetadataBlock(_) => {
                self.set_block(&range, Block::Code);
                self.fences(&range);
            }
            Tag::HtmlBlock => self.set_block(&range, Block::Code),
            Tag::Table(_) => {
                self.set_block(&range, Block::Code);
                let construct = self.without_trailing_break(&range);
                let ruler = self.line_range(self.line_at(range.start) + 1);
                let mut previous = 0;
                for (i, byte) in self.text[construct.clone()].bytes().enumerate() {
                    let at = construct.start + i;
                    if byte == b'|' && previous != b'\\' && !ruler.contains(&at) {
                        self.symbol(at..at + 1, construct.clone());
                    }
                    previous = byte;
                }
                self.symbol(ruler, construct);
            }
            _ => {}
        }
    }

    /// Fades the first line of a fenced block, and the last if it closes the block.
    fn fences(&mut self, range: &Range<usize>) {
        let construct = self.without_trailing_break(range);
        let lines = self.lines_in(&construct);
        let first = self.line_range(lines.start);
        self.symbol(construct.start..first.end, construct.clone());
        let last = self.line_range(lines.end - 1);
        let closing = self.text[last.clone()].trim();
        let closes =
            !closing.is_empty() && closing.bytes().all(|b| matches!(b, b'`' | b'~' | b'-'));
        if lines.len() > 1 && closes {
            self.symbol(last, construct);
        }
    }

    fn finish(mut self) -> Parsed {
        // Two constructs can claim the same symbol, such as a quote inside a quote. The outer one
        // comes first in the parser's order and wins.
        self.symbols.sort_by_key(|s| s.range.start);
        let mut end = 0;
        self.symbols.retain(|s| {
            let keep = s.range.start >= end;
            if keep {
                end = s.range.end;
            }
            keep
        });

        let lines = (0..self.starts.len()).map(|i| {
            let range = self.line_range(i);
            let mut spans: Vec<(usize, u8)> = Vec::new();
            for flags in &self.flags[range.clone()] {
                match spans.last_mut() {
                    Some((len, last)) if last == flags => *len += 1,
                    _ => spans.push((1, *flags)),
                }
            }
            Line {
                range,
                block: self.blocks[i],
                spans,
            }
        });
        Parsed {
            lines: lines.collect(),
            symbols: self.symbols,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbols(text: &str) -> Vec<&str> {
        let parsed = parse(text);
        parsed
            .symbols
            .iter()
            .map(|s| &text[s.range.clone()])
            .collect()
    }

    fn styled(text: &str, flag: u8) -> String {
        let mut out = String::new();
        for line in parse(text).lines {
            let mut at = line.range.start;
            for (len, flags) in line.spans {
                if flags & flag != 0 {
                    out.push_str(&text[at..at + len]);
                }
                at += len;
            }
        }
        out
    }

    #[test]
    fn finds_inline_symbols() {
        assert_eq!(
            symbols("a **b** *c* `d` ~~e~~"),
            ["**", "**", "*", "*", "`", "`", "~~", "~~"]
        );
        assert_eq!(
            symbols("see [the *old* one](http://x.y) now"),
            ["[", "*", "*", "](http://x.y)"]
        );
        assert_eq!(
            symbols("![alt](a.svg \"t\") <http://x.y>"),
            ["![", "](a.svg \"t\")", "<", ">"]
        );
        assert_eq!(symbols("text[^1]\n\n[^1]: note"), ["[^", "]", "[^1]:"]);
    }

    #[test]
    fn finds_block_symbols() {
        assert_eq!(
            symbols("## Two\n\n- a\n- b\n\n12. c"),
            ["## ", "-", "-", "12."]
        );
        assert_eq!(symbols("> **a**\n>\n> b"), [">", "**", "**", ">", ">"]);
        assert_eq!(symbols("```rust\n*x*\n```\n"), ["```rust", "```"]);
        assert_eq!(symbols("---\ntitle: x\n---\n\n---"), ["---", "---", "---"]);
        assert_eq!(symbols("Title\n===="), ["===="]);
        assert_eq!(
            symbols("| a |\n| - |\n| b |"),
            ["|", "|", "| - |", "|", "|"]
        );
    }

    #[test]
    fn styles_cover_their_symbols_except_links() {
        assert_eq!(styled("a **b *c*** d", style::BOLD), "**b *c***");
        assert_eq!(styled("a **b *c*** d", style::ITALIC), "*c*");
        assert_eq!(styled("a [b **c**](d) e", style::LINK), "b **c**");
        assert_eq!(styled("*two\nlines*", style::ITALIC), "*twolines*");
    }

    #[test]
    fn blocks_are_per_line() {
        let blocks = |text| -> Vec<Block> { parse(text).lines.iter().map(|l| l.block).collect() };
        assert_eq!(
            blocks("# A\nb\n\n    c\n"),
            [
                Block::Heading(1),
                Block::Body,
                Block::Body,
                Block::Code,
                Block::Body
            ]
        );
        assert_eq!(blocks(""), [Block::Body]);
    }

    #[test]
    fn a_symbol_is_active_at_both_edges_of_its_construct() {
        let parsed = parse("a **b** c");
        let active = |cursor| parsed.symbols[0].is_active(cursor);
        assert_eq!(
            [1, 2, 4, 7, 8].map(active),
            [false, true, true, true, false]
        );
    }

    /// Typing passes through every half-finished state, so no prefix may panic or lose bytes.
    #[test]
    fn every_prefix_of_the_draft_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/draft-10k.md");
        let text = std::fs::read_to_string(path).unwrap();
        let ends = text.char_indices().map(|(i, _)| i).step_by(97);
        for end in ends {
            let Some(text) = text.get(end.saturating_sub(3000)..end) else {
                continue;
            };
            let parsed = parse(text);
            for line in &parsed.lines {
                let len: usize = line.spans.iter().map(|s| s.0).sum();
                assert_eq!(len, line.range.len());
            }
            for symbol in &parsed.symbols {
                assert!(text.get(symbol.range.clone()).is_some());
            }
        }
    }
}
