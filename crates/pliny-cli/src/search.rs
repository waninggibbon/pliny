use std::ops::Range;

use anyhow::Result;
use pliny_doc::{Format, Formats};

use crate::screen::{Letter, LetterKind, Miss, Screen};

/// How many ways to write some text it tries before it gives up.
const MOST_TRIES: usize = 3000;
const MOST_ASSIGNMENTS: usize = 200;

/// Looks for markdown that gives some letters more of their formatting than `miss`, by trying
/// symbols around the formatted text near the change and parsing each result.
///
/// A space isn't worth ending some formatting inside a word and starting it again, so that only
/// counts if `after` does so as often.
///
/// It knows nothing of the parser's rules or of how the editor chooses symbols, so it can show
/// that the editor missed something. It's slow, and only runs when an edit loses formatting.
pub fn find_better(
    before: &Screen,
    after: &Screen,
    intended: &[Letter],
    near: &Range<usize>,
    miss: Option<Miss>,
    miss_of: impl Fn(&Screen) -> Option<Miss>,
) -> Result<Option<String>> {
    let Some(part) = Part::new(before, intended, formatted_around(intended, near), near)? else {
        return Ok(None);
    };
    let mut tries = MOST_TRIES;
    let split_words = after.split_words();
    for formats in part.assignments(miss).into_iter().take(MOST_ASSIGNMENTS) {
        let mut writer = Writer {
            part: &part,
            formats: &formats,
            found: None,
            tries: &mut tries,
            is_better: |text: &str| {
                let screen = Screen::of_text(text)?;
                let found = miss_of(&screen);
                if miss == Some(Miss::Space) && screen.split_words() > split_words {
                    return Ok(false);
                }
                Ok(found.is_some_and(|found| miss.is_none_or(|miss| found < miss)))
            },
        };
        writer.run()?;
        if writer.found.is_some() {
            return Ok(writer.found);
        }
    }
    Ok(None)
}

/// Whether [`find_better`] can write the text near a change. It can't if some of that is code or
/// raw source.
pub fn can_write(letters: &[Letter], near: &Range<usize>) -> bool {
    let mut letters = letters
        .get(formatted_around(letters, near))
        .into_iter()
        .flatten();
    letters.all(|letter| letter.kind != LetterKind::Fixed)
}

/// The letters near a change, and the ones on both sides for as long as they have formatting.
fn formatted_around(letters: &[Letter], near: &Range<usize>) -> Range<usize> {
    let is_plain = |letter: &Letter| letter.is_plain();
    let start = letters.iter().take(near.start).rposition(is_plain);
    let start = start.map_or(0, |start| start.saturating_add(1));
    let rest = letters.iter().skip(near.end);
    let end = rest.clone().position(is_plain).unwrap_or(rest.len());
    start..near.end.saturating_add(end)
}

/// Letters that change formatting together.
struct Chunk {
    text: String,
    formats: Formats,
    /// The index of the link in [`Part::links`].
    link: Option<usize>,
    /// What else it could have, if markdown can't give it its own.
    can_lose: bool,
    is_typed: bool,
    /// The spaces and line breaks after it.
    space: String,
    ends_paragraph: bool,
}

struct Part {
    before: String,
    after: String,
    leading_space: String,
    chunks: Vec<Chunk>,
    /// What closes each link.
    links: Vec<String>,
}

impl Part {
    /// Returns `None` if some of it can't hold formatting.
    fn new(
        screen: &Screen,
        letters: &[Letter],
        range: Range<usize>,
        near: &Range<usize>,
    ) -> Result<Option<Self>> {
        let content = |offset: usize| screen.content_at(offset);
        let is_old = |letter: &&Letter| !letter.source.is_empty();
        let old_before = letters.iter().take(range.start).rfind(is_old);
        let old_after = letters.iter().skip(range.end).find(is_old);
        let start = match old_before {
            Some(letter) if letter.kind == LetterKind::BlockBreak => {
                content(letter.source.end).start
            }
            Some(letter) => with_line_prefix(screen, letter).1.end,
            None => content(0).start,
        };
        let end = match old_after {
            Some(letter) if letter.kind == LetterKind::BlockBreak => {
                content(letter.source.start).end
            }
            Some(letter) => {
                let start = letter.source.start;
                start.saturating_sub(usize::from(screen.is_after_escape(start)))
            }
            None => content(screen.text.len()).end,
        };
        let part = |range: Range<usize>| screen.text.get(range).unwrap_or("").to_string();
        let mut found = Self {
            before: part(0..start),
            after: part(end..screen.text.len()),
            leading_space: String::new(),
            chunks: Vec::new(),
            links: Vec::new(),
        };
        let mut last: Option<&Letter> = None;
        for (index, letter) in letters.iter().enumerate().take(range.end).skip(range.start) {
            if letter.kind == LetterKind::Fixed {
                return Ok(None);
            }
            let is_break = letter.shown == "\n";
            if is_break || letter.is_space() && !letter.is_code() {
                let text = if is_break && letter.source.is_empty() {
                    "\n".into()
                } else if letter.kind == LetterKind::BlockBreak {
                    part(content(letter.source.start).end..content(letter.source.end).start)
                } else if is_break {
                    let (has_escape, source) = with_line_prefix(screen, letter);
                    let text = part(source);
                    if has_escape {
                        format!("\\{text}")
                    } else {
                        text
                    }
                } else {
                    letter.shown.clone()
                };
                let ends_line = |space: &str| space.contains(['\n', '\r']);
                match found.chunks.last_mut() {
                    Some(chunk) => {
                        chunk.ends_paragraph |= letter.kind == LetterKind::BlockBreak
                            || is_break && ends_line(&chunk.space);
                        chunk.space.push_str(&text);
                    }
                    None => found.leading_space.push_str(&text),
                }
                last = None;
                continue;
            }
            found.push(screen, letter, last, near.contains(&index));
            last = Some(letter);
        }
        found.finish_code(letters.iter().any(|letter| letter.shown == "|"));
        Ok(Some(found))
    }

    fn push(&mut self, screen: &Screen, letter: &Letter, last: Option<&Letter>, is_typed: bool) {
        let source = screen.text.get(letter.source.clone()).unwrap_or("");
        let is_address = letter.kind == LetterKind::Literal && letter.link.is_some();
        let is_punctuation =
            |character: &str| matches!(character.as_bytes(), [byte] if byte.is_ascii_punctuation());
        let text = if letter.is_code() {
            letter.shown.clone()
        } else if letter.kind != LetterKind::Literal
            && (source.is_empty() || source == letter.shown)
            && is_punctuation(&letter.shown)
        {
            format!("\\{}", letter.shown)
        } else if source.is_empty() {
            letter.shown.clone()
        } else {
            source.into()
        };
        let is_same_link =
            last.is_some_and(|last| (last.block, &last.link) == (letter.block, &letter.link));
        let link = letter
            .link
            .as_ref()
            .filter(|_| !is_address)
            .map(|(index, _)| {
                let latest = self.links.len().checked_sub(1);
                let is_open = self.chunks.last().is_some_and(|chunk| chunk.link.is_some());
                match latest.filter(|_| is_same_link || is_open && last.is_none()) {
                    Some(latest) => latest,
                    None => {
                        self.links.push(link_end(screen, letter, *index));
                        self.links.len().saturating_sub(1)
                    }
                }
            });
        let joins = |chunk: &&mut Chunk| {
            last.is_some_and(|last| {
                (chunk.formats, chunk.link, last.kind) == (letter.formats, link, letter.kind)
                    && chunk.is_typed == is_typed
                    && is_same_link
                    && (letter.is_code()
                        || letter.kind == LetterKind::Literal
                        || last.is_punctuation() == letter.is_punctuation())
            })
        };
        match self.chunks.last_mut().filter(joins) {
            Some(chunk) if is_address => {
                chunk.text.pop();
                chunk.text.push_str(&format!("{text}>"));
            }
            Some(chunk) => chunk.text.push_str(&text),
            None => self.chunks.push(Chunk {
                text: if is_address {
                    format!("<{text}>")
                } else {
                    text
                },
                formats: letter.formats,
                link,
                can_lose: letter.is_punctuation(),
                is_typed,
                space: String::new(),
                ends_paragraph: false,
            }),
        }
    }

    fn finish_code(&mut self, has_pipes: bool) {
        for chunk in &mut self.chunks {
            if !chunk.formats.contains(Format::Code) {
                continue;
            }
            if has_pipes && self.before.contains('|') {
                chunk.text = chunk.text.replace('|', "\\|");
            }
            let mut ticks = String::from("`");
            while chunk
                .text
                .split(|other| other != '`')
                .any(|run| run == ticks)
            {
                ticks.push('`');
            }
            let is_padded = chunk.text.starts_with(['`', ' '])
                && !chunk.text.chars().all(|character| character == ' ')
                || chunk.text.ends_with('`');
            let pad = if is_padded { " " } else { "" };
            chunk.text = format!("{ticks}{pad}{}{pad}{ticks}", chunk.text);
        }
    }

    /// The formats to give each chunk, starting with its own. The others lose something, and only
    /// what has to be lost before the result is as bad as `miss`.
    fn assignments(&self, miss: Option<Miss>) -> Vec<Vec<Formats>> {
        let differs = |index: usize, other: Option<usize>| {
            let formats = |index: usize| self.chunks.get(index).map(|chunk| chunk.formats);
            other.and_then(formats) != formats(index)
        };
        let choices = |index: usize, chunk: &Chunk| {
            let can_lose = chunk.can_lose
                && miss.is_none_or(|miss| miss > Miss::Punctuation)
                && (differs(index, index.checked_sub(1)) || differs(index, index.checked_add(1)));
            let can_change = chunk.is_typed && miss.is_none_or(|miss| miss > Miss::Typed);
            let mut choices = vec![chunk.formats];
            for bits in 0..8_u8 {
                let has = |bit: u8| bits & bit != 0;
                let formats = [
                    (Format::Bold, has(1)),
                    (Format::Italic, has(2)),
                    (Format::Strikethrough, has(4)),
                    (Format::Code, chunk.formats.contains(Format::Code)),
                ];
                let is_less = formats
                    .iter()
                    .all(|(format, is_on)| !is_on || chunk.formats.contains(*format));
                let formats = formats
                    .iter()
                    .filter(|(_, is_on)| *is_on)
                    .fold(Formats::default(), |formats, (format, _)| {
                        formats.with(*format)
                    });
                if (can_change || can_lose && is_less) && formats != chunk.formats {
                    choices.push(formats);
                }
            }
            choices
        };
        let mut every: Vec<(usize, Vec<Formats>)> = vec![(0, Vec::new())];
        for (index, chunk) in self.chunks.iter().enumerate() {
            let choices = choices(index, chunk);
            let longer = every.iter().flat_map(|(changes, formats)| {
                choices.iter().enumerate().map(|(rank, choice)| {
                    let formats = formats.iter().copied().chain([*choice]);
                    (
                        changes.saturating_add(usize::from(rank > 0)),
                        formats.collect(),
                    )
                })
            });
            every = longer.collect();
            every.sort_by_key(|(changes, _)| *changes);
            every.truncate(MOST_ASSIGNMENTS);
        }
        every.into_iter().map(|(_, formats)| formats).collect()
    }
}

/// Whether a line break has a backslash before it, and its source with the symbols that start the
/// next line, such as a quote's.
fn with_line_prefix(screen: &Screen, letter: &Letter) -> (bool, Range<usize>) {
    if letter.shown != "\n" || letter.source.is_empty() {
        return (false, letter.source.clone());
    }
    let rest = screen.text.get(letter.source.end..).unwrap_or("");
    let is_shown = |offset: usize| {
        let mut letters = screen.letters.iter();
        letters.any(|letter| letter.source.contains(&offset))
    };
    let prefix = rest
        .char_indices()
        .find(|(offset, character)| {
            !matches!(character, '>' | ' ' | '\t')
                || is_shown(letter.source.end.saturating_add(*offset))
        })
        .map_or(rest.len(), |(offset, _)| offset);
    (
        screen.is_after_escape(letter.source.start),
        letter.source.start..letter.source.end.saturating_add(prefix),
    )
}

/// The symbols after a link's text.
fn link_end(screen: &Screen, letter: &Letter, link: usize) -> String {
    let block = screen.view.blocks().get(letter.block);
    let end = block.and_then(|block| {
        let last = block.runs.iter().rfind(|run| run.link == Some(link))?;
        let rest = screen.text.get(last.source.end..block.source.end)?;
        let start = rest.find(']')?;
        let next = block
            .runs
            .iter()
            .find(|run| run.source.start >= last.source.end);
        let length = next.map_or(rest.len(), |next| next.source.start - last.source.end);
        rest.get(start..length)
    });
    let end = end.unwrap_or("]");
    // Symbols after the link are up to the search.
    let closed = end
        .rfind([')', ']'])
        .map_or(end.len(), |last| last.saturating_add(1));
    end.get(..closed).unwrap_or(end).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pair {
    Format(Format),
    Link(usize),
}

struct Writer<'a, F: Fn(&str) -> Result<bool>> {
    part: &'a Part,
    formats: &'a [Formats],
    found: Option<String>,
    tries: &'a mut usize,
    is_better: F,
}

impl<F: Fn(&str) -> Result<bool>> Writer<'_, F> {
    /// Tries the ways with the fewest unusual choices first.
    fn run(&mut self) -> Result<()> {
        let start = format!("{}{}", self.part.before, self.part.leading_space);
        for unusual in 0..12 {
            let mut has_more = false;
            self.write(0, &start, &[], unusual, &mut has_more)?;
            if self.found.is_some() || *self.tries == 0 || !has_more {
                break;
            }
        }
        Ok(())
    }

    fn write(
        &mut self,
        index: usize,
        text: &str,
        open: &[Pair],
        unusual: usize,
        has_more: &mut bool,
    ) -> Result<()> {
        if self.found.is_some() || *self.tries == 0 {
            return Ok(());
        }
        let chunk = self.part.chunks.get(index);
        let last = index
            .checked_sub(1)
            .and_then(|last| self.part.chunks.get(last));
        let mut wanted: Vec<Pair> = Vec::new();
        if let (Some(chunk), Some(formats)) = (chunk, self.formats.get(index)) {
            let formats = [Format::Strikethrough, Format::Bold, Format::Italic]
                .into_iter()
                .filter(|format| formats.contains(*format));
            wanted = formats.map(Pair::Format).collect();
            wanted.splice(0..0, chunk.link.map(Pair::Link));
        }
        let must_close = last.is_some_and(|last| last.ends_paragraph);
        let space = last.map_or("", |last| last.space.as_str());
        let mut ways: Vec<(usize, String, Vec<Pair>)> = Vec::new();
        for kept in 0..=open.len() {
            let (kept, closed) = open.split_at_checked(kept).unwrap_or((open, &[]));
            if must_close && !kept.is_empty() || !kept.iter().all(|pair| wanted.contains(pair)) {
                continue;
            }
            // A link's symbols go around all of it at once.
            if closed
                .iter()
                .any(|pair| matches!(pair, Pair::Link(_)) && wanted.contains(pair))
            {
                continue;
            }
            let missing: Vec<Pair> = wanted
                .iter()
                .copied()
                .filter(|pair| !kept.contains(pair))
                .collect();
            let symbols: String = closed.iter().rev().map(|pair| self.close(*pair)).collect();
            for order in orders(&missing) {
                let opened: String = order.iter().map(|pair| self.open(*pair)).collect();
                let all = kept.iter().copied().chain(order).collect();
                let length = symbols.len().saturating_add(opened.len());
                ways.push((length, format!("{symbols}{space}{opened}"), all));
            }
        }
        ways.sort_by_key(|(length, ..)| *length);
        *has_more |= ways.len() > unusual.saturating_add(1);
        let Some(chunk) = chunk else {
            let Some((_, symbols, _)) = ways.get(unusual) else {
                return Ok(());
            };
            *self.tries = self.tries.saturating_sub(1);
            let text = [text, symbols, &self.part.after].concat();
            if (self.is_better)(&text)? {
                self.found = Some(text);
            }
            return Ok(());
        };
        for (rank, (_, symbols, open)) in ways.iter().enumerate().take(unusual.saturating_add(1)) {
            let text = [text, symbols, &chunk.text].concat();
            let unusual = unusual.saturating_sub(rank);
            self.write(index.saturating_add(1), &text, open, unusual, has_more)?;
        }
        Ok(())
    }

    fn open(&self, pair: Pair) -> &'static str {
        match pair {
            Pair::Format(format) => symbols(format),
            Pair::Link(_) => "[",
        }
    }

    fn close(&self, pair: Pair) -> &str {
        match pair {
            Pair::Format(format) => symbols(format),
            Pair::Link(link) => self.part.links.get(link).map_or("]", String::as_str),
        }
    }
}

fn symbols(format: Format) -> &'static str {
    match format {
        Format::Bold => "**",
        Format::Italic => "*",
        Format::Strikethrough => "~~",
        Format::Code => "",
    }
}

fn orders(pairs: &[Pair]) -> Vec<Vec<Pair>> {
    let mut orders: Vec<Vec<Pair>> = vec![Vec::new()];
    for pair in pairs {
        let longer = orders.iter().flat_map(|order| {
            (0..=order.len()).map(|place| {
                let mut order = order.clone();
                order.insert(place, *pair);
                order
            })
        });
        orders = longer.collect();
    }
    orders
}
