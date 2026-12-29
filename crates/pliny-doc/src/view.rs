use std::{ops::Range, sync::Arc};

use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    Document,
    block_list::{BlockList, Group, Placed},
    markdown::{self, Block, BlockKind, Container, Formats, Link, RunKind, Shown},
    parsed::Parsed,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ViewMode {
    /// Leaves markdown symbols out.
    #[default]
    Hidden,
    /// Shows the whole source, and says which parts are symbols.
    Faded,
}

/// A place in the text of a view's block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScreenPosition {
    pub block: usize,
    /// Counts bytes of UTF-8 from the start of the block's text.
    pub offset: usize,
}

/// What one section shows on screen.
///
/// It describes the text at the time it was made, and doesn't follow later changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    blocks: BlockList<ViewBlock>,
}

/// A paragraph, heading, table cell or other piece that starts on its own line or in its own cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewBlock {
    pub kind: BlockKind,
    /// The quotes, list items, footnotes and tables it's inside, from the outside in.
    pub containers: Vec<Container>,
    pub source: Range<usize>,
    /// Can have line breaks in it, which are always `\n` in hidden mode.
    pub text: String,
    /// Covers the text in order. A run can be empty only if the block's text is.
    pub runs: Vec<Run>,
    pub links: Vec<Link>,
    places: Vec<Place>,
}

/// A stretch of a block's text that looks the same throughout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub screen: Range<usize>,
    pub source: Range<usize>,
    pub kind: RunKind,
    pub formats: Formats,
    /// Which of the block's links this is part of.
    pub link: Option<usize>,
}

/// Where a piece of the source is on screen. Symbols that are hidden have an empty range there.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    screen: Range<usize>,
    source: Range<usize>,
}

impl View {
    /// Returns `None` if the section doesn't exist.
    pub fn new(document: &Document, section: usize, mode: ViewMode) -> Option<Self> {
        Some(Self::of(&document.parsed(section)?, mode))
    }

    pub(crate) fn of(parsed: &Arc<Parsed>, mode: ViewMode) -> Self {
        let groups = parsed.blocks.groups().map(|(start, group)| {
            let shown = match mode {
                ViewMode::Hidden => &group.about.hidden,
                ViewMode::Faded => &group.about.faded,
            };
            let shown = shown.get_or_init(|| {
                let by = start.wrapping_sub(group.start);
                let blocks = group.blocks.iter();
                let blocks = blocks
                    .filter(|block| mode == ViewMode::Faded || block.kind != BlockKind::TableRule);
                Arc::new(Group {
                    start: group.start,
                    blocks: blocks
                        .map(|block| ViewBlock::new(&parsed.text, block, by, mode))
                        .collect(),
                    about: (),
                })
            });
            (start, Arc::clone(shown))
        });
        Self {
            blocks: groups.collect(),
        }
    }

    /// There is always at least one block.
    pub fn blocks(&self) -> &BlockList<ViewBlock> {
        &self.blocks
    }

    /// Where a byte offset in the section is on screen. An offset inside something hidden gives
    /// the nearest place that shows.
    pub fn screen_position(&self, source: usize) -> ScreenPosition {
        let index = self
            .blocks
            .partition_point(|block| block.source.end < source)
            .min(self.blocks.len().saturating_sub(1));
        let offset = self
            .blocks
            .get(index)
            .map_or(0, |block| block.screen_offset(source));
        ScreenPosition {
            block: index,
            offset,
        }
    }

    /// The byte offset in the section of a place on screen, or `None` if there is no such place.
    ///
    /// Several offsets can look like the same place in hidden mode. This gives the one right
    /// after the character before it. A place inside something that stands for other text, such as
    /// a footnote's label, gives the end of it.
    pub fn source_offset(&self, position: ScreenPosition) -> Option<usize> {
        self.blocks
            .get(position.block)?
            .source_offset(position.offset)
    }

    /// Where the word before a place starts, or where the one after it ends. A place inside a word
    /// has a part of it on both sides. Returns `None` if there is no word on that side.
    pub fn word_beside(&self, position: ScreenPosition, is_before: bool) -> Option<ScreenPosition> {
        if is_before {
            let above = self.blocks.range(..=position.block)?.enumerate().rev();
            return above.into_iter().find_map(|(index, block)| {
                let is_here = index == position.block;
                let mut words = block.words().rev();
                let word = words.find(|word| !is_here || word.start < position.offset)?;
                Some(ScreenPosition {
                    block: index,
                    offset: word.start,
                })
            });
        }
        let below = self.blocks.iter().enumerate().skip(position.block);
        below.into_iter().find_map(|(index, block)| {
            let is_here = index == position.block;
            let mut words = block.words();
            let word = words.find(|word| !is_here || position.offset < word.end)?;
            Some(ScreenPosition {
                block: index,
                offset: word.end,
            })
        })
    }

    /// The word at a place, or else the character after it, or before it at the end of a block.
    pub fn word_at(&self, position: ScreenPosition) -> Range<usize> {
        let Some(block) = self.blocks.get(position.block) else {
            return position.offset..position.offset;
        };
        let pieces = block.text.split_word_bound_indices();
        let mut pieces = pieces.map(|(start, piece)| start..start + piece.len());
        let is_at = |piece: &Range<usize>| position.offset < piece.end;
        let after = pieces.clone().find(is_at);
        after.or(pieces.next_back()).unwrap_or(0..0)
    }
}

impl Placed for ViewBlock {
    type About = ();

    fn moved(&self, by: usize) -> Self {
        let mut block = self.clone();
        let containers = block.containers.iter_mut();
        let containers = containers.map(|container| &mut container.source);
        let runs = block.runs.iter_mut().map(|run| &mut run.source);
        let places = block.places.iter_mut().map(|place| &mut place.source);
        for source in containers.chain(runs).chain(places) {
            *source = markdown::moved(source, by);
        }
        block.source = markdown::moved(&block.source, by);
        block
    }
}

impl ViewBlock {
    /// The text of the block is `by` bytes further on than the block says. What this returns says the
    /// same place as the block.
    fn new(text: &str, block: &Block, by: usize, mode: ViewMode) -> Self {
        let mut shown = String::new();
        let mut runs = Vec::new();
        let mut places = Vec::new();
        for span in &block.spans {
            let start = shown.len();
            let source = markdown::moved(&span.source, by);
            let source = text.get(source).unwrap_or("");
            match (&span.shown, mode) {
                (Shown::Text, _) | (_, ViewMode::Faded) => shown.push_str(source),
                (Shown::Replaced(replacement), ViewMode::Hidden) => shown.push_str(replacement),
                (Shown::Symbol | Shown::Open(_) | Shown::Close(_), ViewMode::Hidden) => {}
            }
            let screen = start..shown.len();
            places.push(Place {
                screen: screen.clone(),
                source: span.source.clone(),
            });
            if !screen.is_empty() {
                runs.push(Run {
                    screen,
                    source: span.source.clone(),
                    kind: span.kind.clone(),
                    formats: span.formats,
                    link: span.link,
                });
            }
        }
        if places.iter().all(|place| place.screen.is_empty()) {
            places = vec![Place {
                screen: 0..0,
                source: block.content.start..block.content.start,
            }];
        }
        Self {
            kind: block.kind.clone(),
            containers: block.containers.clone(),
            source: block.source.clone(),
            text: shown,
            runs,
            links: block.links.clone(),
            places,
        }
    }

    fn words(&self) -> impl DoubleEndedIterator<Item = Range<usize>> {
        // An emoji or an image is a word of its own here, so that deleting it leaves the word
        // beside it.
        let is_part = |character: char| {
            character.is_alphanumeric()
                || matches!(character, '_' | '\u{fffc}' | '\u{2600}'..='\u{27bf}' | '\u{1f000}'..)
        };
        let pieces = self.text.split_word_bound_indices();
        let words = pieces.filter(move |(_, piece)| piece.contains(is_part));
        words.map(|(start, word)| start..start + word.len())
    }

    /// Where a byte offset in the section is in the block's text. An offset inside something that
    /// stands for other text gives the end of it, and one outside the block gives the nearest end.
    pub fn screen_offset(&self, source: usize) -> usize {
        let place = self
            .places
            .iter()
            .find(|place| source <= place.source.end)
            .or(self.places.last());
        place.map_or(0, |place| {
            let inside = source.saturating_sub(place.source.start);
            if inside == 0 {
                place.screen.start
            } else if place.source.len() == place.screen.len() {
                (place.screen.start + inside).min(place.screen.end)
            } else {
                place.screen.end
            }
        })
    }

    /// The bytes of the source that show a stretch of the text, without hidden symbols at either
    /// end. A piece that stands for other text, such as `&amp;`, comes whole. Returns `None` for
    /// an empty stretch or one past the end.
    pub(crate) fn source_range(&self, screen: &Range<usize>) -> Option<Range<usize>> {
        if screen.is_empty() || screen.end > self.text.len() {
            return None;
        }
        let mut shown = self.places.iter().filter(|place| !place.screen.is_empty());
        let first = shown
            .clone()
            .find(|place| screen.start < place.screen.end)?;
        let last = shown.find(|place| screen.end <= place.screen.end)?;
        let is_same_length = |place: &Place| place.source.len() == place.screen.len();
        let start = if is_same_length(first) {
            first.source.start + screen.start.saturating_sub(first.screen.start)
        } else {
            first.source.start
        };
        let end = if is_same_length(last) {
            last.source.start + screen.end.saturating_sub(last.screen.start)
        } else {
            last.source.end
        };
        Some(start..end)
    }

    fn source_offset(&self, screen: usize) -> Option<usize> {
        if screen > self.text.len() {
            return None;
        }
        let shown = |place: &&Place| !place.screen.is_empty() || self.text.is_empty();
        let mut places = self.places.iter().filter(shown);
        if screen == 0 {
            return Some(places.next()?.source.start);
        }
        let place = places.find(|place| screen <= place.screen.end)?;
        Some(if place.source.len() == place.screen.len() {
            place.source.start + (screen - place.screen.start)
        } else {
            place.source.end
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Mutex, PoisonError};

    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    use super::*;
    use crate::Format;

    pub(crate) const PIECES: &[&str] = &[
        "a",
        "b c",
        "word",
        " ",
        "  ",
        "é",
        "日本",
        "👍🏽",
        ".",
        "\"",
        "*",
        "**",
        "***",
        "_",
        "__",
        "~~",
        "~",
        "`",
        "``",
        "\\",
        "\\*",
        "[",
        "](u)",
        "![",
        "](",
        ")",
        "<b>",
        "<https://a.b>",
        "&amp;",
        "[^1]",
        "$",
        "|",
        "\0",
        "\u{a0}",
        "- ",
        "[ ] ",
        "1. ",
        "> ",
        "# ",
        " #",
        "\t",
        "    ",
        "```",
        "---",
        "|-|-|",
        "===",
        "[^1]: ",
        "[a]: u",
        "<div>",
        "\n",
        "\n",
        "\n",
        "\r\n",
        "\n\n",
        "\n> ",
        "\n- ",
        "\n  ",
        "\r",
    ];

    fn drafts() -> Vec<String> {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../pliny-cli/tests/markdown");
        let files: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert!(!files.is_empty());
        let mut drafts = Vec::new();
        let mut rng = fastrand::Rng::with_seed(7);
        let count = std::env::var("DRAFTS").map_or(4000, |count| count.parse().unwrap());
        for _ in 0..count {
            let length = rng.usize(0..16);
            drafts.push((0..length).map(|_| *rng.choice(PIECES).unwrap()).collect());
        }
        drafts.extend(files);
        drafts
    }

    /// Panics with the shortest part of a draft that fails.
    fn check_drafts(check: fn(&str)) {
        static HOOK: Mutex<()> = Mutex::new(());
        let lock = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        std::panic::set_hook(Box::new(|_| {}));
        let fails = |draft: &str| std::panic::catch_unwind(|| check(draft)).is_err();
        let failure = drafts()
            .into_iter()
            .map(|draft| draft.trim_start_matches('\u{feff}').to_string())
            .find(|draft| fails(draft));
        let shortest = failure.map(|mut draft| {
            let mut length = draft.len();
            while length > 0 {
                let shorter = (0..draft.len()).step_by(length).find_map(|start| {
                    let end = (start + length).min(draft.len());
                    let shorter = [draft.get(..start)?, draft.get(end..)?].concat();
                    fails(&shorter).then_some(shorter)
                });
                match shorter {
                    Some(shorter) => draft = shorter,
                    None => length /= 2,
                }
            }
            draft
        });
        drop(std::panic::take_hook());
        drop(lock);
        if let Some(draft) = shortest {
            eprintln!("{draft:?} fails");
            check(&draft);
        }
    }

    fn view(draft: &str, mode: ViewMode) -> View {
        View::new(&Document::new([draft]), 0, mode).unwrap()
    }

    #[test]
    fn faded_mode_shows_the_whole_source() {
        check_drafts(|draft| {
            let view = view(draft, ViewMode::Faded);
            let mut end = 0;
            for block in view.blocks() {
                let between = &draft[end..block.source.start];
                assert!(
                    matches!(between, "" | "\n" | "\r\n" | "\r"),
                    "{between:?} is in no block of {draft:?}"
                );
                assert_eq!(block.text, draft[block.source.clone()], "{draft:?}");
                let runs: Vec<_> = block.runs.iter().map(|run| run.source.clone()).collect();
                assert!(
                    runs.windows(2).all(|pair| pair[0].end == pair[1].start),
                    "{draft:?}"
                );
                end = block.source.end;
            }
            assert_eq!(end, draft.len(), "{draft:?}");
        });
    }

    #[test]
    fn every_position_maps_to_the_source_and_back() {
        check_drafts(|draft| {
            for mode in [ViewMode::Hidden, ViewMode::Faded] {
                let view = view(draft, mode);
                let mut last = None;
                for (index, block) in view.blocks().iter().enumerate() {
                    for (offset, _) in block.text.char_indices().chain([(block.text.len(), ' ')]) {
                        let position = ScreenPosition {
                            block: index,
                            offset,
                        };
                        let source = view.source_offset(position).unwrap();
                        assert!(draft.is_char_boundary(source), "{draft:?}");
                        let back = view.screen_position(source);
                        let same_place = back == position
                            || view.source_offset(back) == Some(source) && {
                                let run = |run: &&Run| {
                                    (run.screen.start + 1..run.screen.end).contains(&offset)
                                };
                                let is_inside_a_label = block
                                    .runs
                                    .iter()
                                    .find(run)
                                    .is_some_and(|run| run.source.len() != run.screen.len());
                                let is_cell_start = offset == 0
                                    && index > 0
                                    && view.blocks().get(index - 1).unwrap().source.end
                                        == block.source.start;
                                is_inside_a_label || is_cell_start
                            };
                        assert!(
                            same_place,
                            "{draft:?} {mode:?}: {position:?} is at {source}, which is at {back:?}"
                        );
                        assert!(last <= Some(source), "{draft:?} {mode:?} {position:?}");
                        last = Some(source);
                    }
                }
                let places: Vec<ScreenPosition> = draft
                    .char_indices()
                    .map(|(offset, _)| offset)
                    .chain([draft.len()])
                    .map(|offset| view.screen_position(offset))
                    .collect();
                assert!(places.is_sorted(), "{draft:?} {mode:?}");
                for place in places {
                    let text = &view.blocks().get(place.block).unwrap().text;
                    assert!(text.is_char_boundary(place.offset), "{draft:?} {mode:?}");
                }
            }
        });
    }

    type Letters = Vec<(char, Formats)>;

    fn letters(text: &str, formats: Formats) -> impl Iterator<Item = (char, Formats)> {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .map(move |character| (character, formats))
    }

    /// The text and formatting the parser reports, without using any positions.
    fn expected_blocks(draft: &str) -> Vec<(String, Letters)> {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_MATH;
        let mut blocks: Vec<(String, Letters)> = Vec::new();
        let mut open: Vec<Format> = Vec::new();
        let mut is_open = false;
        let mut in_image = 0;
        let mut added = 0;
        let mut link_starts = Vec::new();
        let draft = crate::markdown::with_line_feeds(draft);
        for (event, range) in Parser::new_ext(&draft, options).into_offset_iter() {
            let formats = open
                .iter()
                .fold(Formats::default(), |formats, format| formats.with(*format));
            let is_inline = matches!(
                event,
                Event::Text(_)
                    | Event::Code(_)
                    | Event::InlineHtml(_)
                    | Event::InlineMath(_)
                    | Event::DisplayMath(_)
                    | Event::FootnoteReference(_)
                    | Event::Start(
                        Tag::Emphasis
                            | Tag::Strong
                            | Tag::Strikethrough
                            | Tag::Link { .. }
                            | Tag::Image { .. }
                    )
            );
            if is_inline && !is_open {
                blocks.push(("Paragraph".into(), Vec::new()));
                is_open = true;
            }
            let mut add = |text: &str, formats| {
                added += 1;
                if in_image == 0 {
                    blocks.last_mut().unwrap().1.extend(letters(text, formats));
                }
            };
            match event {
                Event::Text(text) => add(&text, formats),
                Event::Code(text) => add(&text, formats.with(Format::Code)),
                Event::InlineHtml(text) => add(&text, formats),
                Event::InlineMath(text) => add(&format!("${text}$"), formats),
                Event::DisplayMath(text) => add(&format!("$${text}$$"), formats),
                Event::FootnoteReference(label) => add(&label, formats),
                Event::Start(Tag::Image { .. }) => {
                    added += 1;
                    in_image += 1;
                }
                Event::End(TagEnd::Image) => {
                    in_image -= 1;
                    if in_image == 0 {
                        blocks.last_mut().unwrap().1.push(('\u{fffc}', formats));
                    }
                }
                Event::Start(Tag::Link { .. }) => link_starts.push(added),
                Event::End(TagEnd::Link) => {
                    if link_starts.pop() == Some(added) && in_image == 0 {
                        let source = letters(&draft[range], formats);
                        blocks.last_mut().unwrap().1.extend(source);
                    }
                }
                Event::Start(Tag::Emphasis) => open.push(Format::Italic),
                Event::Start(Tag::Strong) => open.push(Format::Bold),
                Event::Start(Tag::Strikethrough) => open.push(Format::Strikethrough),
                Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {
                    open.pop();
                }
                Event::Start(Tag::Paragraph | Tag::TableCell) => {
                    blocks.push(("Paragraph".into(), Vec::new()));
                    is_open = true;
                }
                Event::Start(Tag::Heading { level, .. }) => {
                    blocks.push((format!("Heading({})", level as u8), Vec::new()));
                    is_open = true;
                }
                Event::Start(Tag::CodeBlock(_)) => {
                    blocks.push(("Code".into(), Vec::new()));
                    is_open = true;
                }
                Event::Rule => {
                    blocks.push(("SceneBreak".into(), Vec::new()));
                    is_open = false;
                }
                Event::Start(_) | Event::End(_) => is_open = false,
                _ => {}
            }
        }
        blocks.retain(|(kind, letters)| kind != "Paragraph" || !letters.is_empty());
        blocks
    }

    #[test]
    fn hidden_mode_shows_what_the_parser_reports() {
        check_drafts(|draft| {
            let view = view(draft, ViewMode::Hidden);
            let mut start = 0;
            let mut actual = Vec::new();
            for block in view.blocks() {
                let kind = match &block.kind {
                    BlockKind::Properties => {
                        start = block.source.end;
                        continue;
                    }
                    BlockKind::Source | BlockKind::Blank | BlockKind::TableRule => continue,
                    BlockKind::Paragraph | BlockKind::TableCell { .. } => "Paragraph".into(),
                    BlockKind::Code { .. } => "Code".into(),
                    kind => format!("{kind:?}"),
                };
                let letters: Letters = block
                    .runs
                    .iter()
                    .flat_map(|run| letters(&block.text[run.screen.clone()], run.formats))
                    .collect();
                if kind != "Paragraph" || !letters.is_empty() {
                    actual.push((kind, letters));
                }
            }
            assert_eq!(actual, expected_blocks(&draft[start..]), "{draft:?}");
        });
    }
}
