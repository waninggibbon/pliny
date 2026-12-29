use std::ops::Range;

use icu_normalizer::properties::{
    CanonicalCombiningClassMapBorrowed, CanonicalDecompositionBorrowed, Decomposed,
};
use unicode_segmentation::GraphemeCursor;

use crate::{Document, Position, Selection, View, ViewBlock, ViewMode};

/// What the writer looks for in a draft. It matches the text that a view mode shows, whatever the
/// case of its letters and whatever accents they have, as the Mac's find bar does. A match never
/// goes from one paragraph, heading or table cell to another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Search {
    text: String,
    folded: String,
}

/// Text that matches a search, in bytes of a section's source. Hidden symbols at either end aren't
/// part of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Found {
    pub section: usize,
    pub range: Range<usize>,
}

impl Found {
    pub fn start(&self) -> Position {
        Position {
            section: self.section,
            offset: self.range.start,
        }
    }

    pub fn end(&self) -> Position {
        Position {
            section: self.section,
            offset: self.range.end,
        }
    }

    pub fn selection(&self) -> Selection {
        Selection {
            anchor: self.start(),
            head: self.end(),
        }
    }
}

impl Search {
    pub fn new(text: &str) -> Self {
        let mut folded = Folded::default();
        folded.push(text);
        Self {
            text: text.into(),
            folded: folded.text,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether it can't match anything, as when it's only accents.
    pub fn is_empty(&self) -> bool {
        self.folded.is_empty()
    }

    /// Every match, in order. A long draft takes a while.
    pub fn find_all(&self, document: &Document, mode: ViewMode) -> Vec<Found> {
        let mut found = Vec::new();
        for section in 0..document.section_count() {
            let Some(view) = View::new(document, section, mode) else {
                continue;
            };
            for block in view.blocks() {
                let ranges = self.in_block(block);
                found.extend(ranges.into_iter().map(|range| Found { section, range }));
            }
        }
        found
    }

    /// The first match that starts at a place or after it, or else the first of all.
    pub fn next(&self, document: &Document, mode: ViewMode, after: Position) -> Option<Found> {
        let later = self.first_from(document, mode, after);
        later.or_else(|| {
            (0..=after.section)
                .find_map(|section| self.first_in_section(document, mode, section, 0))
        })
    }

    /// The first match that starts at a place or after it.
    pub(crate) fn first_from(
        &self,
        document: &Document,
        mode: ViewMode,
        after: Position,
    ) -> Option<Found> {
        (after.section..document.section_count()).find_map(|section| {
            let from = if section == after.section {
                after.offset
            } else {
                0
            };
            self.first_in_section(document, mode, section, from)
        })
    }

    /// The last match that ends at a place or before it, or else the last of all.
    pub fn previous(&self, document: &Document, mode: ViewMode, before: Position) -> Option<Found> {
        let sections = document.section_count();
        let earlier = (0..=before.section).rev().find_map(|section| {
            let until = if section == before.section {
                before.offset
            } else {
                usize::MAX
            };
            self.last_in_section(document, mode, section, until)
        });
        earlier.or_else(|| {
            (before.section..sections)
                .rev()
                .find_map(|section| self.last_in_section(document, mode, section, usize::MAX))
        })
    }

    /// Whether the selection is exactly a match.
    pub fn is_selected(&self, document: &Document, mode: ViewMode, selection: Selection) -> bool {
        let (start, end) = (selection.start(), selection.end());
        if start.section != end.section || start == end {
            return false;
        }
        let Some(view) = View::new(document, start.section, mode) else {
            return false;
        };
        let index = view
            .blocks()
            .partition_point(|block| block.source.end < start.offset);
        view.blocks().get(index).is_some_and(|block| {
            let ranges = self.in_block(block);
            ranges.contains(&(start.offset..end.offset))
        })
    }

    fn first_in_section(
        &self,
        document: &Document,
        mode: ViewMode,
        section: usize,
        from: usize,
    ) -> Option<Found> {
        let view = View::new(document, section, mode)?;
        let first = view
            .blocks()
            .partition_point(|block| block.source.end < from);
        let blocks = view.blocks().range(first..)?;
        blocks.into_iter().find_map(|block| {
            let mut ranges = self.in_block(block).into_iter();
            let range = ranges.find(|range| range.start >= from)?;
            Some(Found { section, range })
        })
    }

    fn last_in_section(
        &self,
        document: &Document,
        mode: ViewMode,
        section: usize,
        until: usize,
    ) -> Option<Found> {
        let view = View::new(document, section, mode)?;
        let last = view
            .blocks()
            .partition_point(|block| block.source.start <= until);
        let blocks = view.blocks().range(..last)?;
        blocks.into_iter().rev().find_map(|block| {
            let mut ranges = self.in_block(block).into_iter().rev();
            let range = ranges.find(|range| range.end <= until)?;
            Some(Found { section, range })
        })
    }

    /// The source of each match in a block, in order.
    fn in_block(&self, block: &ViewBlock) -> Vec<Range<usize>> {
        if self.folded.is_empty() {
            return Vec::new();
        }
        let mut folded = Folded::default();
        folded.push(&block.text);
        let text = &block.text;
        let mut found: Vec<Range<usize>> = Vec::new();
        for (start, matched) in folded.text.match_indices(self.folded.as_str()) {
            let end = start + matched.len();
            let Some(screen) = folded.shown(start..end) else {
                continue;
            };
            let screen = whole_characters(text, screen);
            let overlaps = found.last().is_some_and(|last| screen.start < last.end);
            if !overlaps {
                found.push(screen);
            }
        }
        found
            .into_iter()
            .filter_map(|screen| block.source_range(&screen))
            .collect()
    }
}

/// Text without case or accents, with the place in the shown text where each byte of it came from.
#[derive(Default)]
struct Folded {
    text: String,
    /// For each byte of `text`, the character of the shown text that it's from.
    from: Vec<Range<usize>>,
}

impl Folded {
    fn push(&mut self, text: &str) {
        for (offset, character) in text.char_indices() {
            let place = offset..offset + character.len_utf8();
            if character.is_ascii() {
                self.push_character(character.to_ascii_lowercase(), &place);
                continue;
            }
            for lower in character.to_lowercase() {
                self.push_without_marks(lower, &place);
            }
        }
    }

    fn push_without_marks(&mut self, character: char, place: &Range<usize>) {
        match CanonicalDecompositionBorrowed::new().decompose(character) {
            Decomposed::Default => {
                if CanonicalCombiningClassMapBorrowed::new().get_u8(character) == 0 {
                    self.push_character(character, place);
                }
            }
            Decomposed::Singleton(other) => self.push_without_marks(other, place),
            Decomposed::Expansion(first, second) => {
                self.push_without_marks(first, place);
                self.push_without_marks(second, place);
            }
        }
    }

    fn push_character(&mut self, character: char, place: &Range<usize>) {
        self.text.push(character);
        let bytes = character.len_utf8();
        self.from.extend((0..bytes).map(|_| place.clone()));
    }

    /// The characters of the shown text that a stretch of this one is from.
    fn shown(&self, folded: Range<usize>) -> Option<Range<usize>> {
        let first = self.from.get(folded.start)?;
        let last = self.from.get(folded.end.checked_sub(1)?)?;
        Some(first.start..last.end)
    }
}

/// Grows a stretch of text so that it doesn't cut a character that's drawn as one, such as an
/// emoji with a skin tone or a letter with an accent of its own.
fn whole_characters(text: &str, range: Range<usize>) -> Range<usize> {
    let start = boundary_at_or_before(text, range.start);
    let end = boundary_at_or_after(text, range.end);
    start..end
}

fn boundary_at_or_before(text: &str, offset: usize) -> usize {
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    match cursor.is_boundary(text, 0) {
        Ok(true) => offset,
        Ok(false) => match cursor.prev_boundary(text, 0) {
            Ok(Some(boundary)) => boundary,
            _ => offset,
        },
        Err(_) => offset,
    }
}

fn boundary_at_or_after(text: &str, offset: usize) -> usize {
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    match cursor.is_boundary(text, 0) {
        Ok(true) => offset,
        Ok(false) => match cursor.next_boundary(text, 0) {
            Ok(Some(boundary)) => boundary,
            _ => offset,
        },
        Err(_) => offset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'a>(draft: &'a str, search: &str, mode: ViewMode) -> Vec<&'a str> {
        let document = Document::new([draft]);
        let search = Search::new(search);
        let found = search.find_all(&document, mode);
        found
            .iter()
            .map(|found| &draft[found.range.clone()])
            .collect()
    }

    #[test]
    fn finds_what_hidden_mode_shows() {
        let draft = "**bold** word, `code` and [a link](bold.md)";
        assert_eq!(found(draft, "bold word", ViewMode::Hidden), ["bold** word"]);
        assert_eq!(found(draft, "bold", ViewMode::Hidden), ["bold"]);
        assert_eq!(found(draft, "**", ViewMode::Hidden), Vec::<&str>::new());
        assert_eq!(
            found(draft, "code and a", ViewMode::Hidden),
            ["code` and [a"]
        );
    }

    #[test]
    fn finds_what_faded_mode_shows() {
        let draft = "**bold** word and [a link](bold.md)";
        assert_eq!(
            found(draft, "bold word", ViewMode::Faded),
            Vec::<&str>::new()
        );
        assert_eq!(found(draft, "bold", ViewMode::Faded), ["bold", "bold"]);
        assert_eq!(found(draft, "**", ViewMode::Faded), ["**", "**"]);
    }

    #[test]
    fn ignores_case_and_accents() {
        let draft = "Café, CAFE and cafe\u{301}, Ærø. Straße";
        assert_eq!(
            found(draft, "cafe", ViewMode::Hidden),
            ["Café", "CAFE", "cafe\u{301}"]
        );
        assert_eq!(found(draft, "CAFÉ", ViewMode::Hidden).len(), 3);
        assert_eq!(found(draft, "ærø", ViewMode::Hidden), ["Ærø"]);
        assert_eq!(found(draft, "straße", ViewMode::Hidden), ["Straße"]);
        assert_eq!(
            found(draft, "\u{301}", ViewMode::Hidden),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn finds_japanese_and_emoji_without_cutting_characters() {
        let draft = "日本語のテキストとがっこう。👍🏽 and 👍";
        assert_eq!(found(draft, "テキスト", ViewMode::Hidden), ["テキスト"]);
        assert_eq!(found(draft, "かっこう", ViewMode::Hidden), ["がっこう"]);
        assert_eq!(found(draft, "👍", ViewMode::Hidden), ["👍🏽", "👍"]);
        assert_eq!(found(draft, "🏽", ViewMode::Hidden), ["👍🏽"]);
    }

    #[test]
    fn a_match_stays_in_its_paragraph() {
        let draft = "one two\n\nthree\nfour";
        assert_eq!(
            found(draft, "two three", ViewMode::Hidden),
            Vec::<&str>::new()
        );
        assert_eq!(
            found(draft, "three four", ViewMode::Hidden),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn matches_never_overlap() {
        assert_eq!(found("aaaa", "aa", ViewMode::Hidden), ["aa", "aa"]);
    }

    #[test]
    fn next_and_previous_go_around() {
        let draft = "an apple and an ant";
        let document = Document::new([draft]);
        let search = Search::new("an");
        let at = |offset| Position { section: 0, offset };
        let next = |offset| search.next(&document, ViewMode::Hidden, at(offset));
        let previous = |offset| search.previous(&document, ViewMode::Hidden, at(offset));
        assert_eq!(next(0).map(|found| found.range), Some(0..2));
        assert_eq!(next(2).map(|found| found.range), Some(9..11));
        assert_eq!(next(17).map(|found| found.range), Some(0..2));
        assert_eq!(previous(13).map(|found| found.range), Some(9..11));
        assert_eq!(previous(1).map(|found| found.range), Some(16..18));
    }

    #[test]
    fn every_match_maps_to_the_whole_source_of_what_it_shows() {
        let drafts = [
            "a **b** c *d* ~~e~~ `f` [g](h) ![i](j) &amp; k\\*l [^1]\n\n[^1]: m",
            "> - one *two*\n>   three\n\n| a | **b** |\n|---|---|\n| c | d |\n",
            "---\ntitle: x\n---\n\n# Heading **x**\n\n```\ncode x\n```\n",
        ];
        for draft in drafts {
            let document = Document::new([draft]);
            for mode in [ViewMode::Hidden, ViewMode::Faded] {
                let view = View::new(&document, 0, mode).unwrap();
                for block in view.blocks() {
                    for (offset, character) in block.text.char_indices() {
                        let screen = offset..offset + character.len_utf8();
                        let source = block.source_range(&screen).unwrap();
                        assert!(draft.is_char_boundary(source.start), "{draft:?}");
                        assert!(draft.is_char_boundary(source.end), "{draft:?}");
                        assert!(!source.is_empty(), "{draft:?} {mode:?} {screen:?}");
                    }
                }
            }
        }
    }
}
