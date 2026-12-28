use crate::{
    Document, Position, Words,
    block_list::{BlockList, Placed as _},
    document::{common_end, common_start},
    markdown::{Block, BlockKind, RunKind, Shown},
};

/// The parts that headings divide a document into. It describes the text at the time it was made.
///
/// If the first heading has no words before it and no other heading is on its level or above, it's
/// the document's title. A title doesn't start a part. Its words count with the text right below it,
/// or in no part if there's none.
///
/// Headings in quotes and lists, and ones without text, don't count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outline {
    parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The text of the heading, or nothing for what's before the first one.
    pub title: Option<String>,
    pub start: Position,
    /// Where the cursor goes to write at the start of the part.
    pub cursor: Position,
    /// How many of the headings above it this one is under.
    pub depth: usize,
    /// All words up to the next heading of any level.
    pub words: usize,
}

pub(crate) struct Heading {
    level: u8,
    title: String,
    start: Position,
    end: Position,
    cursor: Position,
}

/// The headings of one section of a document.
pub(crate) fn headings(section: usize, text: &str, blocks: &BlockList<Block>) -> Vec<Heading> {
    let headings = blocks.unmoved().filter_map(|(by, block)| {
        let BlockKind::Heading(level) = block.kind else {
            return None;
        };
        let block = block.moved(by);
        let title = title(text, &block);
        let position = |offset| Position { section, offset };
        (block.containers.is_empty() && !title.is_empty()).then(|| Heading {
            level,
            title,
            start: position(block.source.start),
            end: position(block.source.end),
            cursor: position(block.content.start),
        })
    });
    headings.collect()
}

fn title(text: &str, block: &Block) -> String {
    let mut title = String::new();
    for span in &block.spans {
        if !matches!(span.kind, RunKind::Prose | RunKind::Literal) {
            continue;
        }
        match &span.shown {
            Shown::Text => title.push_str(text.get(span.source.clone()).unwrap_or("")),
            Shown::Replaced(shown) => title.push_str(shown),
            Shown::Symbol | Shown::Open(_) | Shown::Close(_) => {}
        }
    }
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Outline {
    pub(crate) fn new(headings: Vec<Heading>, words: &Words) -> Self {
        let start = Position {
            section: 0,
            offset: 0,
        };
        let end = Position {
            section: usize::MAX,
            offset: 0,
        };
        let is_titled = headings.split_first().is_some_and(|(first, others)| {
            words.count_between(start, first.start) == 0
                && others.iter().all(|other| other.level > first.level)
        });
        let mut headings = headings.into_iter();
        let title = if is_titled { headings.next() } else { None };

        let after_title = title.map_or(start, |title| title.end);
        let starts = headings.as_slice().iter().map(|heading| heading.start);
        let mut ends = starts.chain([end]).collect::<Vec<_>>().into_iter();
        let first = ends.next().unwrap_or(end);
        let mut parts = Vec::new();
        if let Some(cursor) = words.first_between(after_title, first) {
            parts.push(Part {
                title: None,
                start,
                cursor,
                depth: 0,
                words: words.count_between(start, first),
            });
        }
        let mut above: Vec<u8> = Vec::new();
        for (heading, end) in headings.zip(ends) {
            above.retain(|level| *level < heading.level);
            parts.push(Part {
                title: Some(heading.title),
                start: heading.start,
                cursor: heading.cursor,
                depth: above.len(),
                words: words.count_between(heading.start, end),
            });
            above.push(heading.level);
        }
        Self { parts }
    }

    /// The parts in order, or none if the document isn't divided.
    pub fn parts(&self) -> &[Part] {
        if self.parts.len() > 1 {
            &self.parts
        } else {
            &[]
        }
    }

    /// The index of the part that a position is in. What's before the first part is in none.
    pub fn part_at(&self, position: Position) -> Option<usize> {
        let after = self.parts().partition_point(|part| part.start <= position);
        after.checked_sub(1)
    }

    /// Finds the part that a part of an earlier outline is now, or the one that has its place if
    /// it's gone. `before` is the document at that time, and `now` the one of this outline.
    pub fn find_again(&self, part: &Part, before: &Document, now: &Document) -> Option<&Part> {
        let Position { section, offset } = part.start;
        let (before, now) = (before.parsed(section)?, now.parsed(section)?);
        let (before, now) = (before.text.as_str(), now.text.as_str());
        let end = common_end(before, now, 0);
        let is_after_change = offset >= before.len().saturating_sub(end);
        let is_before_change = offset <= common_start(before, now);
        let from_end = before.len().saturating_sub(offset);
        let place = Position {
            section,
            offset: if is_after_change {
                now.len().saturating_sub(from_end)
            } else {
                offset
            },
        };
        let in_its_place = || self.parts().get(self.part_at(place).unwrap_or(0));
        if is_after_change || is_before_change {
            return in_its_place();
        }
        let same_title = self.parts().iter().filter(|other| {
            other.start.section == section && other.title.is_some() && other.title == part.title
        });
        same_title
            .min_by_key(|other| other.start.offset.abs_diff(offset))
            .or_else(in_its_place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check_again(before: &str, title: &str, now: &str, expected: &str) {
        let (before, after) = (Document::new([before]), Document::new([now]));
        let (_, earlier) = Words::with_outline(&before);
        let has_title = |part: &&Part| part.title.as_deref() == Some(title);
        let part = earlier.parts().iter().find(has_title).unwrap();
        let (_, outline) = Words::with_outline(&after);
        let found = outline.find_again(part, &before, &after);
        let found = found.map_or("", |found| &now[found.start.offset..]);
        assert_eq!(found, expected);
    }

    #[test]
    fn a_part_is_found_again_after_a_change() {
        let text = "# A\n\none\n\n# B\n\ntwo\n\n# C\n";
        check_again(text, "B", text, "# B\n\ntwo\n\n# C\n");
        check_again(
            text,
            "B",
            "# A\n\none\n\n# N\n\n# B\n\ntwo\n\n# C\n",
            "# B\n\ntwo\n\n# C\n",
        );
        check_again(text, "B", "# B\n\ntwo\n\n# C\n", "# B\n\ntwo\n\n# C\n");
        check_again(
            text,
            "B",
            "# A\n\none\n\n## Bé\n\ntwo\n\n# C\n",
            "## Bé\n\ntwo\n\n# C\n",
        );
        check_again(text, "C", "# A\n\none\n\ntwo\n\n# C\n", "# C\n");
        check_again(
            text,
            "B",
            "# A\n\none\n\ntwo\n\n# C\n",
            "# A\n\none\n\ntwo\n\n# C\n",
        );
        check_again(
            text,
            "B",
            "# N\n\n# A\n\n# B\n\n# C\n\n# D\n",
            "# B\n\n# C\n\n# D\n",
        );
        check_again(
            "# A\n\n# A\n\n# B\n",
            "B",
            "# A\n\n# A\n\n# A\n\n# B\n",
            "# B\n",
        );
        check_again(text, "B", "", "");
    }

    /// Each part with its depth as spaces, its words, and the text that the cursor goes in front of.
    #[track_caller]
    fn check(text: &str, expected: &[&str]) {
        let (words, outline) = Words::with_outline(&Document::new([text]));
        let parts = outline.parts().iter().map(|part| {
            let title = part.title.as_deref().unwrap_or("(start)");
            let after = &text[part.cursor.offset..];
            let after: String = after.chars().take(4).collect();
            let depth = " ".repeat(part.depth);
            format!("{depth}{title} {} {after:?}", part.words)
        });
        assert_eq!(parts.collect::<Vec<_>>(), expected, "{text:?}");
        if !expected.is_empty() {
            let title_words = if outline.parts()[0].start.offset > 0 {
                let start = Position {
                    section: 0,
                    offset: 0,
                };
                words.count_between(start, outline.parts()[0].start)
            } else {
                0
            };
            let sum: usize = outline.parts().iter().map(|part| part.words).sum();
            assert_eq!(sum + title_words, words.count());
        }
    }

    #[test]
    fn a_title_does_not_start_a_part() {
        check(
            "# Rye bread\n\nIt takes a week.\n\n## What you need\n\nFlour.\n\n## Baking\n\nHot.\n",
            &[
                "(start) 6 \"It t\"",
                "What you need 4 \"What\"",
                "Baking 2 \"Baki\"",
            ],
        );
        check(
            "---\ntitle: x\n---\n\n# Rye\n\n## One\n\na\n\n## Two\n",
            &["One 2 \"One\\n\"", "Two 1 \"Two\\n\""],
        );
    }

    #[test]
    fn without_a_title_every_heading_starts_a_part() {
        check(
            "Before.\n\n# One\n\na b\n\n# Two\n",
            &["(start) 1 \"Befo\"", "One 3 \"One\\n\"", "Two 1 \"Two\\n\""],
        );
        check(
            "# One\n\na\n\n# Two\n",
            &["One 2 \"One\\n\"", "Two 1 \"Two\\n\""],
        );
        check(
            "## Small\n\na\n\n# Large\n",
            &["Small 2 \"Smal\"", "Large 1 \"Larg\""],
        );
    }

    #[test]
    fn a_draft_in_one_piece_has_no_parts() {
        check("", &[]);
        check("Only text.\n", &[]);
        check("# Only a title\n", &[]);
        check("# A title\n\nand text\n", &[]);
        check("# A title\n\n## One\n\ntext\n", &[]);
    }

    #[test]
    fn a_smaller_heading_is_under_the_one_above() {
        check(
            "a\n\n## B\n\n#### C\n\n### D\n\n## E\n",
            &[
                "(start) 1 \"a\\n\\n#\"",
                "B 1 \"B\\n\\n#\"",
                " C 1 \"C\\n\\n#\"",
                " D 1 \"D\\n\\n#\"",
                "E 1 \"E\\n\"",
            ],
        );
    }

    #[test]
    fn only_headings_of_the_draft_with_text_count() {
        check(
            "a\n\n> ## Quoted\n\n- # Item\n\n#\n\n```\n# code\n```\n\nUnder\nlined\n---\n",
            &["(start) 4 \"a\\n\\n>\"", "Under lined 2 \"Unde\""],
        );
    }

    #[test]
    fn titles_have_no_symbols() {
        check(
            "a\n\n# *Émile* & [the](x) `co` &amp; \\* 日本 ![a loaf](b.png) ##\n",
            &[
                "(start) 1 \"a\\n\\n#\"",
                "Émile & the co & * 日本 5 \"*Émi\"",
            ],
        );
    }

    #[test]
    fn a_position_is_in_the_part_that_starts_before_it() {
        let text = "a\n\n# B\n\nc\n\n# D";
        let document = Document::new([text]);
        let (_, outline) = Words::with_outline(&document);
        let at = |offset| outline.part_at(Position { section: 0, offset });
        assert_eq!(
            [at(0), at(2), at(3), at(9), at(11), at(99)],
            [Some(0), Some(0), Some(1), Some(1), Some(2), Some(2)]
        );
        assert_eq!(
            Outline::default().part_at(Position {
                section: 0,
                offset: 0
            }),
            None
        );
    }
}
