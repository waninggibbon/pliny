use std::ops::Range;

use icu_normalizer::properties::{
    CanonicalCombiningClassMapBorrowed, CanonicalDecompositionBorrowed, Decomposed,
};
use unicode_segmentation::GraphemeCursor;

use crate::{BlockKind, Document, Position, Run, RunKind, Selection, View, ViewBlock, ViewMode};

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
        let holds_start = |block: &&ViewBlock| block.source.contains(&start.offset);
        let mut blocks = view.blocks().iter().filter(holds_start);
        blocks.any(|block| self.in_block(block).contains(&(start.offset..end.offset)))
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
        let found = self.shown_in_block(block).into_iter();
        found.map(|(_, source)| source).collect()
    }

    /// What each block shows once every match in it shows `text` instead.
    pub(crate) fn shown_after(&self, view: &View, text: &str) -> Vec<String> {
        let blocks = view.blocks().iter();
        let shown = blocks.map(|block| {
            let mut shown = String::new();
            let mut end = 0;
            for (screen, _) in self.shown_in_block(block) {
                shown.push_str(block.text.get(end..screen.start).unwrap_or(""));
                shown.push_str(text);
                end = screen.end;
            }
            shown.push_str(block.text.get(end..).unwrap_or(""));
            shown
        });
        shown.collect()
    }

    /// Each match in a block, in order, as a stretch of its text and of the source.
    fn shown_in_block(&self, block: &ViewBlock) -> Vec<(Range<usize>, Range<usize>)> {
        if self.folded.is_empty() {
            return Vec::new();
        }
        let mut folded = Folded::default();
        folded.push(&block.text);
        let text = &block.text;
        let mut found: Vec<Range<usize>> = Vec::new();
        let mut searched = 0;
        while let Some(rest) = folded.text.get(searched..)
            && let Some(start) = rest.find(self.folded.as_str())
        {
            let start = searched + start;
            let end = start + self.folded.len();
            if folded.splits_character(start) || folded.splits_character(end) {
                let first = folded
                    .text
                    .get(start..)
                    .and_then(|rest| rest.chars().next());
                searched = start + first.map_or(1, char::len_utf8);
                continue;
            }
            searched = end;
            let Some(screen) = folded.shown(start..end) else {
                continue;
            };
            let screen = whole_characters(text, screen);
            let overlaps = found.last().is_some_and(|last| screen.start < last.end);
            if !overlaps && !stands_for_structure(block, &screen) {
                found.push(screen);
            }
        }
        let found = found.into_iter();
        found
            .filter_map(|screen| Some((screen.clone(), block.source_range(&screen)?)))
            .collect()
    }
}

/// Whether a stretch of a block's text shows a footnote's label, a hidden image or the label of a
/// reference link's definition. Changing those would cut the footnote or the link off from what
/// it points to.
fn stands_for_structure(block: &ViewBlock, screen: &Range<usize>) -> bool {
    let overlaps = |other: &Range<usize>| screen.start < other.end && other.start < screen.end;
    let is_structure = |run: &&Run| match &run.kind {
        RunKind::FootnoteReference => true,
        RunKind::Image { .. } => run.screen.len() != run.source.len(),
        RunKind::Symbol => block
            .text
            .get(run.screen.clone())
            .is_some_and(|symbols| symbols.starts_with("[^")),
        RunKind::Prose | RunKind::Literal => false,
    };
    let mut runs = block.runs.iter().filter(is_structure);
    if runs.any(|run| overlaps(&run.screen)) {
        return true;
    }
    block.kind == BlockKind::Source && definition_labels(&block.text).any(|label| overlaps(&label))
}

/// The labels in brackets at the start of lines like `[label]: https://example.com`.
fn definition_labels(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut start = 0;
    text.split_inclusive('\n').filter_map(move |line| {
        let line_start = start;
        start += line.len();
        let indent = line.len() - line.trim_start_matches(' ').len();
        let rest = line.get(indent..)?;
        let close = rest.starts_with('[').then(|| rest.find("]:"))??;
        let label = line_start + indent;
        Some(label..label + close + 1)
    })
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
        let marks = CanonicalCombiningClassMapBorrowed::new();
        let mut drops_marks = false;
        for (offset, character) in text.char_indices() {
            let place = offset..offset + character.len_utf8();
            let character = straight_quote(character).unwrap_or(character);
            if character.is_ascii() {
                self.push_character(character.to_ascii_lowercase(), &place);
                drops_marks = true;
            } else if marks.get_u8(character) != 0 {
                if !drops_marks {
                    self.push_character(character, &place);
                }
            } else if let Some(letters) = spelled_out(character) {
                letters
                    .chars()
                    .for_each(|letter| self.push_character(letter, &place));
                drops_marks = true;
            } else {
                drops_marks = has_droppable_accents(character);
                for lower in character.to_lowercase() {
                    // Lowercasing leaves the sigma that ends a word as it is, and maps Σ to the
                    // other one wherever it stands.
                    let lower = if lower == 'ς' { 'σ' } else { lower };
                    if drops_marks {
                        self.push_without_marks(lower, &place);
                    } else {
                        self.push_character(lower, &place);
                    }
                }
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

    /// Whether a place in this text is inside the letters that one character of the shown text
    /// became, such as between the two of a sharp s. A match that starts or ends there would take
    /// letters that the search doesn't have.
    fn splits_character(&self, offset: usize) -> bool {
        let before = offset
            .checked_sub(1)
            .and_then(|before| self.from.get(before));
        before.is_some_and(|before| self.from.get(offset) == Some(before))
    }

    /// The characters of the shown text that a stretch of this one is from.
    fn shown(&self, folded: Range<usize>) -> Option<Range<usize>> {
        let first = self.from.get(folded.start)?;
        let last = self.from.get(folded.end.checked_sub(1)?)?;
        Some(first.start..last.end)
    }
}

/// Whether a letter is from a script whose accents the Mac ignores when it finds text. In others,
/// such as Korean and Japanese, the marks make other letters.
fn has_droppable_accents(character: char) -> bool {
    matches!(
        character,
        '\u{80}'..='\u{24f}'
            | '\u{370}'..='\u{52f}'
            | '\u{1c80}'..='\u{1c8f}'
            | '\u{1e00}'..='\u{1fff}'
            | '\u{2c60}'..='\u{2c7f}'
            | '\u{2de0}'..='\u{2dff}'
            | '\u{a640}'..='\u{a69f}'
            | '\u{a720}'..='\u{a7ff}'
            | '\u{ab30}'..='\u{ab6f}'
    )
}

/// The straight quote that a curly one is found as, so that a search typed with either finds both.
fn straight_quote(character: char) -> Option<char> {
    match character {
        '\u{2018}'..='\u{201b}' => Some('\''),
        '\u{201c}'..='\u{201f}' => Some('"'),
        _ => None,
    }
}

/// The letters that the Mac matches a sharp s or a ligature with, in lowercase.
fn spelled_out(character: char) -> Option<&'static str> {
    Some(match character {
        'ß' | 'ẞ' => "ss",
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        _ => return None,
    })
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
        assert_eq!(
            found(draft, "かっこう", ViewMode::Hidden),
            Vec::<&str>::new()
        );
        assert_eq!(found(draft, "がっこう", ViewMode::Hidden), ["がっこう"]);
        assert_eq!(found(draft, "👍", ViewMode::Hidden), ["👍🏽", "👍"]);
        assert_eq!(found(draft, "🏽", ViewMode::Hidden), ["👍🏽"]);
    }

    #[test]
    fn keeps_korean_syllables_and_kana_voicing_whole() {
        let draft = "각 가, か が か\u{3099} ぱ は";
        assert_eq!(found(draft, "가", ViewMode::Hidden), ["가"]);
        assert_eq!(found(draft, "각", ViewMode::Hidden), ["각"]);
        assert_eq!(found(draft, "か", ViewMode::Hidden), ["か", "か\u{3099}"]);
        assert_eq!(found(draft, "が", ViewMode::Hidden), ["が"]);
        assert_eq!(found(draft, "は", ViewMode::Hidden), ["は"]);
        assert_eq!(found(draft, "ぱ", ViewMode::Hidden), ["ぱ"]);
    }

    #[test]
    fn folds_sharp_s_and_ligatures_as_the_mac_does() {
        let draft = "Straße, STRASSE, the ﬁsh, eﬃcient. İstanbul";
        assert_eq!(
            found(draft, "strasse", ViewMode::Hidden),
            ["Straße", "STRASSE"]
        );
        assert_eq!(
            found(draft, "straße", ViewMode::Hidden),
            ["Straße", "STRASSE"]
        );
        assert_eq!(found(draft, "fish", ViewMode::Hidden), ["ﬁsh"]);
        assert_eq!(found(draft, "efficient", ViewMode::Hidden), ["eﬃcient"]);
        assert_eq!(found(draft, "istanbul", ViewMode::Hidden), ["İstanbul"]);
    }

    #[test]
    fn part_of_a_letter_that_is_spelled_out_never_matches() {
        let none = Vec::<&str>::new();
        assert_eq!(found("Straße", "se", ViewMode::Hidden), none);
        assert_eq!(found("Straße", "as", ViewMode::Hidden), none);
        assert_eq!(found("ﬁsh", "is", ViewMode::Hidden), none);
        assert_eq!(found("eﬃcient", "ef", ViewMode::Hidden), none);
        assert_eq!(found("Straße", "ss", ViewMode::Hidden), ["ß"]);
        assert_eq!(found("GROẞ", "ss", ViewMode::Hidden), ["ẞ"]);
        assert_eq!(found("ﬁsh", "fi", ViewMode::Hidden), ["ﬁ"]);
        assert_eq!(found("sß", "ss", ViewMode::Hidden), ["ß"]);
        assert_eq!(found("ßs", "ss", ViewMode::Hidden), ["ß"]);
    }

    #[test]
    fn straight_and_curly_quotes_find_each_other() {
        let draft = "don\u{2019}t say \u{201c}word\u{201d}, don't say \"word\"";
        assert_eq!(
            found(draft, "don't", ViewMode::Hidden),
            ["don\u{2019}t", "don't"]
        );
        assert_eq!(found(draft, "don\u{2019}t", ViewMode::Hidden).len(), 2);
        assert_eq!(
            found(draft, "\"word\"", ViewMode::Hidden),
            ["\u{201c}word\u{201d}", "\"word\""]
        );
        assert_eq!(
            found(draft, "\u{201c}word\u{201d}", ViewMode::Hidden).len(),
            2
        );
        assert_eq!(found(draft, "'", ViewMode::Hidden), ["\u{2019}", "'"]);
        assert_eq!(
            found("\u{2018}a\u{201a}b\u{201b}", "'", ViewMode::Hidden),
            ["\u{2018}", "\u{201a}", "\u{201b}"]
        );
        assert_eq!(
            found("\u{201e}a\u{201f}", "\"", ViewMode::Hidden),
            ["\u{201e}", "\u{201f}"]
        );
    }

    #[test]
    fn folds_the_greek_final_sigma() {
        let draft = "οδός, ΟΔΟΣ";
        assert_eq!(found(draft, "ΟΔΟΣ", ViewMode::Hidden), ["οδός", "ΟΔΟΣ"]);
        assert_eq!(found(draft, "οδοσ", ViewMode::Hidden), ["οδός", "ΟΔΟΣ"]);
        assert_eq!(found(draft, "οδός", ViewMode::Hidden), ["οδός", "ΟΔΟΣ"]);
    }

    #[test]
    fn places_that_stand_for_structure_never_match() {
        let draft = "[cat]: https://cat.com\n\nsee [cat], ![cat](c.png) and a note[^1] &amp; 1\n\n[^1]: The note.\n";
        assert_eq!(found(draft, "1", ViewMode::Hidden), ["1"]);
        assert_eq!(found(draft, "1", ViewMode::Faded), ["1"]);
        assert_eq!(found(draft, "cat", ViewMode::Hidden), ["cat", "cat"]);
        assert_eq!(found(draft, "&", ViewMode::Hidden), ["&amp;"]);
    }

    #[test]
    fn a_match_is_selected_where_two_blocks_touch() {
        let selected = |draft: &str, search: &str, mode| {
            let document = Document::new([draft]);
            let search = Search::new(search);
            let found = search.find_all(&document, mode);
            !found.is_empty()
                && found
                    .iter()
                    .all(|found| search.is_selected(&document, mode, found.selection()))
        };
        assert!(selected("| a | b |\n|-|-|\n", "| b", ViewMode::Faded));
        assert!(selected("|a|b|\n|-|-|\n|ex|ex|\n", "ex", ViewMode::Hidden));
        assert!(selected("|a|b|\n|-|-|\n|ex|ex|\n", "|ex", ViewMode::Faded));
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
