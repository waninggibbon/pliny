//! Keeps each line's own ending while the editor works in LF.
//!
//! Editor text and file text differ only in how line breaks are written. So saving means deciding,
//! for every `\n` in the edited text, which ending it should have. We compare the edited text with
//! the text we loaded: a break that was there before keeps its ending, and a new one copies the
//! break before it (or after it, if it is the first).

use std::borrow::Cow;

use similar::{Algorithm, DiffTag, capture_diff_slices};

/// Compare pieces only while `old pieces * new pieces` stays under this, so that a full rewrite of
/// a huge file can't stall a save. Past it, breaks are paired in order.
const DIFF_LIMIT: usize = 10_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Lf,
    CrLf,
    Cr,
}

impl Ending {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

/// Turns CRLF and lone CR into LF, the same way CodeMirror does when it loads text.
pub fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(split(text).0)
    } else {
        Cow::Borrowed(text)
    }
}

/// Splits file text into LF text and the ending of each of its line breaks, in order.
pub(crate) fn split(raw: &str) -> (String, Vec<Ending>) {
    let mut text = String::with_capacity(raw.len());
    let mut endings = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let ending = match c {
            '\n' => Ending::Lf,
            '\r' if chars.next_if_eq(&'\n').is_some() => Ending::CrLf,
            '\r' => Ending::Cr,
            _ => {
                text.push(c);
                continue;
            }
        };
        text.push('\n');
        endings.push(ending);
    }
    (text, endings)
}

/// Writes LF text with one ending per line break. The reverse of [`split`].
pub(crate) fn join(text: &str, endings: &[Ending]) -> String {
    let mut out = String::with_capacity(text.len() + endings.len());
    let mut endings = endings.iter().copied();
    for line in text.split_inclusive('\n') {
        let Some(content) = line.strip_suffix('\n') else {
            out.push_str(line);
            break;
        };
        out.push_str(content);
        let mut ending = endings.next().unwrap_or(Ending::Lf);
        // A lone CR, an empty line, then LF would read back as a single CRLF and lose a line.
        if ending == Ending::Lf && content.is_empty() && out.ends_with('\r') {
            ending = Ending::Cr;
        }
        out.push_str(ending.as_str());
    }
    out
}

/// Chooses an ending for every line break in `new`, given the text and endings it was edited from.
pub(crate) fn carry_over(old: &str, old_endings: &[Ending], new: &str) -> Vec<Ending> {
    let mut aligner = Aligner {
        old: old_endings.iter().copied(),
        new: Vec::with_capacity(old_endings.len()),
    };
    aligner.compare_lines(old, new);
    fill_gaps(aligner.new)
}

struct Aligner<I> {
    old: I,
    new: Vec<Option<Ending>>,
}

impl<I: Iterator<Item = Ending>> Aligner<I> {
    /// The next `count` breaks are the same in both texts.
    fn keep(&mut self, count: usize) {
        self.replace(count, count);
    }

    /// `old_count` breaks became `new_count`. Pair them in order and leave any extra ones open.
    fn replace(&mut self, old_count: usize, new_count: usize) {
        let mut old: Vec<_> = self.old.by_ref().take(old_count).map(Some).collect();
        old.resize(new_count, None);
        self.new.append(&mut old);
    }

    /// Matches whole lines, so that an untouched line always keeps its ending.
    fn compare_lines(&mut self, old: &str, new: &str) {
        let (old, new) = (lines(old), lines(new));
        self.compare(&old, &new, |aligner, old, new| {
            aligner.compare_words(&old.concat(), &new.concat());
        });
    }

    /// Matches characters at both ends, then words, inside lines that differ.
    fn compare_words(&mut self, old: &str, new: &str) {
        let prefix = common_prefix(old, new);
        let suffix = common_suffix(&old[prefix..], &new[prefix..]);
        let old_middle = words(&old[prefix..old.len() - suffix]);
        let new_middle = words(&new[prefix..new.len() - suffix]);
        self.keep(breaks(&old[..prefix]));
        self.compare(&old_middle, &new_middle, Self::replace_pieces);
        self.keep(breaks(&old[old.len() - suffix..]));
    }

    /// Diffs two lists of pieces, handing each part that differs to `on_change`.
    fn compare(
        &mut self,
        old: &[&str],
        new: &[&str],
        on_change: impl Fn(&mut Self, &[&str], &[&str]),
    ) {
        let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let (kept, old) = old.split_at(prefix);
        let new = &new[prefix..];
        self.keep(count_breaks(kept));

        let suffix = old.iter().rev().zip(new.iter().rev());
        let suffix = suffix.take_while(|(a, b)| a == b).count();
        let (old, kept) = old.split_at(old.len() - suffix);
        let new = &new[..new.len() - suffix];
        if old.len().saturating_mul(new.len()) > DIFF_LIMIT {
            self.replace_pieces(old, new);
        } else {
            for op in capture_diff_slices(Algorithm::Myers, old, new) {
                let (old, new) = (&old[op.old_range()], &new[op.new_range()]);
                match op.tag() {
                    DiffTag::Equal => self.keep(count_breaks(old)),
                    _ => on_change(self, old, new),
                }
            }
        }
        self.keep(count_breaks(kept));
    }

    fn replace_pieces(&mut self, old: &[&str], new: &[&str]) {
        self.replace(count_breaks(old), count_breaks(new));
    }
}

fn fill_gaps(endings: Vec<Option<Ending>>) -> Vec<Ending> {
    let mut nearby = endings
        .iter()
        .copied()
        .flatten()
        .next()
        .unwrap_or(Ending::Lf);
    endings
        .into_iter()
        .map(|ending| {
            nearby = ending.unwrap_or(nearby);
            nearby
        })
        .collect()
}

fn breaks(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
}

fn count_breaks(pieces: &[&str]) -> usize {
    pieces.iter().map(|piece| breaks(piece)).sum()
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Splits into runs of letters and digits, with every other character on its own.
fn words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = 0;
    let mut in_word = false;
    for (i, c) in text.char_indices() {
        let is_word = c.is_alphanumeric();
        if i > start && !(in_word && is_word) {
            words.push(&text[start..i]);
            start = i;
        }
        in_word = is_word;
    }
    if start < text.len() {
        words.push(&text[start..]);
    }
    words
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum()
}

fn common_suffix(a: &str, b: &str) -> usize {
    a.chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(raw: &str, edited: &str) -> String {
        let (text, endings) = split(raw);
        join(edited, &carry_over(&text, &endings, edited))
    }

    #[test]
    fn joining_two_lines_keeps_the_second_lines_ending() {
        assert_eq!(save("a\r\nb\nc", "ab\nc"), "ab\nc");
        assert_eq!(save("a\nb\r\nc", "ab\nc"), "ab\r\nc");
    }

    #[test]
    fn new_lines_copy_the_break_before_them() {
        assert_eq!(save("a\r\nb\nc\n", "a\nnew\nb\nc\n"), "a\r\nnew\r\nb\nc\n");
        assert_eq!(save("a\r\nb\nc\n", "a\nb\nnew\nc\n"), "a\r\nb\nnew\nc\n");
        assert_eq!(save("a\r\nb", "a\nb\nc"), "a\r\nb\r\nc");
    }

    #[test]
    fn a_new_first_line_copies_the_break_after_it() {
        assert_eq!(save("a\r\nb\n", "x\na\nb\n"), "x\r\na\r\nb\n");
    }

    #[test]
    fn a_file_with_no_breaks_gets_lf() {
        assert_eq!(save("a", "a\nb"), "a\nb");
    }

    #[test]
    fn edits_far_apart_leave_the_lines_between_alone() {
        let raw = "one\r\ntwo\nthree\rfour\r\nfive\nsix\r\n";
        assert_eq!(
            save(raw, "ONE\ntwo\nthree\nfour\nfive\nSIX\n"),
            "ONE\r\ntwo\nthree\rfour\r\nfive\nSIX\r\n"
        );
        assert_eq!(
            save(raw, "new\none\ntwo\nfour\nfive\nend\nsix\n"),
            "new\r\none\r\ntwo\nfour\r\nfive\nend\nsix\r\n"
        );
    }

    #[test]
    fn edits_on_neighbouring_lines_keep_the_break_between() {
        assert_eq!(
            save("the cat\r\nthe dog\nend", "the cow\nthe pig\nend"),
            "the cow\r\nthe pig\nend"
        );
    }

    #[test]
    fn a_cr_before_an_emptied_lf_line_stays_two_breaks() {
        let saved = save("a\rb\nc", "a\n\nc");
        assert_eq!(split(&saved).0, "a\n\nc");
    }

    #[test]
    fn a_huge_rewrite_falls_back_to_pairing() {
        let raw = "old\r\n".repeat(4_000);
        let edited = "new\n".repeat(4_001);
        assert_eq!(save(&raw, &edited), "new\r\n".repeat(4_001));
    }
}
