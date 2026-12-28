use std::ops::Range;

use crate::{
    Document, Outline, Position,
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
        Self::of_sections(sections.filter_map(|section| document.section_text(section)))
    }

    /// Takes the text of every section, for finding words on another thread without a copy of the
    /// whole document.
    pub fn of_sections(texts: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let words = |text: &str| words_in(text, &markdown::parse(text));
        let sections = texts.into_iter().map(|text| words(text.as_ref()));
        Self {
            sections: sections.collect(),
        }
    }

    /// Reads the text only once for both.
    pub fn with_outline(texts: impl IntoIterator<Item = impl AsRef<str>>) -> (Self, Outline) {
        let mut words = Self::default();
        let mut headings = Vec::new();
        for (section, text) in texts.into_iter().enumerate() {
            let text = text.as_ref();
            let blocks = markdown::parse(text);
            words.sections.push(words_in(text, &blocks));
            headings.extend(outline::headings(section, text, &blocks));
        }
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

fn words_in(text: &str, blocks: &[Block]) -> Vec<Range<usize>> {
    let mut finder = Finder::default();
    for block in blocks {
        if !matches!(block.kind, BlockKind::Properties | BlockKind::Source) {
            finder.read(text, block);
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
    fn read(&mut self, text: &str, block: &Block) {
        let mut is_raw_html = false;
        for span in &block.spans {
            let source = text.get(span.source.clone()).unwrap_or("");
            match &span.shown {
                Shown::Open(node) => {
                    let is_literal = block
                        .nodes
                        .get(*node)
                        .is_some_and(|node| node.kind == NodeKind::Literal && node.link.is_none());
                    let after = text.get(span.source.end..).unwrap_or("");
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
                        let start = span.source.start + offset;
                        self.add(character, start..start + character.len_utf8());
                    }
                }
                Shown::Replaced(shown) => {
                    for character in shown.chars() {
                        self.add(character, span.source.clone());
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

/// Whether a character is Chinese or Japanese, apart from punctuation.
fn is_word_by_itself(character: char) -> bool {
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
    use crate::{View, ViewMode};

    #[track_caller]
    fn check(text: &str, expected: &[&str]) {
        let words = words_in(text, &markdown::parse(text));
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
