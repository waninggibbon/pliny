use std::ops::Range;

use anyhow::{Context as _, Result, bail};
use pliny_doc::{
    BlockKind, ContainerKind, Document, Format, Formats, Link, Run, RunKind, ScreenPosition, View,
    ViewBlock, ViewMode,
};
use unicode_segmentation::UnicodeSegmentation as _;

/// One character on screen in hidden mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Letter {
    pub shown: String,
    pub formats: Formats,
    pub kind: LetterKind,
    /// The link it's in, and which of its block's links that is.
    pub link: Option<(usize, Link)>,
    pub block: usize,
    /// Which of the block's runs it's in.
    pub run: usize,
    /// The markdown for an image, a footnote's label or a character code such as `&amp;`, and the
    /// backslash of a line break that has one.
    pub markdown: String,
    /// Set for a space that doesn't show, because only the block's symbols are before it on the
    /// line, or only they are after it.
    pub is_hidden: bool,
    /// Empty for a letter that isn't in the draft yet.
    pub source: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetterKind {
    Text,
    Object,
    /// Raw HTML, math or an address.
    Literal,
    /// Was literal, until an edit went into the middle of it.
    Cut,
    /// In a block that can't hold formatting.
    Fixed,
    /// The end of a block that has another one after it.
    BlockBreak,
}

impl Letter {
    pub fn is_space(&self) -> bool {
        self.shown.chars().all(char::is_whitespace)
    }

    pub fn is_punctuation(&self) -> bool {
        // An accent, or half of an emoji, is part of the character before it.
        let is_part = format!("a{}", self.shown).graphemes(true).count() == 1;
        self.kind != LetterKind::Object
            && !self.shown.chars().any(char::is_alphanumeric)
            && !is_part
    }

    pub fn is_code(&self) -> bool {
        self.formats.contains(Format::Code)
    }

    pub fn is_plain(&self) -> bool {
        self.formats == Formats::default()
            && self.link.is_none()
            && !matches!(self.kind, LetterKind::Literal)
    }

    pub fn can_have(&self, format: Format) -> bool {
        match self.kind {
            LetterKind::Text | LetterKind::Cut => true,
            LetterKind::Object | LetterKind::Literal => format != Format::Code,
            LetterKind::Fixed | LetterKind::BlockBreak => false,
        }
    }
}

/// The character code that a space or tab can be written as.
pub fn space_code(shown: &str) -> Option<&'static str> {
    match shown {
        " " => Some("&#32;"),
        "\t" => Some("&#9;"),
        _ => None,
    }
}

/// How many of an intended text's letters have the wrong formatting, or rather which ones. From
/// the best to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Miss {
    Nothing,
    /// A space inside some formatting or a link doesn't have it.
    Space,
    /// Some punctuation has less than it should.
    Punctuation,
    /// Some of what was just typed.
    Typed,
    Letters,
}

/// One section as the writer sees it.
pub struct Screen {
    pub text: String,
    pub view: View,
    pub letters: Vec<Letter>,
    /// The index of each block's first letter.
    starts: Vec<usize>,
    /// Has the lines under table headings too, which hidden mode leaves out.
    pub faded: View,
}

impl Screen {
    pub fn new(document: &Document, section: usize) -> Result<Self> {
        let text = document
            .section_text(section)
            .context("the section is gone")?;
        let view = |mode| View::new(document, section, mode).context("the section has no view");
        let (view, faded) = (view(ViewMode::Hidden)?, view(ViewMode::Faded)?);
        let mut faded_blocks = faded.blocks().iter();
        let mut letters: Vec<Letter> = Vec::new();
        let mut starts = Vec::new();
        for (index, block) in view.blocks().iter().enumerate() {
            if let Some(last) = index
                .checked_sub(1)
                .and_then(|last| view.blocks().get(last))
            {
                letters.push(Letter {
                    shown: "\n".into(),
                    formats: Formats::default(),
                    kind: LetterKind::BlockBreak,
                    link: None,
                    block: index,
                    run: 0,
                    markdown: String::new(),
                    is_hidden: false,
                    source: last.source.end..block.source.start,
                });
            }
            starts.push(letters.len());
            let start = letters.len();
            push_block(&mut letters, &text, index, block)?;
            let faded = faded_blocks.find(|faded| faded.source == block.source);
            if let Some(faded) = faded.filter(|faded| holds_formatting(&faded.kind)) {
                let shown = letters.split_off(start);
                letters.extend(with_hidden_spaces(shown, &text, index, faded));
            }
        }
        Ok(Self {
            text,
            view,
            letters,
            starts,
            faded,
        })
    }

    pub fn of_text(text: &str) -> Result<Self> {
        // The document drops one byte order mark, which this supplies.
        Self::new(&Document::new([format!("\u{feff}{text}").as_str()]), 0)
    }

    /// Every letter and its formatting.
    pub fn looks(&self) -> Vec<(String, Formats)> {
        let letters = self.letters.iter();
        letters
            .map(|letter| (letter.shown.clone(), letter.formats))
            .collect()
    }

    /// How often some formatting ends between two characters and starts again.
    pub fn split_words(&self) -> usize {
        let pairs = self.letters.iter().zip(self.letters.iter().skip(1));
        let splits = pairs.map(|(before, after)| {
            let is_word = before.block == after.block && !before.is_space() && !after.is_space();
            let between = before.source.end..after.source.start;
            let between = self.text.get(between).filter(|_| is_word).unwrap_or("");
            let changes = |format| {
                usize::from(before.formats.contains(format) != after.formats.contains(format))
            };
            let extra = |symbols: &[char], needed: usize| {
                let count = between.matches(symbols).count();
                count.saturating_sub(needed)
            };
            let bold = changes(Format::Bold).saturating_mul(2);
            let stars = extra(&['*', '_'], bold.saturating_add(changes(Format::Italic)));
            let tildes = extra(&['~'], changes(Format::Strikethrough).saturating_mul(2));
            // Fewer symbols than these can be formatting inside the same formatting, and so can two
            // stars alone.
            usize::from(stars > 1 && between != "**")
                .saturating_add(usize::from(stars > 5))
                .saturating_add(usize::from(tildes > 3))
        });
        splits.sum()
    }

    /// How many letters come before a place in the source.
    pub fn index_at(&self, offset: usize) -> usize {
        self.index_of(self.view.screen_position(offset), offset)
    }

    fn index_of(&self, position: ScreenPosition, source: usize) -> usize {
        let start = self.starts.get(position.block).copied().unwrap_or(0);
        let mut offset = 0;
        let letters = self.letters.iter().skip(start);
        let before = letters.take_while(|letter| {
            if letter.is_hidden {
                return offset < position.offset || letter.source.start < source;
            }
            let is_before = offset < position.offset;
            offset = offset.saturating_add(letter.shown.len());
            is_before
        });
        start.saturating_add(before.count())
    }

    /// The content of the block at a place, without the symbols that start and end the block. The
    /// spaces that don't show are part of it.
    pub fn content_at(&self, offset: usize) -> Range<usize> {
        let mut blocks = self.faded.blocks().iter();
        let block = blocks.find(|block| offset <= block.source.end);
        block.map_or(offset..offset, |block| content_of(&self.text, block))
    }

    /// Where a code block or table is in the source, and where its text is. The block can be any cell
    /// of the table.
    pub fn whole_block(&self, block: &ViewBlock) -> Option<(Range<usize>, Range<usize>)> {
        let mut containers = block.containers.iter();
        let table = containers.find(|container| container.kind == ContainerKind::Table);
        let blocks = self.faded.blocks().iter();
        let blocks: Vec<&ViewBlock> = match table {
            Some(table) => blocks
                .filter(|block| block.containers.contains(table))
                .collect(),
            None if matches!(block.kind, BlockKind::Code { .. }) => vec![block],
            None => return None,
        };
        let (first, last) = blocks.first().zip(blocks.last())?;
        let (start, end) = (first.source.start, last.source.end);
        // The line under the headings doesn't show.
        let is_shown = |block: &&&ViewBlock| block.kind != BlockKind::TableRule;
        let last = blocks.iter().rfind(is_shown)?;
        let text = content_of(&self.text, first).start..content_of(&self.text, last).end;
        // An empty line at the end of some code ends after its indentation.
        let rest = self.text.get(text.end..end).unwrap_or("");
        let line = rest.trim_start_matches([' ', '\t', '>']);
        let has_line = line.is_empty() || line.starts_with(['\n', '\r']);
        let indentation = if has_line { rest.len() - line.len() } else { 0 };
        Some((start..end, text.start..text.end + indentation))
    }

    pub fn is_after_escape(&self, offset: usize) -> bool {
        let Some(backslash) = offset.checked_sub(1) else {
            return false;
        };
        let is_letter = |letter: &Letter| letter.source.contains(&backslash);
        self.text.as_bytes().get(backslash) == Some(&b'\\') && !self.letters.iter().any(is_letter)
    }

    pub fn kinds(&self) -> impl DoubleEndedIterator<Item = (&BlockKind, Vec<&ContainerKind>)> {
        self.view.blocks().iter().map(|block| {
            let containers = block.containers.iter().map(|container| &container.kind);
            (&block.kind, containers.collect())
        })
    }

    /// The blocks that a range of the source is in. Where two of them meet, a cursor is in the
    /// first, but a selection starts in the second.
    pub fn blocks_in<'a>(
        &'a self,
        range: &Range<usize>,
    ) -> impl Iterator<Item = &'a ViewBlock> + use<'a> {
        let blocks = self.faded.blocks();
        let ends_before = |offset: usize| {
            let before = blocks.iter().take_while(|block| block.source.end < offset);
            before.count().min(blocks.len().saturating_sub(1))
        };
        let (first, last) = (ends_before(range.start), ends_before(range.end));
        let next = blocks.get(first.saturating_add(1));
        let is_next =
            !range.is_empty() && next.is_some_and(|next| next.source.start == range.start);
        let first = first.saturating_add(usize::from(is_next));
        let count = last.saturating_sub(first).saturating_add(1);
        blocks.iter().skip(first).take(count)
    }
}

/// The content of a block in the source, without the symbols that start and end it.
fn content_of(text: &str, block: &ViewBlock) -> Range<usize> {
    let source = |run: &Run| text.get(run.source.clone()).unwrap_or("");
    let mut runs = block.runs.iter();
    let is_lead = |run: &&Run| {
        run.kind == RunKind::Symbol
            && run.formats == Formats::default()
            && run.link.is_none()
            && source(run) != "\\"
    };
    let mut lead: Vec<&Run> = runs.by_ref().take_while(is_lead).collect();
    let is_cell = matches!(block.kind, BlockKind::TableCell { .. });
    if is_cell && lead.len() > 1 && lead.len() == block.runs.len() {
        // The last pipe of an empty cell isn't before its text.
        lead.pop();
    }
    let lead = lead.last();
    let start = lead.map_or(block.source.start, |run| run.source.end);
    let is_tail = |run: &&Run| {
        let first = source(run).trim_start().chars().next();
        run.kind == RunKind::Symbol
            && (!holds_formatting(&block.kind) || first.is_none_or(|first| "#|=-".contains(first)))
    };
    let tail = block.runs.iter().rev().take_while(is_tail).last();
    let end = tail.map_or(block.source.end, |run| run.source.start);
    if !holds_formatting(&block.kind) {
        return start..end.max(start);
    }
    let part = |range: Range<usize>| text.get(range).unwrap_or("");
    let lead = part(block.source.start..start);
    let symbols = lead.trim_end_matches([' ', '\t']).len();
    // The symbols need one space, and what's inside a list item needs its indentation.
    let needed = if symbols > 0 {
        symbols.saturating_add(1)
    } else {
        let indentation = indentation(text, block);
        let is_enough = |length: &usize| lead.get(..*length).map(width) >= Some(indentation);
        (0..lead.len()).find(is_enough).unwrap_or(lead.len())
    };
    let symbols_end = start;
    let start = start.min(block.source.start.saturating_add(needed));
    let end = end.max(symbols_end);
    let tail = part(end..block.source.end);
    let spaces = tail
        .len()
        .saturating_sub(tail.trim_start_matches(' ').len());
    let end = end.saturating_add(spaces.saturating_sub(1));
    start..end.max(start)
}

/// How far the lines of a list item or footnote have to be from the start of its first one.
pub fn indentation(text: &str, block: &ViewBlock) -> usize {
    let marker = block.containers.iter().rev().find_map(|container| {
        let start = container.source.start;
        let marker = text.get(start..)?;
        let length = match container.kind {
            ContainerKind::Item { .. } => {
                let symbols = marker.find(['-', '*', '+', '.', ')'])?.saturating_add(1);
                let line = marker.get(symbols..)?.lines().next().unwrap_or("");
                let spaces = line.find(|character| character != ' ');
                let spaces = spaces.filter(|spaces| *spaces <= 4).unwrap_or(1);
                symbols.saturating_add(spaces)
            }
            ContainerKind::Footnote { .. } => 4,
            _ => return None,
        };
        let line = text.get(..start)?.rfind(['\n', '\r']);
        let line = line.map_or(0, |line_break| line_break.saturating_add(1));
        Some(width(text.get(line..start)?).saturating_add(length))
    });
    marker.unwrap_or(0)
}

/// How many columns the start of a line has. A tab goes to the next multiple of four.
pub fn width(line: &str) -> usize {
    line.chars().fold(0_usize, |width, character| {
        let next = width.saturating_add(1);
        if character == '\t' {
            next.next_multiple_of(4)
        } else {
            next
        }
    })
}

/// Adds the spaces that don't show to the letters of a block: the ones between its symbols and its
/// text, and the ones that start a later line in a list item.
fn with_hidden_spaces(
    shown: Vec<Letter>,
    text: &str,
    index: usize,
    block: &ViewBlock,
) -> Vec<Letter> {
    let content = content_of(text, block);
    let part = |range: Range<usize>| text.get(range).unwrap_or("");
    let is_indented = block.containers.iter().any(|container| {
        matches!(
            container.kind,
            ContainerKind::Item { .. } | ContainerKind::Footnote { .. }
        )
    });
    let hidden = |spaces: Range<usize>, formats, link: Option<(usize, Link)>| {
        spaces.map(move |start| Letter {
            shown: part(start..start.saturating_add(1)).into(),
            formats,
            kind: LetterKind::Text,
            link: link.clone(),
            block: index,
            run: 0,
            markdown: String::new(),
            is_hidden: true,
            source: start..start.saturating_add(1),
        })
    };
    let mut letters: Vec<Letter> = Vec::new();
    let mut end = content.start;
    for letter in shown {
        let last = letters.last();
        if last.is_none_or(|last| last.shown == "\n" && is_indented) {
            let gap = part(end..letter.source.start);
            let rest = gap.trim_start_matches(['>', ' ', '\t']);
            let prefix = gap.strip_suffix(rest).unwrap_or(gap);
            let symbols = prefix.trim_end_matches([' ', '\t']).len();
            let needed = if symbols > 0 {
                symbols.saturating_add(1)
            } else {
                0
            };
            let formats = last.map_or(Formats::default(), |last| last.formats);
            let link = last.and_then(|last| last.link.clone());
            let spaces = end.saturating_add(needed)..end.saturating_add(prefix.len());
            letters.extend(hidden(spaces, formats, link));
        }
        end = letter.source.end;
        letters.push(letter);
    }
    let gap = part(end.min(content.end)..content.end);
    let start = content.end.saturating_sub(gap.len());
    let symbols = gap.trim_end_matches([' ', '\t']).len();
    letters.extend(hidden(
        start.saturating_add(symbols)..content.end,
        Formats::default(),
        None,
    ));
    letters
}

fn push_block(
    letters: &mut Vec<Letter>,
    text: &str,
    index: usize,
    block: &ViewBlock,
) -> Result<()> {
    for (run_index, run) in block.runs.iter().enumerate() {
        let shown = block
            .text
            .get(run.screen.clone())
            .context("a run isn't in its block's text")?;
        // Raw HTML or math that covers several runs counts as one.
        let start = |letter: &Letter| {
            let is_same = letter.kind == LetterKind::Literal && letter.block == index;
            is_same.then_some(letter.run)
        };
        let run_index = match run.kind {
            RunKind::Literal => letters.last().and_then(start).unwrap_or(run_index),
            _ => run_index,
        };
        let kind = match run.kind {
            _ if !holds_formatting(&block.kind) => LetterKind::Fixed,
            RunKind::Prose => LetterKind::Text,
            RunKind::Literal if run.formats.contains(Format::Code) => LetterKind::Text,
            RunKind::Literal => LetterKind::Literal,
            RunKind::Image { .. } | RunKind::FootnoteReference => LetterKind::Object,
            RunKind::Symbol => bail!("hidden mode shows the symbols {shown:?}"),
        };
        let link = run
            .link
            .and_then(|link| Some((link, block.links.get(link)?.clone())));
        let is_character_code = text
            .get(run.source.clone())
            .is_some_and(|source| source.starts_with('&') && source != shown);
        let mut push = |shown: &str, source: Range<usize>| {
            let follows = letters.last().map(|letter: &Letter| letter.source.end);
            let has_escape = shown == "\n"
                && follows != Some(source.start)
                && text
                    .get(..source.start)
                    .is_some_and(|before| before.ends_with('\\'));
            let markdown = match kind {
                LetterKind::Object => text.get(source.clone()).unwrap_or(""),
                LetterKind::Text if is_character_code => text.get(source.clone()).unwrap_or(""),
                _ if has_escape => "\\",
                _ => "",
            };
            letters.push(Letter {
                shown: shown.into(),
                formats: run.formats,
                kind,
                link: link.clone(),
                block: index,
                run: run_index,
                markdown: markdown.into(),
                is_hidden: false,
                source,
            });
        };
        if text.get(run.source.clone()) == Some(shown) {
            let mut start = run.source.start;
            for character in shown.chars() {
                let end = start.saturating_add(character.len_utf8());
                push(character.encode_utf8(&mut [0; 4]), start..end);
                start = end;
            }
        } else {
            push(shown, run.source.clone());
        }
    }
    Ok(())
}

pub fn holds_formatting(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Paragraph
            | BlockKind::Heading(_)
            | BlockKind::TableCell { .. }
            | BlockKind::Blank
    )
}

/// Compares the letters on screen with the ones that should be there. `typed` says which of those
/// are new.
///
/// Returns `None` if they aren't the same words, links and images. A space at the start or end of
/// some formatting can have any, because markdown can't have one there.
pub fn miss(
    intended: &[Letter],
    typed: &Range<usize>,
    actual: &[Letter],
    can_become_literal: bool,
) -> Option<Miss> {
    if intended.len() != actual.len() {
        return None;
    }
    let all = intended;
    let every_actual = actual;
    let mut character = String::new();
    let mut last: Option<(&Letter, &Letter)> = None;
    let mut is_punctuation = false;
    let has_format = |index: Option<usize>, format: Format| {
        let letter = index.and_then(|index| intended.get(index));
        letter.is_some_and(|letter| letter.formats.contains(format))
    };
    let mut pairs = intended.iter().zip(actual).enumerate();
    pairs.try_fold(Miss::Nothing, |worst, (index, (intended, actual))| {
        // What a reader sees as one character has to keep one format.
        character.push_str(&intended.shown);
        let is_part = !intended.shown.is_ascii()
            && !intended.is_space()
            && last.is_some_and(|(last, _)| !last.is_space())
            && character.graphemes(true).count() == 1;
        if !is_part {
            character.clone_from(&intended.shown);
            is_punctuation = intended.is_punctuation();
        }
        if is_part
            && last.is_some_and(|(last_intended, last_actual)| {
                last_intended.formats == intended.formats && last_actual.formats != actual.formats
            })
        {
            return None;
        }
        last = Some((intended, actual));
        let is_line_break =
            |letter: &Letter| letter.shown == "\n" && letter.kind == LetterKind::Text;
        // A space that would change its block can be a character code.
        let code = space_code(&intended.shown);
        let is_plain =
            |letter: &Letter| letter.markdown.is_empty() || Some(&*letter.markdown) == code;
        if intended.shown != actual.shown
            || (intended.markdown != actual.markdown
                && !(code.is_some() && is_plain(intended) && is_plain(actual))
                && !actual.is_code()
                && !(intended.shown == "\n" && !(is_line_break(intended) && is_line_break(actual))))
        {
            return None;
        }
        if intended.is_space() {
            let is_source = intended.kind == LetterKind::Text && actual.kind == LetterKind::Fixed;
            if is_source || joins_links(all, every_actual, index) {
                return None;
            }
            let is_inside = is_lost_inside(all, index, actual);
            return Some(if is_inside {
                worst.max(Miss::Space)
            } else {
                worst
            });
        }
        let is_cut = intended.kind == LetterKind::Cut;
        let is_same_kind = intended.kind == actual.kind
            || is_cut && matches!(actual.kind, LetterKind::Text | LetterKind::Literal)
            // In a block of its own, raw HTML is source.
            || intended.kind == LetterKind::Literal && actual.kind == LetterKind::Fixed
            || can_become_literal
                && intended.kind == LetterKind::Text
                && actual.kind == LetterKind::Literal;
        let address = |letter: &Letter| letter.link.as_ref().map(|(_, link)| link.clone());
        if !is_same_kind || !is_cut && address(intended) != address(actual) {
            return None;
        }
        let is_extra = |format: &&Format| {
            actual.formats.contains(**format) && !intended.formats.contains(**format)
        };
        let has_extra = Format::ALL.iter().any(|format| is_extra(&format));
        // Formatting can spread to a letter from the ones beside it, but not from nowhere.
        let mut extra = Format::ALL.iter().filter(is_extra);
        if extra.any(|format| {
            !has_format(index.checked_sub(1), *format) && !has_format(index.checked_add(1), *format)
        }) {
            return None;
        }
        Some(worst.max(if intended.formats == actual.formats {
            Miss::Nothing
        } else if is_punctuation && !has_extra {
            Miss::Punctuation
        } else if typed.contains(&index) {
            Miss::Typed
        } else {
            Miss::Letters
        }))
    })
}

/// Whether a space lost some formatting or a link that the letters on both sides of it should have.
fn is_lost_inside(intended: &[Letter], index: usize, actual: &Letter) -> bool {
    let is_text = |letter: &&Letter| !letter.is_space() || letter.shown == "\n";
    let above = intended.iter().take(index).rfind(is_text);
    let below = intended.iter().skip(index).find(is_text);
    let Some((above, below)) = above.zip(below) else {
        return false;
    };
    let is_line = above.shown != "\n" && below.shown != "\n" && actual.shown != "\n";
    let is_lost = |format: &Format| {
        above.formats.contains(*format)
            && below.formats.contains(*format)
            && intended
                .get(index)
                .is_some_and(|space| space.formats.contains(*format))
            && !actual.formats.contains(*format)
    };
    let is_split = above.link.is_some() && above.link == below.link && actual.link.is_none();
    is_line && (is_split || Format::ALL.iter().any(is_lost))
}

/// Whether two links with a space between them became one.
fn joins_links(intended: &[Letter], actual: &[Letter], index: usize) -> bool {
    let is_text = |letter: &Letter| !letter.is_space();
    let above = intended.iter().take(index).rposition(is_text);
    let below = intended.iter().skip(index).position(is_text);
    let below = below.map(|below| index.saturating_add(below));
    let link = |letters: &[Letter], index: Option<usize>| {
        let letter = letters.get(index?)?;
        letter.link.as_ref().map(|(link, _)| (letter.block, *link))
    };
    let is_one = |letters| {
        let above = link(letters, above);
        above.is_some() && above == link(letters, below)
    };
    is_one(actual) && !is_one(intended)
}

pub fn describe(letters: &[Letter]) -> String {
    let mut description = String::new();
    let mut formats = Formats::default();
    for letter in letters {
        for (format, name) in [
            (Format::Bold, "b"),
            (Format::Italic, "i"),
            (Format::Strikethrough, "s"),
            (Format::Code, "c"),
        ] {
            if letter.formats.contains(format) != formats.contains(format) {
                let slash = if formats.contains(format) { "/" } else { "" };
                description.push_str(&format!("{{{slash}{name}}}"));
            }
        }
        formats = letter.formats;
        description.push_str(if letter.is_hidden {
            "{ }"
        } else {
            &letter.shown
        });
    }
    description
}
