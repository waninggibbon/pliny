//! Where the cursor goes next, for movement that depends only on the text.
//!
//! A character here is a grapheme cluster: what a reader sees as one character, such as an emoji
//! with a skin tone or a letter with its accent.

use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

pub fn next_character(text: &str, offset: usize) -> usize {
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    match cursor.next_boundary(text, 0) {
        Ok(Some(next)) => next,
        _ => text.len(),
    }
}

pub fn previous_character(text: &str, offset: usize) -> usize {
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    match cursor.prev_boundary(text, 0) {
        Ok(Some(previous)) => previous,
        _ => 0,
    }
}

/// The nearest place at or before `offset` where the cursor can stand.
pub fn snap(text: &str, offset: usize) -> usize {
    let offset = text.floor_char_boundary(offset);
    match GraphemeCursor::new(offset, text.len(), true).is_boundary(text, 0) {
        Ok(true) => offset,
        _ => previous_character(text, offset),
    }
}

/// The line around `offset`, without its line break.
pub fn line(text: &str, offset: usize) -> Range<usize> {
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    start..end
}

fn is_word(segment: &str) -> bool {
    segment.chars().any(char::is_alphanumeric)
}

/// The end of the next word, as Option-Right goes.
pub fn next_word_end(text: &str, offset: usize) -> usize {
    let mut from = offset;
    loop {
        let line = line(text, from);
        let segments = text[line.clone()].split_word_bound_indices();
        for (i, segment) in segments {
            let end = line.start + i + segment.len();
            if end > offset && is_word(segment) {
                return end;
            }
        }
        if line.end == text.len() {
            return text.len();
        }
        from = line.end + 1;
    }
}

/// The start of the previous word, as Option-Left goes.
pub fn previous_word_start(text: &str, offset: usize) -> usize {
    let mut from = offset;
    loop {
        let line = line(text, from);
        let segments = text[line.clone()].split_word_bound_indices().rev();
        for (i, segment) in segments {
            let start = line.start + i;
            if start < offset && is_word(segment) {
                return start;
            }
        }
        match line.start.checked_sub(1) {
            Some(end_of_previous) => from = end_of_previous,
            None => return 0,
        }
    }
}

/// What a double click at `offset` selects: a word, or the run of spaces or symbol there.
pub fn word_at(text: &str, offset: usize) -> Range<usize> {
    let line = line(text, offset);
    let segments = text[line.clone()].split_word_bound_indices();
    let mut before = offset..offset;
    for (i, segment) in segments {
        let range = line.start + i..line.start + i + segment.len();
        if range.contains(&offset) {
            // Between a word and what follows it, the word is the better guess.
            let prefers_before = range.start == offset
                && !is_word(segment)
                && before.end == offset
                && is_word(&text[before.clone()]);
            return if prefers_before { before } else { range };
        }
        before = range;
    }
    before
}

/// What a triple click at `offset` selects: the line and its line break.
pub fn paragraph_at(text: &str, offset: usize) -> Range<usize> {
    let line = line(text, offset);
    line.start..(line.end + 1).min(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_are_whole_graphemes() {
        let text = "a👩🏽‍🔧e\u{301}\nz";
        let mut offsets = vec![0];
        while *offsets.last().unwrap() < text.len() {
            offsets.push(next_character(text, *offsets.last().unwrap()));
        }
        assert_eq!(offsets, [0, 1, 16, 19, 20, 21]);
        for pair in offsets.windows(2) {
            assert_eq!(previous_character(text, pair[1]), pair[0]);
        }
        assert_eq!(previous_character(text, 0), 0);
        assert_eq!(snap(text, 7), 1);
        assert_eq!(snap(text, 17), 16);
        assert_eq!(snap(text, 99), 21);
    }

    #[test]
    fn words_skip_spaces_symbols_and_lines() {
        let text = "One **two**, isn't\n\n- three";
        let mut ends = vec![0];
        while *ends.last().unwrap() < text.len() {
            ends.push(next_word_end(text, *ends.last().unwrap()));
        }
        let words: Vec<&str> = ends.windows(2).map(|w| &text[w[0]..w[1]]).collect();
        assert_eq!(words, ["One", " **two", "**, isn't", "\n\n- three"]);
        let mut at = text.len();
        let mut starts = Vec::new();
        while at > 0 {
            at = previous_word_start(text, at);
            starts.push(at);
        }
        assert_eq!(starts, [22, 13, 6, 0]);
    }

    #[test]
    fn double_and_triple_clicks() {
        let text = "One two!\nnext";
        let word = |offset| &text[word_at(text, offset)];
        assert_eq!(
            [0, 2, 3, 4, 7, 8, 9].map(word),
            ["One", "One", "One", "two", "two", "!", "next"]
        );
        assert_eq!(word_at("", 0), 0..0);
        assert_eq!(word_at("a\n\nb", 2), 2..2);
        assert_eq!(&text[paragraph_at(text, 3)], "One two!\n");
        assert_eq!(&text[paragraph_at(text, 10)], "next");
    }
}
