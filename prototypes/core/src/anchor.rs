//! Finding a commented passage again in text that changed while we weren't watching.
//!
//! A quote alone isn't enough: "the sea" may appear ten times. So each candidate gets a *context
//! score* from 0 to 1, which says how much the text around it resembles the text that was around
//! the passage. Unrelated prose scores about 0.3. If one side is intact and the other was
//! rewritten, the score is about 0.65.
//!
//! When we record a passage we also record its best *lookalike*: the highest context score of any
//! similar text elsewhere in the document. A later candidate has to beat that by a margin.
//! Otherwise, deleting one of two similar passages would move its comment to the other one.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::extent::{splits_word, whole_passage};

/// Characters of text kept on each side of a passage.
const CONTEXT_CHARS: usize = 32;
/// Lowest context score that counts as the same place.
const MIN_CONTEXT: f32 = 0.55;
/// Lowest context score for a comment that was already detached. Only the same text put back in the
/// same surroundings should pass.
const MIN_CONTEXT_DETACHED: f32 = 0.9;
/// How far ahead of its rivals the best candidate must be.
const MARGIN: f32 = 0.1;
/// Lowest similarity for a close match. At 0.75, one character in four may differ.
const MIN_SIMILARITY: f32 = 0.75;
/// A quote this long that appeared nowhere else is accepted even in new surroundings.
const DISTINCTIVE_CHARS: usize = 24;
/// Past this length we look for exact lookalikes only, to keep saves fast.
const MAX_LOOKALIKE_CHARS: usize = 500;

/// How a comment was matched to its passage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MatchMethod {
    /// The exact quote is where we left it, or the comment was placed there by hand.
    Position,
    /// The exact quote is somewhere else in the text.
    ExactQuote,
    /// The passage was edited. The range covers all of it, from the text that was before it to the
    /// text that was after it. `similarity` is at least 0.75. It is 1 minus the edit distance
    /// divided by the quote's length, measured on the part that matches best.
    CloseMatch { similarity: f32 },
}

/// The words of a passage and the text on either side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Passage {
    pub quote: String,
    pub prefix: String,
    pub suffix: String,
}

/// Everything saved about where a comment belongs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Anchor {
    pub start: usize,
    #[serde(flatten)]
    pub passage: Passage,
    /// The best context score of similar text elsewhere, or `None` if there was no similar text.
    pub lookalike: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoMatch {
    NotFound,
    Ambiguous,
}

impl Passage {
    /// `range` must be valid for `text`.
    pub fn capture(text: &str, range: &Range<usize>) -> Self {
        Self {
            quote: text[range.clone()].to_owned(),
            prefix: last_chars(&text[..range.start], CONTEXT_CHARS).to_owned(),
            suffix: first_chars(&text[range.end..], CONTEXT_CHARS).to_owned(),
        }
    }

    /// Finds the exact passage, in near-identical surroundings, touching `region`.
    pub fn find_restored(&self, text: &str, region: &Range<usize>) -> Option<Range<usize>> {
        let from = text.floor_char_boundary(region.start.saturating_sub(self.quote.len()));
        let to = text.ceil_char_boundary(region.end.saturating_add(self.quote.len()));
        let candidates = exact_matches(&text[from..to], &self.quote)
            .map(|r| r.start + from..r.end + from)
            .map(|r| (self.context_score(text, &r), r))
            .collect();
        match pick(candidates, |score| score >= MIN_CONTEXT_DETACHED) {
            Ok(Some(range)) => Some(range),
            _ => None,
        }
    }

    /// How much the text around `range` resembles the text around this passage. Each side counts in
    /// proportion to how much of it was recorded.
    fn context_score(&self, text: &str, range: &Range<usize>) -> f32 {
        let prefix_len = self.prefix.chars().count();
        let suffix_len = self.suffix.chars().count();
        let before = last_chars(&text[..range.start], prefix_len);
        let after = first_chars(&text[range.end..], suffix_len);
        let differences = distance(&self.prefix, before) + distance(&self.suffix, after);
        match prefix_len + suffix_len {
            0 => 0.0,
            total => 1.0 - differences as f32 / total as f32,
        }
    }

    /// The best context score of similar text in `text`, leaving out the passage itself.
    pub fn lookalike(&self, text: &str, own: Option<&Range<usize>>) -> Option<f32> {
        let elsewhere =
            |r: &Range<usize>| own.is_none_or(|own| r.end <= own.start || own.end <= r.start);
        let exact = exact_matches(text, &self.quote)
            .filter(elsewhere)
            .map(|r| self.context_score(text, &r));
        let mut close = Vec::new();
        if self.quote.chars().count() <= MAX_LOOKALIKE_CHARS {
            close = close_matches(text, &self.quote);
        }
        let close = close
            .iter()
            .filter(|found| elsewhere(&found.core))
            .map(|found| self.judge(text, found).0);
        exact.chain(close).reduce(f32::max)
    }

    /// Finds the whole passage around a close match and its context score. Takes the better of the
    /// scores around the whole and around the part that matched, so that a lookalike is never
    /// recorded as weaker than it could later appear.
    fn judge(&self, text: &str, found: &CloseMatch) -> (f32, Range<usize>) {
        let score = self.context_score(text, &found.core);
        if found.similarity == 1.0 {
            return (score, found.core.clone());
        }
        let whole = whole_passage(self, text, &found.core);
        (score.max(self.context_score(text, &whole)), whole)
    }
}

impl Anchor {
    /// `range` must be valid for `text`.
    pub fn capture(text: &str, range: &Range<usize>) -> Self {
        let passage = Passage::capture(text, range);
        let lookalike = passage.lookalike(text, Some(range));
        Self {
            start: range.start,
            passage,
            lookalike,
        }
    }

    /// Whether the quote is at the saved position. Always false for an empty quote, which only a
    /// damaged comments file can contain.
    pub fn is_at_start(&self, text: &str) -> bool {
        let quote = &self.passage.quote;
        let rest = text.get(self.start..);
        !quote.is_empty() && rest.is_some_and(|rest| rest.starts_with(quote))
    }

    pub fn range(&self) -> Range<usize> {
        self.start..self.start + self.passage.quote.len()
    }

    /// Finds the passage in `text`, or says why it can't be trusted.
    ///
    /// 1. Exact quotes, judged by context. The saved position wins if it is one of them and no
    ///    other looks as good. Position alone is never enough, because text inserted above can
    ///    slide a repeated phrase into the old spot.
    /// 2. Close matches, judged by context. Skipped if the comment was already detached.
    /// 3. A long quote that was unique before and is unique now, whatever surrounds it.
    pub fn locate(
        &self,
        text: &str,
        was_detached: bool,
    ) -> Result<(Range<usize>, MatchMethod), NoMatch> {
        let quote = &self.passage.quote;
        if quote.is_empty() {
            return Err(NoMatch::NotFound);
        }
        let min_context = if was_detached {
            MIN_CONTEXT_DETACHED
        } else {
            MIN_CONTEXT
        };
        let good = |score: f32| {
            score >= min_context && self.lookalike.is_none_or(|other| score > other + MARGIN)
        };
        let score = |range: Range<usize>| (self.passage.context_score(text, &range), range);

        let exact: Vec<_> = exact_matches(text, quote).map(score).collect();
        if let Some(range) = pick(exact.clone(), good)? {
            if !was_detached && let Some(grown) = self.grown_word(text, &range) {
                return Ok(grown);
            }
            let method = if range.start == self.start {
                MatchMethod::Position
            } else {
                MatchMethod::ExactQuote
            };
            return Ok((range, method));
        }

        let close = close_matches(text, quote);
        if !was_detached {
            let mut places: Vec<(f32, Range<usize>, f32)> = Vec::new();
            for found in &close {
                let (score, whole) = self.passage.judge(text, found);
                match places.last_mut() {
                    // Two parts of one edited passage are one place, not two rivals.
                    Some(last) if whole.start < last.1.end => {
                        if score > last.0 {
                            *last = (score, whole, found.similarity);
                        }
                    }
                    _ => places.push((score, whole, found.similarity)),
                }
            }
            let candidates = places.iter().map(|(score, r, _)| (*score, r.clone()));
            if let Some(range) = pick(candidates.collect(), good)? {
                let similarity = places
                    .iter()
                    .find(|(_, r, _)| *r == range)
                    .map_or(MIN_SIMILARITY, |place| place.2);
                return Ok((range, MatchMethod::CloseMatch { similarity }));
            }
        }

        let distinctive = quote.chars().count() >= DISTINCTIVE_CHARS;
        match exact.as_slice() {
            [(_, range)] if distinctive && self.lookalike.is_none() && close.len() <= 1 => {
                Ok((range.clone(), MatchMethod::ExactQuote))
            }
            _ if exact.iter().any(|(score, _)| *score >= min_context) => Err(NoMatch::Ambiguous),
            _ => Err(NoMatch::NotFound),
        }
    }

    /// Handles an exact match that now stops inside a longer word, as when "the sea" became "the
    /// seas". If the quote used to end between words and the whole new passage is still a close
    /// match, returns that.
    fn grown_word(&self, text: &str, range: &Range<usize>) -> Option<(Range<usize>, MatchMethod)> {
        let Passage {
            quote,
            prefix,
            suffix,
        } = &self.passage;
        let original = [prefix.as_str(), quote, suffix].concat();
        let (start, end) = (prefix.len(), prefix.len() + quote.len());
        let grew = (splits_word(text, range.start) && !splits_word(&original, start))
            || (splits_word(text, range.end) && !splits_word(&original, end));
        if !grew {
            return None;
        }
        let whole = whole_passage(&self.passage, text, range);
        let edits = distance(quote, &text[whole.clone()]);
        let similarity = 1.0 - edits as f32 / quote.chars().count() as f32;
        (similarity >= MIN_SIMILARITY).then_some((whole, MatchMethod::CloseMatch { similarity }))
    }
}

/// The best candidate that is `good`, unless another scores within [`MARGIN`] of it.
fn pick(
    mut candidates: Vec<(f32, Range<usize>)>,
    good: impl Fn(f32) -> bool,
) -> Result<Option<Range<usize>>, NoMatch> {
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut candidates = candidates.into_iter();
    let Some((best, range)) = candidates.next().filter(|(score, _)| good(*score)) else {
        return Ok(None);
    };
    match candidates.next() {
        Some((second, _)) if best - second < MARGIN => Err(NoMatch::Ambiguous),
        _ => Ok(Some(range)),
    }
}

/// Every place `quote` appears, overlaps included.
fn exact_matches(text: &str, quote: &str) -> impl Iterator<Item = Range<usize>> {
    let step = quote.chars().next().map_or(1, char::len_utf8);
    let mut from = 0;
    std::iter::from_fn(move || {
        let start = from + text.get(from..)?.find(quote)?;
        from = start + step;
        Some(start..start + quote.len())
    })
}

/// A stretch of text that resembles a quote.
struct CloseMatch {
    /// The stretch that takes the fewest edits. It may stop short of the passage's real ends.
    core: Range<usize>,
    similarity: f32,
}

/// Places where `quote` appears with at most a quarter of its characters changed, and how similar
/// each is. Where matches overlap, only the best is kept.
///
/// This is Sellers' algorithm: edit distance where the match may start anywhere in the text. It
/// takes time proportional to quote length times text length.
fn close_matches(text: &str, quote: &str) -> Vec<CloseMatch> {
    let quote: Vec<char> = quote.chars().collect();
    let length = quote.len();
    let similarity = |distance: usize| 1.0 - distance as f32 / length as f32;

    // cells[i] is the cheapest way to match the first i quote characters against text ending
    // here: (edits, byte where the match starts).
    let mut cells: Vec<(usize, usize)> = (0..=length).map(|i| (i, 0)).collect();
    let mut found: Vec<(Range<usize>, usize)> = Vec::new();
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        let mut diagonal = std::mem::replace(&mut cells[0], (0, end));
        // A match that starts with this character starts at `at`, not after it.
        diagonal.1 = at;
        for i in 1..=length {
            let substitute = (diagonal.0 + usize::from(quote[i - 1] != c), diagonal.1);
            let skip_text = (cells[i].0 + 1, cells[i].1);
            let skip_quote = (cells[i - 1].0 + 1, cells[i - 1].1);
            let best = [substitute, skip_text, skip_quote]
                .into_iter()
                .min_by_key(|cell| cell.0)
                .unwrap_or(substitute);
            diagonal = std::mem::replace(&mut cells[i], best);
        }
        let (distance, start) = cells[length];
        if length == 0 || start >= end || similarity(distance) < MIN_SIMILARITY {
            continue;
        }
        match found.last_mut() {
            Some((last, last_distance)) if start < last.end => {
                if distance < *last_distance {
                    (*last, *last_distance) = (start..end, distance);
                }
            }
            _ => found.push((start..end, distance)),
        }
    }
    found
        .into_iter()
        .map(|(core, distance)| CloseMatch {
            core,
            similarity: similarity(distance),
        })
        .collect()
}

/// Edit distance in characters.
pub(crate) fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let best = (diagonal + usize::from(x != *y))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            diagonal = std::mem::replace(&mut row[j + 1], best);
        }
    }
    row[b.len()]
}

pub(crate) fn first_chars(text: &str, count: usize) -> &str {
    let end = text
        .char_indices()
        .nth(count)
        .map_or(text.len(), |(i, _)| i);
    &text[..end]
}

pub(crate) fn last_chars(text: &str, count: usize) -> &str {
    let Some(skip) = count.checked_sub(1) else {
        return "";
    };
    let start = text.char_indices().rev().nth(skip).map_or(0, |(i, _)| i);
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_matches_report_exact_boundaries() {
        let found = close_matches("xx the gray boat yy", "the grey boat");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].core, 3..16);
        assert!((found[0].similarity - 12.0 / 13.0).abs() < 1e-6);
        assert_eq!(close_matches("日本の海は青い", "海は青い")[0].core, 9..21);
        assert!(close_matches("nothing like it here", "the grey boat").is_empty());
        assert!(close_matches("", "a").is_empty());
        assert!(close_matches("abc", "").is_empty());
    }

    #[test]
    fn distance_counts_characters() {
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("café", "cafe"), 1);
        assert_eq!(distance("", "abc"), 3);
    }
}
