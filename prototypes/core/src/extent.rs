//! Working out where an edited passage begins and ends.
//!
//! The close-match search finds the stretch of text that costs the fewest edits, and that stretch
//! can stop short. If "The lamp was old" becomes "The lamp was very old", dropping "old" is cheaper
//! than spanning "very old". So once the search has found the place, we line up the old words, with
//! their surroundings, against the new ones. The surroundings show where the passage stops.
//!
//! The result also decides where to compare the surroundings when judging a match. Comparing them
//! from an end that stopped short would make the right place look wrong.

use std::ops::Range;

use crate::anchor::{Passage, distance, first_chars, last_chars};

/// Points per character. An unchanged word earns [`KEPT`], and every new character we have to step
/// over to reach the next word costs [`SKIPPED`]. That lets a match continue past inserted words
/// without reaching for a stray "the" in another sentence.
const KEPT: usize = 128;
const SKIPPED: usize = 64;
/// Extra for a word of the surroundings. It only breaks ties: when the words on both sides of the
/// passage's edge are the same and one is gone, the one left counts as outside.
const OUTSIDE: usize = 1;
/// At the very start or end of a document there are no surroundings to stop at, so a rewritten edge
/// may gain at most this many words.
const EXTRA_AT_DOCUMENT_EDGE: usize = 2;

/// Finds the whole edited passage, given `core`, the part of it that matched in `text`.
pub(crate) fn whole_passage(passage: &Passage, text: &str, core: &Range<usize>) -> Range<usize> {
    let quote = &passage.quote;
    let trimmed = trim(text, core);
    let old = [&passage.prefix, quote, &passage.suffix]
        .map(String::as_str)
        .concat();
    let quoted = passage.prefix.len()..passage.prefix.len() + quote.len();
    let reach = quote.chars().count() + 3 * old.chars().count().min(64);
    let from = core.start - last_chars(&text[..core.start], reach).len();
    let to = core.end + first_chars(&text[core.end..], reach).len();
    let new = &text[from..to];

    let old_words = words(&old);
    let new_words = words(new);
    let first = old_words.partition_point(|w| w.end <= quoted.start);
    let after = old_words.partition_point(|w| w.start < quoted.end);
    let matches = align(&old, &old_words, new, &new_words, first..after);
    let in_quote = |(i, _): &&(usize, usize)| (first..after).contains(i);
    let (Some(&(first_old, first_new)), Some(&(last_old, last_new))) = (
        matches.iter().find(in_quote),
        matches.iter().rfind(in_quote),
    ) else {
        return trimmed;
    };

    let unchanged = |i: usize, j: usize| old[old_words[i].clone()] == new[new_words[j].clone()];
    let before = matches.iter().rfind(|(i, _)| *i < first);
    let head = Edge {
        lost: first_old - first,
        changed: !unchanged(first_old, first_new),
        context: before.map(|&(i, j)| (first - 1 - i, first_new - 1 - j)),
        to_document_edge: (first == 0
            && from == 0
            && !new[..new_words[first_new].start].contains('\n'))
        .then_some(first_new),
    };
    let next = matches.iter().find(|(i, _)| *i >= after);
    let tail = Edge {
        lost: after - 1 - last_old,
        changed: !unchanged(last_old, last_new),
        context: next.map(|&(i, j)| (i - after, j - last_new - 1)),
        to_document_edge: (after == old_words.len()
            && to == text.len()
            && !new[new_words[last_new].end..].trim_end().contains('\n'))
        .then_some(new_words.len() - last_new - 1),
    };
    let mut start = new_words[first_new - head.words_to_take()].start;
    let mut end = new_words[last_new + tail.words_to_take()].end;

    // A quote that began or ended inside a word still does, if that part of the word is still there.
    if head.is_settled() && old_words[first].start < quoted.start {
        let part = &old[quoted.start..old_words[first].end];
        if new[..new_words[first_new].end].ends_with(part) {
            start = new_words[first_new].end - part.len();
        }
    }
    if tail.is_settled() && old_words[after - 1].end > quoted.end {
        let part = &old[old_words[after - 1].start..quoted.end];
        if new[new_words[last_new].start..].starts_with(part) {
            end = new_words[last_new].start + part.len();
        }
    }
    // The same for a quote that included the spaces at its ends.
    let spaces = &quote[..quote.len() - quote.trim_start().len()];
    if new[..start].ends_with(spaces) {
        start -= spaces.len();
    }
    let spaces = &quote[quote.trim_end().len()..];
    if new[end..].starts_with(spaces) {
        end += spaces.len();
    }

    let whole = start + from..end + from;
    let overlaps = whole.start < core.end && core.start < whole.end;
    if start < end && overlaps {
        whole
    } else {
        trimmed
    }
}

/// What happened at one end of the passage. Counts are in words.
struct Edge {
    /// Quoted words at this end that are gone.
    lost: usize,
    /// The outermost quoted word that survived was altered.
    changed: bool,
    /// The nearest surviving word of the surroundings: how many old words before it are gone, and
    /// how many new words lie between it and the passage.
    context: Option<(usize, usize)>,
    /// New words between the passage and the start or end of the document, if it used to reach
    /// that far and still could.
    to_document_edge: Option<usize>,
}

impl Edge {
    /// How many of the new words just outside the surviving ones belong to the passage.
    ///
    /// If the outermost quoted word is intact, none do: new words beside it are outside, as they
    /// would be if typed there in the editor.
    fn words_to_take(&self) -> usize {
        match (self.context, self.to_document_edge) {
            _ if self.lost == 0 && !self.changed => 0,
            // The surroundings are intact, so everything up to them replaced the lost words.
            (Some((0, between)), _) => between,
            // The surroundings changed as well. Take one new word for each lost one.
            (Some((_, between)), _) => between.min(self.lost),
            (None, Some(between))
                if self.lost > 0 && between <= self.lost + EXTRA_AT_DOCUMENT_EDGE =>
            {
                between
            }
            (None, _) => 0,
        }
    }

    fn is_settled(&self) -> bool {
        self.lost == 0 && self.words_to_take() == 0
    }
}

/// Pairs old words with new ones, in order, for the highest score. A pair is either the same word
/// or two that share most of their letters.
fn align(
    old: &str,
    old_words: &[Range<usize>],
    new: &str,
    new_words: &[Range<usize>],
    quoted: Range<usize>,
) -> Vec<(usize, usize)> {
    #[derive(Clone, Copy)]
    enum Step {
        Stop,
        Pair,
        SkipOld,
        SkipNew,
    }
    let width = new_words.len() + 1;
    let mut steps = vec![Step::Stop; (old_words.len() + 1) * width];
    let mut row = vec![0_usize; width];
    let mut best = (0, 0, 0);
    for (i, old_word) in old_words.iter().enumerate() {
        let bonus = if quoted.contains(&i) { 0 } else { OUTSIDE };
        let mut diagonal = 0;
        for (j, new_word) in new_words.iter().enumerate() {
            let (a, b) = (&old[old_word.clone()], &new[new_word.clone()]);
            let shared = shared_letters(a, b);
            let pair = if shared > 0 {
                diagonal + (KEPT + bonus) * shared
            } else {
                0
            };
            let skip_old = row[j + 1];
            let skip_new = row[j].saturating_sub(SKIPPED * b.chars().count());
            // When a repeated word could be either copy, words before the passage take the first and
            // words after it take the last, so that both copies aren't pushed outside.
            let beats_skip = pair > skip_new || (pair == skip_new && i >= quoted.start);
            let (score, step) = if pair > 0 && pair >= skip_old && beats_skip {
                (pair, Step::Pair)
            } else if skip_old >= skip_new {
                (skip_old, Step::SkipOld)
            } else {
                (skip_new, Step::SkipNew)
            };
            diagonal = row[j + 1];
            row[j + 1] = score;
            steps[(i + 1) * width + j + 1] = if score == 0 { Step::Stop } else { step };
            if score > best.0 {
                best = (score, i + 1, j + 1);
            }
        }
    }

    let (_, mut i, mut j) = best;
    let mut pairs = Vec::new();
    loop {
        match steps[i * width + j] {
            Step::Stop => break,
            Step::Pair => {
                (i, j) = (i - 1, j - 1);
                pairs.push((i, j));
            }
            Step::SkipOld => i -= 1,
            Step::SkipNew => j -= 1,
        }
    }
    pairs.reverse();
    pairs
}

/// Letters two words have in common, or 0 unless that's over two thirds of the longer one. Short
/// words have to be identical, or "out" would pair with "but".
fn shared_letters(a: &str, b: &str) -> usize {
    let longest = a.chars().count().max(b.chars().count());
    if a == b {
        return longest;
    }
    let shared = longest - distance(a, b);
    if shared * 3 > longest * 2 { shared } else { 0 }
}

/// Splits text into words and punctuation marks, leaving out spaces. Chinese and Japanese don't
/// put spaces between words, so each of their characters counts as a word.
fn words(text: &str) -> Vec<Range<usize>> {
    let mut words: Vec<Range<usize>> = Vec::new();
    let mut previous = None;
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        match words.last_mut() {
            Some(word) if previous.is_some_and(|p| belong_together(p, c)) => word.end = end,
            _ if c.is_whitespace() => {}
            _ => words.push(at..end),
        }
        previous = Some(c);
    }
    words
}

/// Whether the position `at` in `text` is inside a word.
pub(crate) fn splits_word(text: &str, at: usize) -> bool {
    let sides = (text[..at].chars().next_back(), text[at..].chars().next());
    matches!(sides, (Some(before), Some(after)) if belong_together(before, after))
}

fn belong_together(before: char, after: char) -> bool {
    const JOINER: char = '\u{200d}';
    // Combining accents, joiners, emoji variations and skin tones attach to what precedes them.
    let attaches = matches!(after, '\u{300}'..='\u{36f}' | JOINER | '\u{fe00}'..='\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}');
    let is_accent = matches!(before, '\u{300}'..='\u{36f}');
    if before.is_whitespace() || after.is_whitespace() {
        return false;
    }
    attaches || before == JOINER || ((is_letter(before) || is_accent) && is_letter(after))
}

/// A letter or digit from a script that puts spaces between words.
fn is_letter(c: char) -> bool {
    let unspaced = matches!(c,
        '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}');
    c.is_alphanumeric() && !unspaced
}

fn trim(text: &str, range: &Range<usize>) -> Range<usize> {
    let words = &text[range.clone()];
    let start = range.start + words.len() - words.trim_start().len();
    let end = range.start + words.trim_end().len();
    if start < end {
        start..end
    } else {
        range.clone()
    }
}
