use std::ops::Range;

use crate::{
    block_list::BlockList,
    markdown::{Block, BlockKind, RunKind, Shown},
    words::is_word_by_itself,
};

/// What the writer's system puts in place of some keys typed in prose, such as curly quotes. The
/// default changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Substitutions {
    /// `None` leaves quotes as they're typed.
    pub quotes: Option<Quotes>,
    pub replacements: Vec<TextReplacement>,
}

/// The quotes of the writer's language, such as `“` `”` `‘` `’` in English or `„` `“` `‚` `‘` in
/// German.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quotes {
    pub double_open: String,
    pub double_close: String,
    pub single_open: String,
    pub single_close: String,
}

/// Text that goes in place of a shortcut once the writer ends a word after it, as "On my way!" does
/// for "omw".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextReplacement {
    pub shortcut: String,
    pub text: String,
}

/// What a key typed in prose turns into: the bytes of a shortcut and its text, and the bytes of a
/// straight quote and the quote that goes there. Both ranges are in the section with the key in
/// it, before either change.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Planned<'a> {
    pub replacement: Option<(Range<usize>, String)>,
    pub quote: Option<(Range<usize>, &'a str)>,
}

/// Characters after which a quote opens, besides a space, the start of a paragraph and the
/// language's own opening quotes.
const OPENERS: [char; 15] = [
    '(', '[', '{', '<', '—', '–', '（', '［', '｛', '「', '『', '【', '〈', '《', '〔',
];

/// What a single quote typed in a word turns into, whatever the language's closing quote is.
const APOSTROPHE: &str = "\u{2019}";

/// Characters that end a word, so that a shortcut before them is replaced. A space does too.
const WORD_ENDS: [char; 19] = [
    '.', ',', '!', '?', ';', ':', ')', ']', '}', '"', '…', '。', '、', '，', '！', '？', '：',
    '；', '）',
];

impl Substitutions {
    pub fn is_empty(&self) -> bool {
        self.quotes.is_none() && self.replacements.is_empty()
    }

    /// What changes after a key typed one character at these bytes of a section, if they're
    /// prose. Nothing does if the bytes hold anything but that character, so a substitution only
    /// changes what the writer just typed.
    pub(crate) fn plan(
        &self,
        text: &str,
        blocks: &BlockList<Block>,
        typed: Range<usize>,
        key: char,
    ) -> Planned<'_> {
        if text.get(typed.clone()).and_then(only_character) != Some(key) {
            return Planned::default();
        }
        let is_quote = matches!(key, '"' | '\'');
        let ends_word = key.is_whitespace() || WORD_ENDS.contains(&key);
        if !is_quote && !ends_word {
            return Planned::default();
        }
        let Some(block) = prose_block(text, blocks, &typed) else {
            return Planned::default();
        };
        let end = symbols_before(block, typed.start);
        let replacement = if ends_word {
            self.shortcut_before(text, block, end, |_| true)
        } else if key == '\'' {
            // A single quote can be an apostrophe in a word, so it ends a shortcut only where it
            // closes a quote that opens right before the shortcut.
            let single_open = self
                .quotes
                .as_ref()
                .map(|quotes| quotes.single_open.as_str());
            self.shortcut_before(text, block, end, |before| {
                before.is_some_and(|before| {
                    before == '\'' || single_open.is_some_and(|open| open.ends_with(before))
                })
            })
        } else {
            None
        };
        let quote = self.quotes.as_ref().and_then(|quotes| {
            let (open, close) = match key {
                '"' => (quotes.double_open.as_str(), quotes.double_close.as_str()),
                '\'' => (quotes.single_open.as_str(), quotes.single_close.as_str()),
                _ => return None,
            };
            let before = shown_before(text, block, typed.start);
            let paragraph = text
                .get(block.source.start..typed.start)
                .unwrap_or_default();
            let opens = if before.is_some_and(is_chinese_or_japanese) {
                // Chinese and Japanese have no space before a quote, so what's open decides.
                !is_open(paragraph, open, close)
            } else {
                opens(before, quotes)
            };
            let is_apostrophe = key == '\''
                && before.is_some_and(char::is_alphanumeric)
                && !is_open(paragraph, open, close);
            let quote = if opens {
                open
            } else if is_apostrophe {
                APOSTROPHE
            } else {
                close
            };
            Some((typed.clone(), quote))
        });
        Planned { replacement, quote }
    }

    /// The shortcut that ends where the writer ends a line, at `offset` in a section, and its
    /// text.
    pub(crate) fn plan_line_end(
        &self,
        text: &str,
        blocks: &BlockList<Block>,
        offset: usize,
    ) -> Option<(Range<usize>, String)> {
        if self.replacements.is_empty() {
            return None;
        }
        let block = prose_block(text, blocks, &(offset..offset))?;
        self.shortcut_before(text, block, symbols_before(block, offset), |_| true)
    }

    /// The longest shortcut that ends at `end` and starts a word, where the character before it
    /// `fits`. One with the same capitals as the text comes first.
    ///
    /// The Mac's own checker replaces a shortcut whatever its capitals, and keeps the capital at
    /// the start of a replacement as it is. What it does to a replacement that starts with a small
    /// letter after a shortcut that starts with a capital isn't known, so that gets a capital.
    fn shortcut_before(
        &self,
        text: &str,
        block: &Block,
        end: usize,
        fits: impl Fn(Option<char>) -> bool,
    ) -> Option<(Range<usize>, String)> {
        let before = text.get(block.source.start..end)?;
        let found = self.replacements.iter().filter_map(|replacement| {
            let shortcut = &replacement.shortcut;
            let is_usable = !shortcut.is_empty()
                && *shortcut != replacement.text
                && !replacement.text.contains(['\n', '\r']);
            if !is_usable {
                return None;
            }
            let length = length_ignoring_case(before, shortcut)?;
            let range = end.checked_sub(length)?..end;
            let typed = text.get(range.clone())?;
            let before = shown_before(text, block, range.start);
            let is_word = !before.is_some_and(char::is_alphanumeric) && fits(before);
            if !is_word || !is_plain_prose(block, &range) {
                return None;
            }
            let is_capital = |text: &str| text.chars().next().is_some_and(char::is_uppercase);
            let text = if is_capital(typed) && !is_capital(shortcut) {
                capitalized(&replacement.text)
            } else {
                replacement.text.clone()
            };
            Some(((range, text), typed == shortcut))
        });
        let best = found.max_by_key(|((range, _), is_same)| (range.len(), *is_same));
        best.map(|(found, _)| found)
    }
}

/// The block whose prose has these bytes in it, unless they're in something that's still being
/// typed and isn't prose once it's finished.
fn prose_block<'a>(
    text: &str,
    blocks: &'a BlockList<Block>,
    range: &Range<usize>,
) -> Option<&'a Block> {
    let index = blocks.partition_point(|block| block.source.end < range.end);
    let block = blocks.get(index).filter(|block| has_prose(block, range))?;
    let is_prose = range.is_empty() || is_plain_prose(block, range);
    let before = text.get(block.source.start..range.start)?;
    let is_unfinished = has_open_markup(before)
        || is_in_open_definition(before)
        || is_in_open_frontmatter(text, range.start);
    (is_prose && !is_unfinished).then_some(block)
}

/// Whether the text of a block before a place leaves inline code, an HTML tag, or a link's address
/// or title open. Markdown reads them as prose until they're closed.
fn has_open_markup(before: &str) -> bool {
    let characters: Vec<char> = before.chars().collect();
    let mut code = None;
    let mut is_in_tag = false;
    // How deep in brackets the address is, and the quote that opened a title in it.
    let mut address: Option<(usize, Option<char>)> = None;
    let mut index = 0;
    while let Some(&character) = characters.get(index) {
        if character == '`' {
            let rest = characters.get(index..).unwrap_or_default();
            let run = rest.iter().take_while(|it| **it == '`').count();
            code = match code {
                Some(open) if open == run => None,
                None if !is_in_tag && address.is_none() => Some(run),
                code => code,
            };
            index += run;
            continue;
        }
        let next = characters.get(index + 1).copied();
        if code.is_some() {
        } else if let Some((depth, title)) = &mut address {
            match (character, *title) {
                ('\\', _) => index += 1,
                (quote, Some(open)) if quote == closing(open) => *title = None,
                (_, Some(_)) => {}
                ('"' | '\'' | '(', None)
                    if *depth == 1
                        && index > 0
                        && characters
                            .get(index - 1)
                            .is_some_and(|it| it.is_whitespace()) =>
                {
                    *title = Some(character);
                }
                ('(', None) => *depth += 1,
                (')', None) => {
                    *depth -= 1;
                    if *depth == 0 {
                        address = None;
                    }
                }
                _ => {}
            }
        } else if is_in_tag {
            is_in_tag = character != '>';
        } else {
            match character {
                '\\' => index += 1,
                '<' if next.is_some_and(|it| {
                    it.is_ascii_alphabetic() || matches!(it, '/' | '!' | '?')
                }) =>
                {
                    is_in_tag = true;
                }
                ']' if next == Some('(') => {
                    address = Some((1, None));
                    index += 1;
                }
                _ => {}
            }
        }
        index += 1;
    }
    code.is_some() || is_in_tag || address.is_some()
}

/// Whether the text of a block before a place is a link reference definition as far as its
/// address, or as far as a title on the same line that isn't closed. Markdown reads it as a
/// paragraph until the title is closed. A footnote's definition holds prose, so it doesn't count.
fn is_in_open_definition(before: &str) -> bool {
    let indent = before.chars().take_while(|it| *it == ' ').count();
    let label = before.get(indent..).and_then(|it| it.strip_prefix('['));
    let Some(label) = label.filter(|it| indent <= 3 && !it.starts_with('^')) else {
        return false;
    };
    let Some((label, rest)) = split_at_unescaped(label, ']') else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(':') else {
        return false;
    };
    if label.trim().is_empty() || label.contains('[') {
        return false;
    }
    let address = rest.trim_start();
    let after_address = if let Some(address) = address.strip_prefix('<') {
        match split_at_unescaped(address, '>') {
            Some((_, after)) => after,
            None => return true,
        }
    } else {
        match address.find(char::is_whitespace) {
            Some(end) => address.get(end..).unwrap_or_default(),
            None => return true,
        }
    };
    let title = after_address.trim_start();
    let between = after_address
        .get(..after_address.len() - title.len())
        .unwrap_or_default();
    // A title that starts on the next line and doesn't close leaves the definition above it as it
    // is, and is a paragraph of its own.
    if between.contains(['\n', '\r']) || (between.is_empty() && !title.is_empty()) {
        return false;
    }
    let mut characters = title.chars();
    match characters.next() {
        None => true,
        Some(open @ ('"' | '\'' | '(')) => {
            split_at_unescaped(characters.as_str(), closing(open)).is_none()
        }
        Some(_) => false,
    }
}

/// The text before and after the first of a character that has no backslash before it.
fn split_at_unescaped(text: &str, wanted: char) -> Option<(&str, &str)> {
    let mut characters = text.char_indices();
    while let Some((index, character)) = characters.next() {
        if character == '\\' {
            characters.next();
        } else if character == wanted {
            return Some((text.get(..index)?, text.get(index + wanted.len_utf8()..)?));
        }
    }
    None
}

fn closing(open: char) -> char {
    if open == '(' { ')' } else { open }
}

/// Whether a place is in frontmatter that has no line to end it yet. Until it has one, markdown
/// reads it as a scene break and a paragraph.
fn is_in_open_frontmatter(text: &str, offset: usize) -> bool {
    let Some(before) = text.get(..offset) else {
        return false;
    };
    let mut lines = before.split_inclusive('\n');
    let starts = lines
        .next()
        .is_some_and(|line| line.ends_with('\n') && line.trim_end() == "---");
    let is_key = |line: &str| {
        line.split_once(':').is_some_and(|(key, _)| {
            !key.is_empty()
                && key
                    .chars()
                    .all(|it| it.is_alphanumeric() || matches!(it, '_' | '-'))
        })
    };
    let mut lines = lines.peekable();
    if !starts || !lines.peek().is_some_and(|line| is_key(line)) {
        return false;
    }
    !lines.any(|line| line.ends_with('\n') && matches!(line.trim_end(), "---" | "..."))
}

/// Whether more of the opening quote than the closing one are in a text. A language that uses one
/// quote for both opens with every other one.
fn is_open(text: &str, open: &str, close: &str) -> bool {
    let opened = text.matches(open).count();
    if open == close {
        return opened % 2 == 1;
    }
    opened > text.matches(close).count()
}

/// How many bytes at the end of a text are the same as `end`, apart from capitals.
fn length_ignoring_case(text: &str, end: &str) -> Option<usize> {
    let mut characters = text.chars().rev();
    let mut length = 0;
    for wanted in end.chars().rev() {
        let character = characters.next()?;
        if !character.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
        length += character.len_utf8();
    }
    Some(length)
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

fn only_character(text: &str) -> Option<char> {
    let mut characters = text.chars();
    let character = characters.next()?;
    characters.next().is_none().then_some(character)
}

fn has_prose(block: &Block, typed: &Range<usize>) -> bool {
    let is_text = matches!(
        block.kind,
        BlockKind::Paragraph | BlockKind::Heading(_) | BlockKind::TableCell { .. }
    );
    is_text && block.source.start <= typed.start && typed.end <= block.source.end
}

/// Whether all of a range is prose that shows as it's written, with no symbols in it.
fn is_plain_prose(block: &Block, range: &Range<usize>) -> bool {
    let mut covered = range.start;
    for span in &block.spans {
        if span.source.end <= covered {
            continue;
        }
        let is_plain = span.kind == RunKind::Prose && span.shown == Shown::Text;
        if span.source.start > covered || !is_plain {
            return false;
        }
        covered = span.source.end;
        if covered >= range.end {
            return true;
        }
    }
    false
}

/// Where the markdown symbols start that come right before a place, such as the `**` that end bold
/// text before a typed space, or the place itself if there are none.
fn symbols_before(block: &Block, offset: usize) -> usize {
    let mut start = offset;
    for span in block.spans.iter().rev() {
        if span.source.start >= start {
            continue;
        }
        let is_symbol = matches!(span.shown, Shown::Symbol | Shown::Open(_) | Shown::Close(_));
        if span.source.end != start || !is_symbol {
            break;
        }
        start = span.source.start;
    }
    start
}

/// The last character that a reader sees before a place in a block, leaving out HTML tags and
/// markdown symbols whether they show or not. An image or a footnote reference counts as a
/// character that isn't a letter.
fn shown_before(text: &str, block: &Block, offset: usize) -> Option<char> {
    let mut shown = None;
    for span in &block.spans {
        if span.source.start >= offset {
            break;
        }
        let last = match (&span.shown, &span.kind) {
            (Shown::Symbol | Shown::Open(_) | Shown::Close(_), _) => continue,
            (Shown::Text, RunKind::Literal) if is_tag(text, &span.source) => continue,
            (_, RunKind::Image { .. } | RunKind::FootnoteReference) => Some('\u{fffc}'),
            (Shown::Text, _) => text
                .get(span.source.start..span.source.end.min(offset))
                .and_then(|part| part.chars().next_back()),
            (Shown::Replaced(replaced), _) => replaced.chars().next_back(),
        };
        shown = last.or(shown);
    }
    shown
}

/// Chinese and Japanese letters and punctuation, including the full-width forms of Latin ones.
fn is_chinese_or_japanese(character: char) -> bool {
    is_word_by_itself(character)
        || ('\u{3000}'..='\u{303f}').contains(&character)
        || ('\u{ff00}'..='\u{ffef}').contains(&character)
}

/// Whether some source is an HTML tag, which a reader doesn't see.
fn is_tag(text: &str, source: &Range<usize>) -> bool {
    text.get(source.clone())
        .is_some_and(|tag| tag.starts_with('<') && tag.ends_with('>'))
}

fn opens(before: Option<char>, quotes: &Quotes) -> bool {
    let Some(before) = before else {
        return true;
    };
    let is_opening_quote = [&quotes.double_open, &quotes.single_open]
        .iter()
        .any(|quote| quote.ends_with(before));
    before.is_whitespace() || OPENERS.contains(&before) || is_opening_quote
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;

    fn english() -> Substitutions {
        let quote = |quote: &str| quote.to_string();
        Substitutions {
            quotes: Some(Quotes {
                double_open: quote("“"),
                double_close: quote("”"),
                single_open: quote("‘"),
                single_close: quote("’"),
            }),
            replacements: vec![TextReplacement {
                shortcut: "omw".into(),
                text: "On my way!".into(),
            }],
        }
    }

    #[test]
    fn plans_nothing_where_the_text_is_not_the_typed_key() {
        let substitutions = english();
        let document = Document::new(["\"omw 👍🏽 é\n"]);
        let parsed = document.parsed(0).unwrap();
        let plan =
            |typed: Range<usize>, key| substitutions.plan(&parsed.text, &parsed.blocks, typed, key);
        assert_eq!(plan(0..1, '"').quote, Some((0..1, "“")));
        assert_eq!(plan(0..1, ' '), Planned::default());
        assert_eq!(plan(0..1, '\''), Planned::default());
        assert_eq!(
            plan(4..5, ' ').replacement,
            Some((1..4, "On my way!".to_string()))
        );
        assert_eq!(plan(4..5, '.'), Planned::default());
        assert_eq!(plan(4..5, '"'), Planned::default());
        for off_a_character in [5..6, 6..8, 14..15, 0..2, 0..99, 99..100] {
            assert_eq!(plan(off_a_character, ' '), Planned::default());
        }
    }
}
