use std::ops::Range;

use crate::{
    block_list::BlockList,
    markdown::{Block, BlockKind, RunKind, Shown},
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
    pub replacement: Option<(Range<usize>, &'a str)>,
    pub quote: Option<(Range<usize>, &'a str)>,
}

/// Characters after which a quote opens, besides a space, the start of a paragraph and the
/// language's own opening quotes.
const OPENERS: [char; 15] = [
    '(', '[', '{', '<', '—', '–', '（', '［', '｛', '「', '『', '【', '〈', '《', '〔',
];

/// Characters that end a word, so that a shortcut before them is replaced. A space does too.
const WORD_ENDS: [char; 19] = [
    '.', ',', '!', '?', ';', ':', ')', ']', '}', '"', '…', '。', '、', '，', '！', '？', '：',
    '；', '）',
];

impl Substitutions {
    pub fn is_empty(&self) -> bool {
        self.quotes.is_none() && self.replacements.is_empty()
    }

    /// What changes after `typed` went in at these bytes of a section, if they're prose. Only a key
    /// that types one character counts.
    pub(crate) fn plan(
        &self,
        text: &str,
        blocks: &BlockList<Block>,
        typed: Range<usize>,
    ) -> Planned<'_> {
        let Some(key) = text.get(typed.clone()).and_then(only_character) else {
            return Planned::default();
        };
        let index = blocks.partition_point(|block| block.source.end < typed.end);
        let Some(block) = blocks.get(index).filter(|block| has_prose(block, &typed)) else {
            return Planned::default();
        };
        if !is_plain_prose(block, &typed) {
            return Planned::default();
        }
        let end = symbols_before(block, typed.start);
        let replacement = if key.is_whitespace() || WORD_ENDS.contains(&key) {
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
            let opens = || opens(shown_before(text, block, typed.start), quotes);
            let quote = match key {
                '"' if opens() => &quotes.double_open,
                '"' => &quotes.double_close,
                '\'' if opens() => &quotes.single_open,
                '\'' => &quotes.single_close,
                _ => return None,
            };
            Some((typed.clone(), quote.as_str()))
        });
        Planned { replacement, quote }
    }

    /// The longest shortcut that ends at `end` and starts a word, where the character before it
    /// `fits`.
    fn shortcut_before(
        &self,
        text: &str,
        block: &Block,
        end: usize,
        fits: impl Fn(Option<char>) -> bool,
    ) -> Option<(Range<usize>, &str)> {
        let before = text.get(block.source.start..end)?;
        let found = self.replacements.iter().filter_map(|replacement| {
            let shortcut = &replacement.shortcut;
            let is_usable = !shortcut.is_empty()
                && *shortcut != replacement.text
                && !replacement.text.contains(['\n', '\r']);
            if !is_usable || !before.ends_with(shortcut.as_str()) {
                return None;
            }
            let range = end.checked_sub(shortcut.len())?..end;
            let before = shown_before(text, block, range.start);
            let is_word = !before.is_some_and(char::is_alphanumeric) && fits(before);
            (is_word && is_plain_prose(block, &range)).then_some((range, replacement.text.as_str()))
        });
        found.max_by_key(|(range, _)| range.len())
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

/// The last character that a reader sees before a place in a block, leaving out markdown symbols
/// whether they show or not. An image or a footnote reference counts as a character that isn't a
/// letter.
fn shown_before(text: &str, block: &Block, offset: usize) -> Option<char> {
    let mut shown = None;
    for span in &block.spans {
        if span.source.start >= offset {
            break;
        }
        let last = match (&span.shown, &span.kind) {
            (Shown::Symbol | Shown::Open(_) | Shown::Close(_), _) => continue,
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

fn opens(before: Option<char>, quotes: &Quotes) -> bool {
    let Some(before) = before else {
        return true;
    };
    let is_opening_quote = [&quotes.double_open, &quotes.single_open]
        .iter()
        .any(|quote| quote.ends_with(before));
    before.is_whitespace() || OPENERS.contains(&before) || is_opening_quote
}
