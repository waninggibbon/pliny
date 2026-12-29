use std::ops::Range;

use crate::{
    Document, Outline, Position,
    block_list::BlockList,
    markdown::{self, Block, BlockKind, NodeKind, RunKind, Shown},
    outline,
};

/// Where the words of a document are. It describes the text at the time it was made.
///
/// A word is what's between two spaces, line breaks or em dashes, if it has a letter or a digit. So
/// `well-known`, `don't`, `3.14` and a web address are one word each, and an emoji or a dash by
/// itself is none. Each Chinese character and Japanese letter is a word of its own, because those
/// languages have no spaces.
///
/// The text on screen counts, which includes code, tables and footnotes. What doesn't count is
/// markdown symbols, the numbers of lists and footnotes, the addresses behind links, descriptions
/// of images, frontmatter and raw HTML.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    /// The words of each section in order, as bytes in its source.
    sections: Vec<Vec<Range<usize>>>,
}

impl Words {
    pub fn new(document: &Document) -> Self {
        let sections = 0..document.section_count();
        let parsed = sections.filter_map(|section| document.parsed(section));
        let words = parsed.map(|parsed| words_in(&parsed.text, &parsed.blocks));
        Self {
            sections: words.collect(),
        }
    }

    pub fn with_outline(document: &Document) -> (Self, Outline) {
        let words = Self::new(document);
        let sections = 0..document.section_count();
        let headings = sections.filter_map(|section| {
            let parsed = document.parsed(section)?;
            Some(outline::headings(section, &parsed.text, &parsed.blocks))
        });
        let headings = headings.flatten().collect();
        let outline = Outline::new(headings, &words);
        (words, outline)
    }

    pub fn count(&self) -> usize {
        self.sections.iter().map(Vec::len).sum()
    }

    /// Counts the words between two places. A part of a word counts as one.
    pub fn count_between(&self, start: Position, end: Position) -> usize {
        let sections = self.sections.iter().enumerate();
        let counts = sections.map(|(section, words)| {
            let section_start = Position { section, offset: 0 };
            let first = if start <= section_start {
                0
            } else if start.section == section {
                words.partition_point(|word| word.end <= start.offset)
            } else {
                words.len()
            };
            let last = if end.section > section {
                words.len()
            } else if end.section == section {
                words.partition_point(|word| word.start < end.offset)
            } else {
                0
            };
            last.saturating_sub(first)
        });
        counts.sum()
    }

    /// Where the first word starts that's after one place and before another.
    pub(crate) fn first_between(&self, start: Position, end: Position) -> Option<Position> {
        let sections = self.sections.iter().enumerate();
        let mut starts = sections.flat_map(|(section, words)| {
            words.iter().map(move |word| Position {
                section,
                offset: word.start,
            })
        });
        starts
            .find(|word| *word >= start)
            .filter(|word| *word < end)
    }
}

fn words_in(text: &str, blocks: &BlockList<Block>) -> Vec<Range<usize>> {
    let mut finder = Finder::default();
    for (by, block) in blocks.unmoved() {
        if !matches!(block.kind, BlockKind::Properties | BlockKind::Source) {
            finder.read(text, block, by);
        }
        finder.end_word();
    }
    finder.words
}

#[derive(Default)]
struct Finder {
    words: Vec<Range<usize>>,
    /// The word being read, and whether it has a letter or a digit yet.
    word: Option<(Range<usize>, bool)>,
}

impl Finder {
    fn read(&mut self, text: &str, block: &Block, by: usize) {
        let mut is_raw_html = false;
        for span in &block.spans {
            let range = markdown::moved(&span.source, by);
            let source = text.get(range.clone()).unwrap_or("");
            match &span.shown {
                Shown::Open(node) => {
                    let is_literal = block
                        .nodes
                        .get(*node)
                        .is_some_and(|node| node.kind == NodeKind::Literal && node.link.is_none());
                    let after = text.get(range.end..).unwrap_or("");
                    is_raw_html = is_literal && after.starts_with('<');
                    if is_raw_html {
                        self.end_word();
                    }
                }
                Shown::Close(_) => is_raw_html = false,
                Shown::Symbol => {}
                _ if is_raw_html => {}
                _ if matches!(
                    span.kind,
                    RunKind::Image { .. } | RunKind::FootnoteReference
                ) =>
                {
                    self.end_word();
                }
                Shown::Text => {
                    for (offset, character) in source.char_indices() {
                        let start = range.start + offset;
                        self.add(character, start..start + character.len_utf8());
                    }
                }
                Shown::Replaced(shown) => {
                    for character in shown.chars() {
                        self.add(character, range.clone());
                    }
                }
            }
        }
    }

    fn add(&mut self, character: char, source: Range<usize>) {
        if character.is_whitespace() || character == '—' {
            self.end_word();
        } else if is_word_by_itself(character) {
            self.end_word();
            self.words.push(source);
        } else {
            let (word, is_word) = self.word.get_or_insert((source.clone(), false));
            word.end = source.end;
            *is_word |= character.is_alphanumeric();
        }
    }

    fn end_word(&mut self) {
        if let Some((word, true)) = self.word.take() {
            self.words.push(word);
        }
    }
}

/// The prose of one block, as a spellchecker reads it. It describes the text at the time it was made.
///
/// Markdown symbols inside a word are left out, so `un**believ**able` reads as one word. Code, raw
/// HTML, addresses, images and footnote references each read as a space. Frontmatter, code blocks
/// and markdown that shows as its source have no prose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prose {
    pub section: usize,
    /// The block's bytes in the section's source.
    pub block: Range<usize>,
    pub text: String,
    /// The parts of `text` that come from the source, in order.
    pieces: Vec<ProsePiece>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProsePiece {
    /// Where it starts in the text.
    start: usize,
    length: usize,
    source: Range<usize>,
    /// Whether the text stands for the source, as `&` does for `&amp;`, instead of being a copy.
    is_replaced: bool,
}

impl Prose {
    /// The prose of every block in the document that has some, in order.
    pub fn of(document: &Document) -> Vec<Self> {
        let sections = 0..document.section_count();
        let parsed = sections.filter_map(|section| Some((section, document.parsed(section)?)));
        let blocks = parsed.flat_map(|(section, parsed)| {
            let blocks = parsed.blocks.unmoved();
            let prose = blocks.filter_map(|(by, block)| read_prose(&parsed.text, block, by));
            prose
                .map(|prose| Self { section, ..prose })
                .collect::<Vec<_>>()
        });
        blocks.collect()
    }

    /// The bytes in the source of a range of `text`. There are none for a range that's empty,
    /// doesn't end on characters of `text`, or starts or ends in a space that stands for something
    /// else.
    pub fn source_range(&self, text: Range<usize>) -> Option<Range<usize>> {
        if text.is_empty() || !self.text.is_char_boundary(text.start) {
            return None;
        }
        if !self.text.is_char_boundary(text.end) || text.end > self.text.len() {
            return None;
        }
        let first = self.piece_with(text.start)?;
        let last = self.piece_with(text.end - 1)?;
        let start = if first.is_replaced {
            first.source.start
        } else {
            first.source.start + (text.start - first.start)
        };
        let end = if last.is_replaced {
            last.source.end
        } else {
            last.source.start + (text.end - last.start)
        };
        Some(start..end)
    }

    fn piece_with(&self, offset: usize) -> Option<&ProsePiece> {
        let after = self.pieces.partition_point(|piece| piece.start <= offset);
        let piece = self.pieces.get(after.checked_sub(1)?)?;
        (offset < piece.start + piece.length).then_some(piece)
    }
}

fn read_prose(text: &str, block: &Block, by: usize) -> Option<Prose> {
    if !matches!(
        block.kind,
        BlockKind::Paragraph | BlockKind::Heading(_) | BlockKind::TableCell { .. }
    ) {
        return None;
    }
    let mut prose = Prose {
        section: 0,
        block: markdown::moved(&block.source, by),
        text: String::new(),
        pieces: Vec::new(),
    };
    for span in &block.spans {
        let source = markdown::moved(&span.source, by);
        let shown = match &span.shown {
            Shown::Text => text.get(source.clone()),
            Shown::Replaced(shown) => Some(shown.as_str()),
            Shown::Symbol | Shown::Open(_) | Shown::Close(_) => continue,
        };
        let Some(shown) = shown.filter(|shown| !shown.is_empty()) else {
            continue;
        };
        if span.kind != RunKind::Prose {
            if !prose.text.is_empty() && !prose.text.ends_with(' ') {
                prose.text.push(' ');
            }
            continue;
        }
        prose.pieces.push(ProsePiece {
            start: prose.text.len(),
            length: shown.len(),
            source,
            is_replaced: span.shown != Shown::Text,
        });
        prose.text.push_str(shown);
    }
    prose.text = without_addresses(&prose.text);
    prose
        .text
        .contains(|character: char| !character.is_whitespace())
        .then_some(prose)
}

/// Puts spaces in place of web addresses that are written out as text, keeping every other byte
/// where it was.
fn without_addresses(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        let lowercase = word.to_lowercase();
        if lowercase.contains("://") || lowercase.starts_with("www.") {
            let (address, space) = match word.char_indices().next_back() {
                Some((last, character)) if character.is_whitespace() => (
                    word.get(..last).unwrap_or(word),
                    word.get(last..).unwrap_or(""),
                ),
                _ => (word, ""),
            };
            kept.extend(std::iter::repeat_n(' ', address.len()));
            kept.push_str(space);
        } else {
            kept.push_str(word);
        }
    }
    kept
}

/// Whether a character is Chinese or Japanese, apart from punctuation.
pub(crate) fn is_word_by_itself(character: char) -> bool {
    matches!(
        character,
        '\u{3005}'..='\u{3007}'
            | '\u{3041}'..='\u{3096}'
            | '\u{309d}'..='\u{309f}'
            | '\u{30a1}'..='\u{30fa}'
            | '\u{30fc}'..='\u{30ff}'
            | '\u{31f0}'..='\u{31ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff66}'..='\u{ff9d}'
            | '\u{20000}'..='\u{3ffff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{View, ViewMode, parsed::Parsed};

    #[track_caller]
    fn check(text: &str, expected: &[&str]) {
        let words = words_in(text, &Parsed::new(text.into()).blocks);
        let words: Vec<&str> = words.into_iter().map(|word| &text[word]).collect();
        assert_eq!(words, expected, "{text:?}");
    }

    #[test]
    fn words_are_between_spaces() {
        check("", &[]);
        check(" \n\n\t\n", &[]);
        check("Rye bread.\nMix  it.\r\n", &["Rye", "bread.", "Mix", "it."]);
        check(
            "A well-known baker doesn't weigh 3.14 or 1,000 g.",
            &[
                "A",
                "well-known",
                "baker",
                "doesn't",
                "weigh",
                "3.14",
                "or",
                "1,000",
                "g.",
            ],
        );
        check(
            "Salt—a lot – and and/or 50 % & 👍🏽 👍",
            &["Salt", "a", "lot", "and", "and/or", "50"],
        );
        check(
            "Crème brûle\u{301}e, naïve😀 été",
            &["Crème", "brûle\u{301}e,", "naïve😀", "été"],
        );
        check("a&nbsp;b &amp; R&amp;D", &["a", "b", "R&amp;D"]);
        check("호밀 빵을 굽다", &["호밀", "빵을", "굽다"]);
    }

    #[test]
    fn chinese_and_japanese_characters_are_words() {
        check("最初は、失敗。", &["最", "初", "は", "失", "敗"]);
        check("ライ麦 2 kg", &["ラ", "イ", "麦", "2", "kg"]);
        check(
            "2026年のPliny「本」",
            &["2026", "年", "の", "Pliny「", "本"],
        );
        check("黑麦，**面包**！", &["黑", "麦", "面", "包"]);
    }

    #[test]
    fn symbols_do_not_count_or_split_words() {
        check(
            "# Rye *bread*\n\n- [ ] un**believ**able\n1. ~~old~~ `new code`\n\n> quoted \\* text\n\n***\n",
            &[
                "Rye",
                "bread",
                "un**believ**able",
                "old",
                "new",
                "code",
                "quoted",
                "text",
            ],
        );
        check("two\\\nlines  \nand", &["two", "lines", "and"]);
    }

    #[test]
    fn only_the_text_of_a_link_counts() {
        check(
            "The [rye starter](https://example.com/a \"A title\"), <https://example.com> and \
             https://example.com\n\n[see][it]\n\n[it]: https://example.com/it\n",
            &[
                "The",
                "rye",
                "starter](https://example.com/a \"A title\"),",
                "https://example.com",
                "and",
                "https://example.com",
                "see",
            ],
        );
    }

    #[test]
    fn code_tables_and_footnotes_count() {
        check("```rust\nlet a = b;\n```\n", &["let", "a", "b;"]);
        check(
            "| Flour | Weight in g |\n|---|--:|\n| rye | **500** |\n",
            &["Flour", "Weight", "in", "g", "rye", "500"],
        );
        check(
            "It rose.[^1] Then it fell[^1].\n\n[^1]: Only once.\n",
            &["It", "rose.", "Then", "it", "fell", "Only", "once."],
        );
        check(
            "It costs $5 or $x + y$",
            &["It", "costs", "$5", "or", "$x", "y$"],
        );
    }

    #[test]
    fn frontmatter_images_and_html_do_not_count() {
        check("---\ntitle: Rye bread\n---\n\nText\n", &["Text"]);
        check("Look: ![a dark loaf](loaf.png) there", &["Look:", "there"]);
        check(
            "one<br>two <span title=\"a b\">three</span> <!-- not\nthis -->four\n\n<div>\nfive\n</div>\n",
            &["one", "two", "three", "four"],
        );
        check(
            "[<b>bold</b> link](u) [![a loaf](loaf.png)](u)",
            &["bold", "link"],
        );
    }

    #[test]
    fn a_range_counts_every_word_it_touches() {
        let document = Document::new(["Rye **bread** is\n", "\u{feff}easy to bake\n"]);
        let words = Words::new(&document);
        assert_eq!(words.count(), 6);
        let count = |start: (usize, usize), end: (usize, usize)| {
            let position = |(section, offset)| Position { section, offset };
            words.count_between(position(start), position(end))
        };
        assert_eq!(count((0, 0), (0, 0)), 0);
        assert_eq!(count((0, 1), (0, 2)), 1);
        assert_eq!(count((0, 3), (0, 6)), 0);
        assert_eq!(count((0, 2), (0, 7)), 2);
        assert_eq!(count((0, 14), (1, 1)), 2);
        assert_eq!(count((1, 0), (1, usize::MAX)), 3);
        assert_eq!(count((0, 0), (1, usize::MAX)), 6);
        assert_eq!(count((1, 4), (0, 4)), 0);
        assert_eq!(Words::new(&Document::new([])).count(), 0);
    }

    fn prose_of(text: &str) -> Vec<String> {
        let document = Document::new([text]);
        Prose::of(&document).into_iter().map(|it| it.text).collect()
    }

    /// The source behind a word of the prose, which has to be there once.
    #[track_caller]
    fn source_of<'a>(text: &'a str, word: &str) -> &'a str {
        let document = Document::new([text]);
        let prose = Prose::of(&document);
        let mut found = prose.iter().filter_map(|prose| {
            let start = prose.text.find(word)?;
            prose.source_range(start..start + word.len())
        });
        let range = found.next().unwrap();
        assert_eq!(found.next(), None, "{word:?} is there more than once");
        &text[range]
    }

    #[test]
    fn prose_is_the_text_of_paragraphs_headings_and_cells() {
        assert_eq!(
            prose_of("# Rye *bread*\n\nMix the flour.\n\n| a | b c |\n|---|---|\n| d | e |\n"),
            ["Rye bread", "Mix the flour.", "a", "b c", "d", "e"]
        );
        assert_eq!(
            prose_of("- one\n  - two\n\n> three\n> four\n\n[^1]: five\n"),
            ["one", "two", "three\nfour", "five"]
        );
        assert_eq!(prose_of(""), Vec::<String>::new());
        assert_eq!(prose_of("\n\n***\n\n- \n"), Vec::<String>::new());
    }

    #[test]
    fn frontmatter_code_and_html_have_no_prose() {
        assert_eq!(prose_of("---\ntitle: Teh rye\n---\n\nText\n"), ["Text"]);
        assert_eq!(
            prose_of("```\nteh code\n```\n\n    more teh\n"),
            Vec::<String>::new()
        );
        assert_eq!(prose_of("<div>\nteh\n</div>\n"), Vec::<String>::new());
    }

    #[test]
    fn code_addresses_and_html_in_a_paragraph_read_as_spaces() {
        assert_eq!(
            prose_of("Use `teh` and <b>bold</b> here, x`teh`y."),
            ["Use  and bold  here, x y."]
        );
        assert_eq!(
            prose_of("See [the starter](https://example.com/teh \"Teh\") or <https://teh.com>."),
            ["See the starter or ."]
        );
        assert_eq!(
            prose_of("Look ![a teh loaf](loaf.png) at it.[^1]\n\n[^1]: Once.\n"),
            ["Look  at it. ", "Once."]
        );
        assert_eq!(
            prose_of("At https://teh.com/x or www.teh.com, teh\u{3000}https://a.b"),
            [format!(
                "At {} or {} teh\u{3000}{}",
                " ".repeat(17),
                " ".repeat(12),
                " ".repeat(11)
            )]
        );
    }

    #[test]
    fn symbols_inside_a_word_are_left_out() {
        assert_eq!(
            prose_of("un**believ**abel and ~~teh~~"),
            ["unbelievabel and teh"]
        );
        assert_eq!(
            source_of("un**believ**abel", "unbelievabel"),
            "un**believ**abel"
        );
        assert_eq!(source_of("Some **teh** bread", "teh"), "teh");
        assert_eq!(source_of("[teh starter](a.md)", "teh"), "teh");
    }

    #[test]
    fn prose_maps_back_to_the_source() {
        assert_eq!(source_of("R&amp;D is fun", "R&D"), "R&amp;D");
        assert_eq!(source_of("R&amp;D is fun", "&"), "&amp;");
        assert_eq!(source_of("- [ ] teh task", "teh"), "teh");
        assert_eq!(source_of("> quoted\n> tehn more", "tehn"), "tehn");
        let document = Document::new(["Use`x`now"]);
        let prose = &Prose::of(&document)[0];
        assert_eq!(prose.text, "Use now");
        assert_eq!(prose.source_range(4..7), Some(6..9));
        assert_eq!(prose.source_range(3..4), None);
        assert_eq!(prose.source_range(3..5), None);
        assert_eq!(prose.source_range(2..4), None);
        assert_eq!(prose.source_range(0..0), None);
        assert_eq!(prose.source_range(4..20), None);
    }

    #[test]
    fn prose_maps_japanese_accents_and_emoji() {
        let text = "## 最初は失敗\n\nCrème brûle\u{301}e 👍🏽 naïve **été** 😀x\n";
        assert_eq!(source_of(text, "失敗"), "失敗");
        assert_eq!(source_of(text, "brûle\u{301}e"), "brûle\u{301}e");
        assert_eq!(source_of(text, "été"), "été");
        assert_eq!(source_of(text, "😀x"), "😀x");
        let document = Document::new([text]);
        let prose = &Prose::of(&document)[1];
        for start in 0..=prose.text.len() {
            for end in start..=prose.text.len() {
                if let Some(range) = prose.source_range(start..end) {
                    assert!(text.get(range).is_some(), "{start}..{end}");
                }
            }
        }
    }

    #[test]
    fn prose_names_its_section_and_block() {
        let document = Document::new(["One\n\nTwo\n", "Three\n"]);
        let places: Vec<_> = Prose::of(&document)
            .into_iter()
            .map(|prose| (prose.section, prose.block))
            .collect();
        assert_eq!(places, [(0, 0..3), (0, 5..8), (1, 0..5)]);
    }

    /// Counts words in what hidden mode shows, for drafts without raw HTML.
    #[test]
    fn the_count_is_that_of_the_text_on_screen() {
        let text =
            "# A *b*c\n\nd [e f](g) `h  i`\n\n- j\n  k\n\n| l | m n |\n|---|---|\n| o | p |\n";
        let document = Document::new([text]);
        let view = View::new(&document, 0, ViewMode::Hidden).unwrap();
        let blocks = view.blocks().iter();
        let shown: usize = blocks
            .map(|block| block.text.split_whitespace().count())
            .sum();
        assert_eq!(shown, 14);
        assert_eq!(Words::new(&document).count(), shown);
    }
}
