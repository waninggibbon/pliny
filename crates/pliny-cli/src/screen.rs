use std::{cell::OnceCell, ops::Range};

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
    /// The markdown for an image or a footnote's label, and the backslash of a line break that has
    /// one.
    pub markdown: String,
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

/// How many of an intended text's letters have the wrong formatting, or rather which ones. From
/// the best to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Miss {
    Nothing,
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
    document: Document,
    section: usize,
    faded: OnceCell<View>,
}

impl Screen {
    pub fn new(document: &Document, section: usize) -> Result<Self> {
        let text = document
            .section_text(section)
            .context("the section is gone")?;
        let view =
            View::new(document, section, ViewMode::Hidden).context("the section has no view")?;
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
                    source: last.source.end..block.source.start,
                });
            }
            starts.push(letters.len());
            push_block(&mut letters, &text, index, block)?;
        }
        Ok(Self {
            text,
            view,
            letters,
            starts,
            document: document.clone(),
            section,
            faded: OnceCell::new(),
        })
    }

    pub fn of_text(text: &str) -> Result<Self> {
        // The document drops one byte order mark, which this supplies.
        Self::new(&Document::new([format!("\u{feff}{text}").as_str()]), 0)
    }

    /// Has the lines under table headings too, which hidden mode leaves out.
    pub fn faded(&self) -> Result<&View> {
        if let Some(view) = self.faded.get() {
            return Ok(view);
        }
        let view = View::new(&self.document, self.section, ViewMode::Faded);
        let view = view.context("the section has no view")?;
        Ok(self.faded.get_or_init(|| view))
    }

    /// How many letters come before a place in the source.
    pub fn index_at(&self, offset: usize) -> usize {
        self.index_of(self.view.screen_position(offset))
    }

    fn index_of(&self, position: ScreenPosition) -> usize {
        let start = self.starts.get(position.block).copied().unwrap_or(0);
        let mut offset = 0;
        let letters = self.letters.iter().skip(start);
        let before = letters.take_while(|letter| {
            let is_before = offset < position.offset;
            offset = offset.saturating_add(letter.shown.len());
            is_before
        });
        start.saturating_add(before.count())
    }

    /// The content of the block at a place, without the symbols that start and end the block.
    pub fn content_at(&self, faded: &View, offset: usize) -> Range<usize> {
        let mut blocks = faded.blocks().iter();
        let block = blocks.find(|block| offset <= block.source.end);
        block.map_or(offset..offset, |block| content_of(&self.text, block))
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

    /// The blocks that a range of the source is in. Where two of them meet, the first counts.
    pub fn blocks_in<'a>(
        &'a self,
        range: &Range<usize>,
    ) -> Result<impl Iterator<Item = &'a ViewBlock> + use<'a>> {
        let blocks = self.faded()?.blocks();
        let ends_before = |offset: usize| {
            let before = blocks.iter().take_while(|block| block.source.end < offset);
            before.count().min(blocks.len().saturating_sub(1))
        };
        let (first, last) = (ends_before(range.start), ends_before(range.end));
        let count = last.saturating_sub(first).saturating_add(1);
        Ok(blocks.iter().skip(first).take(count))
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
    let lead = runs.by_ref().take_while(is_lead).last();
    let start = lead.map_or(block.source.start, |run| run.source.end);
    let is_tail = |run: &&Run| {
        run.kind == RunKind::Symbol
            && source(run)
                .trim_start()
                .chars()
                .next()
                .is_none_or(|first| "#|=-".contains(first))
    };
    let tail = block.runs.iter().rev().take_while(is_tail).last();
    let end = tail.map_or(block.source.end, |run| run.source.start);
    start..end.max(start)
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
        let mut push = |shown: &str, source: Range<usize>| {
            let follows = letters.last().map(|letter: &Letter| letter.source.end);
            let has_escape = shown == "\n"
                && follows != Some(source.start)
                && text
                    .get(..source.start)
                    .is_some_and(|before| before.ends_with('\\'));
            let markdown = match kind {
                LetterKind::Object => text.get(source.clone()).unwrap_or(""),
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
/// Returns `None` if they aren't the same words, links and images. Spaces can have any formatting,
/// because markdown can't always give them the right one.
pub fn miss(
    intended: &[Letter],
    typed: &Range<usize>,
    actual: &[Letter],
    can_become_literal: bool,
) -> Option<Miss> {
    if intended.len() != actual.len() {
        return None;
    }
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
        // A line break in code can't have a backslash.
        let is_line_break = |letter: &Letter| {
            letter.shown == "\n" && letter.kind == LetterKind::Text && !letter.is_code()
        };
        if intended.shown != actual.shown
            || (intended.markdown != actual.markdown
                && !(intended.shown == "\n" && !(is_line_break(intended) && is_line_break(actual))))
        {
            return None;
        }
        if intended.is_space() {
            return Some(worst);
        }
        let is_cut = intended.kind == LetterKind::Cut;
        let is_same_kind = intended.kind == actual.kind
            || is_cut && matches!(actual.kind, LetterKind::Text | LetterKind::Literal)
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
        description.push_str(&letter.shown);
    }
    description
}
