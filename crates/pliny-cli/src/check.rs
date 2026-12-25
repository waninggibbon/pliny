use std::{fmt, ops::Range};

use anyhow::{Context as _, Result, bail, ensure};
use pliny_doc::{
    BlockKind, Command, ContainerKind, Document, Format, Formats, Outcome, RunKind, Selection,
    View, ViewBlock, ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

/// How often commands had to do something other than what the writer asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub format_commands: u64,
    /// Formatting commands that changed nothing because markdown can't say it.
    pub refused: u64,
    pub edits: u64,
    /// Typing and deleting that moved symbols or took formatting off punctuation.
    pub adjusted: u64,
    /// Typing that couldn't have the formatting it should.
    pub unformatted: u64,
    /// Typing and deleting that changed what other text means, as typing a star can.
    pub reinterpreted: u64,
    /// Typing that finished some formatting.
    pub substitutions: u64,
}

impl Tally {
    pub fn add(&mut self, other: Self) {
        self.format_commands = self.format_commands.saturating_add(other.format_commands);
        self.refused = self.refused.saturating_add(other.refused);
        self.edits = self.edits.saturating_add(other.edits);
        self.adjusted = self.adjusted.saturating_add(other.adjusted);
        self.unformatted = self.unformatted.saturating_add(other.unformatted);
        self.reinterpreted = self.reinterpreted.saturating_add(other.reinterpreted);
        self.substitutions = self.substitutions.saturating_add(other.substitutions);
    }
}

impl fmt::Display for Tally {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "Formatting commands: {}, and markdown couldn't say {}.",
            self.format_commands, self.refused
        )?;
        write!(
            formatter,
            "Edits: {}. {} moved symbols, {} couldn't have the right formatting, {} changed what \
             other text means, and {} finished some formatting.",
            self.edits, self.adjusted, self.unformatted, self.reinterpreted, self.substitutions
        )
    }
}

/// Runs commands and compares what each does to the screen with what it should do.
///
/// It works out the intended result from the characters and styles on screen before the command,
/// and reads the result by parsing the text again.
#[derive(Default)]
pub struct Checker {
    next: NextFormats,
    pub tally: Tally,
}

/// What the next letter should be formatted with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NextFormats {
    #[default]
    LikeTextAround,
    These(Formats),
    /// The text can't tell, for example in the middle of a symbol.
    Unknown,
}

impl NextFormats {
    fn known(self) -> Option<Formats> {
        match self {
            Self::These(formats) => Some(formats),
            Self::LikeTextAround | Self::Unknown => None,
        }
    }

    fn unless(self, around: Self) -> Self {
        if self == around && self != Self::Unknown {
            Self::LikeTextAround
        } else {
            self
        }
    }

    fn or_around(self, screen: &Screen, offset: usize, mode: ViewMode) -> Result<Self> {
        match self {
            Self::LikeTextAround => formats_at(screen, offset, mode),
            known => Ok(known),
        }
    }
}

/// One character on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Letter {
    shown: String,
    formats: Formats,
    kind: LetterKind,
    /// The address, if it's part of a link.
    link: Option<String>,
    /// Which link in its block it's part of.
    link_index: Option<usize>,
    block: usize,
    source: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LetterKind {
    Text,
    Object,
    /// Raw HTML, math or an address.
    Literal,
    /// In a block that can't hold formatting.
    Fixed,
}

impl Letter {
    fn is_space(&self) -> bool {
        self.shown.chars().all(char::is_whitespace)
    }

    fn is_word(&self) -> bool {
        self.shown.chars().any(char::is_alphanumeric) || self.kind == LetterKind::Object
    }

    fn can_have(&self, format: Format) -> bool {
        match self.kind {
            LetterKind::Text => true,
            LetterKind::Object | LetterKind::Literal => format != Format::Code,
            LetterKind::Fixed => false,
        }
    }
}

/// One section as the writer sees it in hidden mode.
struct Screen {
    text: String,
    view: View,
    letters: Vec<Letter>,
    blocks: Vec<(BlockKind, Vec<ContainerKind>)>,
    /// Has the lines under table headings too, which hidden mode leaves out.
    faded: View,
}

impl Screen {
    fn new(document: &Document, section: usize) -> Result<Self> {
        let text = document
            .section_text(section)
            .context("the section is gone")?;
        let view =
            View::new(document, section, ViewMode::Hidden).context("the section has no view")?;
        let mut letters = Vec::new();
        for (index, block) in view.blocks().iter().enumerate() {
            let is_fixed = !holds_formatting(&block.kind);
            for run in &block.runs {
                let shown = block
                    .text
                    .get(run.screen.clone())
                    .context("a run isn't in its block's text")?;
                let kind = match run.kind {
                    _ if is_fixed => LetterKind::Fixed,
                    RunKind::Prose => LetterKind::Text,
                    RunKind::Literal if run.formats.contains(Format::Code) => LetterKind::Text,
                    RunKind::Literal => LetterKind::Literal,
                    RunKind::Image { .. } | RunKind::FootnoteReference => LetterKind::Object,
                    RunKind::Symbol => bail!("hidden mode shows the symbols {shown:?}"),
                };
                let link = run.link.and_then(|link| block.links.get(link));
                let mut push = |shown: &str, source| {
                    letters.push(Letter {
                        shown: shown.into(),
                        formats: run.formats,
                        kind,
                        link: link.map(|link| link.address.clone()),
                        link_index: run.link,
                        block: index,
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
        }
        let blocks = view
            .blocks()
            .iter()
            .map(|block| {
                let containers = block.containers.iter();
                let containers = containers.map(|container| container.kind.clone());
                (block.kind.clone(), containers.collect())
            })
            .collect();
        let faded =
            View::new(document, section, ViewMode::Faded).context("the section has no view")?;
        Ok(Self {
            text,
            view,
            letters,
            blocks,
            faded,
        })
    }

    fn of_text(text: &str) -> Result<Self> {
        // The document drops one byte order mark, which this supplies.
        Self::new(&Document::new([format!("\u{feff}{text}").as_str()]), 0)
    }

    /// How many letters come before a place in the source.
    fn index_at(&self, offset: usize) -> usize {
        self.letters
            .partition_point(|letter| letter.source.start < offset)
    }

    /// How many lines end with a backslash that keeps the line break.
    fn hard_line_breaks(&self) -> usize {
        let letters = self.letters.iter();
        letters
            .filter(|letter| letter.shown == "\n" && self.is_after_escape(letter.source.start))
            .count()
    }

    fn is_after_escape(&self, offset: usize) -> bool {
        let Some(backslash) = offset.checked_sub(1) else {
            return false;
        };
        let letter = self.letters.get(self.index_at(backslash));
        self.text.as_bytes().get(backslash) == Some(&b'\\')
            && letter.is_none_or(|letter| letter.source.start != backslash)
    }

    fn is_in_table_rule(&self, offset: usize) -> bool {
        self.blocks_in(&(offset..offset))
            .any(|block| block.kind == BlockKind::TableRule)
    }

    fn blocks_in(&self, range: &Range<usize>) -> impl Iterator<Item = &ViewBlock> {
        let blocks = self.faded.blocks().iter();
        let start = range.start;
        let end = range.end;
        blocks
            .skip_while(move |block| block.source.end < start)
            .enumerate()
            .take_while(move |(index, block)| *index == 0 || block.source.start < end)
            .map(|(_, block)| block)
    }

    /// Whether typing here has nothing to do with formatting, as in a code block.
    fn is_plain(&self, range: &Range<usize>) -> bool {
        let is_everything = *range == (0..self.text.len()) && self.faded.blocks().len() > 1;
        let is_cell = |block: &ViewBlock| matches!(block.kind, BlockKind::TableCell { .. });
        let joins_cells = self.blocks_in(range).count() > 1 && self.blocks_in(range).any(is_cell);
        is_everything
            || joins_cells
            || self
                .blocks_in(range)
                .any(|block| !holds_formatting(&block.kind))
    }

    /// What is between a block and the one before or after it. Returns `None` if the block starts
    /// with symbols of its own, such as a list marker.
    fn break_beside(&self, block: &Range<usize>, is_before: bool) -> Option<Range<usize>> {
        let blocks = self.faded.blocks();
        let index = blocks.iter().position(|other| other.source == *block)?;
        let beside = if is_before {
            index.checked_sub(1)
        } else {
            index.checked_add(1)
        };
        let is_at_cell = [Some(index), beside]
            .into_iter()
            .filter_map(|index| blocks.get(index?))
            .any(|block| matches!(block.kind, BlockKind::TableCell { .. }));
        if is_at_cell {
            return Some(block.end..block.end);
        }
        if !is_before {
            let next = blocks.get(index.checked_add(1)?);
            return Some(block.end..next.map_or(block.end, |next| next.source.start));
        }
        let letter = self.letters.get(self.index_at(block.start));
        let first = letter.map_or(block.end, |letter| letter.source.start);
        let symbols = self.text.get(block.start..first.min(block.end))?;
        let has_padding = symbols.contains('`') && blocks.get(index)?.containers.is_empty();
        let is_formatting = |symbol: char| {
            matches!(symbol, '*' | '_' | '~' | '`' | '[' | '\\' | '!')
                || has_padding && symbol == ' '
        };
        let is_blank = first >= block.end;
        if !symbols.is_empty() && (is_blank || !symbols.chars().all(is_formatting)) {
            return None;
        }
        let previous = index.checked_sub(1).and_then(|index| blocks.get(index));
        Some(previous.map_or(block.start, |previous| previous.source.end)..block.start)
    }

    fn range_at(&self, range: &Range<usize>) -> Range<usize> {
        self.index_at(range.start)..self.index_at(range.end)
    }

    fn get(&self, letters: &Range<usize>) -> &[Letter] {
        self.letters.get(letters.clone()).unwrap_or(&[])
    }

    /// The source without its letters, and without anything a formatting command may write.
    fn other_symbols(&self) -> String {
        let mut start = 0;
        let mut symbols = String::new();
        let ends = self.letters.iter().map(|letter| letter.source.clone());
        for source in ends.chain(std::iter::once(self.text.len()..self.text.len())) {
            let gap = self.text.get(start..source.start).unwrap_or("");
            symbols.extend(gap.chars().filter(|character| {
                !matches!(character, '*' | '_' | '~' | '`' | '\\') && !character.is_whitespace()
            }));
            start = source.end;
        }
        symbols
    }
}

fn holds_formatting(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Paragraph
            | BlockKind::Heading(_)
            | BlockKind::TableCell { .. }
            | BlockKind::Blank
    )
}

fn is_inside_line_break(text: &str, offset: usize) -> bool {
    text.split_at_checked(offset)
        .is_some_and(|(before, after)| before.ends_with('\r') && after.starts_with('\n'))
}

fn shown_text(letters: &[Letter]) -> String {
    letters.iter().map(|letter| letter.shown.as_str()).collect()
}

fn describe(letters: &[Letter]) -> String {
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

impl Checker {
    /// Call this when something other than a command moves the cursor.
    pub fn forget_formats(&mut self) {
        self.next = NextFormats::LikeTextAround;
    }

    pub fn run(
        &mut self,
        command: &Command,
        document: &mut Document,
        viewpoint: &mut Viewpoint,
    ) -> Result<Outcome> {
        let before = document.clone();
        let view_before = viewpoint.clone();
        let outcome = command.run(document, viewpoint)?;
        let step = Step {
            before: &before,
            after: document,
            from: view_before.selection(),
            to: viewpoint.selection(),
            mode: view_before.mode(),
        };
        match command {
            Command::Undo | Command::Redo if step.changed_nothing() => {}
            Command::Undo | Command::Redo => self.forget_formats(),
            Command::View(_) => {}
            Command::Format(format) if step.from.is_cursor() => {
                ensure!(step.changed_nothing(), "it changed the draft");
                self.toggle_typing_format(*format, &step, outcome)?;
            }
            Command::Format(format) => self.check_format(*format, &step, outcome)?,
            Command::Type(_) | Command::NewLine | Command::Backspace | Command::Delete => {
                self.check_edit(command, &step)?;
            }
        }
        ensure!(
            viewpoint.mode() == step.mode || matches!(command, Command::View(_)),
            "it changed the view mode"
        );
        Ok(outcome)
    }

    fn toggle_typing_format(
        &mut self,
        format: Format,
        step: &Step<'_>,
        outcome: Outcome,
    ) -> Result<()> {
        if outcome == Outcome::CannotFormat {
            return Ok(());
        }
        let screen = Screen::new(step.before, step.from.head.section)?;
        let offset = step.from.head.offset;
        let around = formats_at(&screen, offset, step.mode)?;
        self.next = match self.next.or_around(&screen, offset, step.mode)? {
            NextFormats::These(formats) if formats.contains(format) => {
                NextFormats::These(formats.without(format))
            }
            NextFormats::These(formats) => NextFormats::These(formats.with(format)),
            unknown => unknown,
        };
        self.next = self.next.unless(around);
        Ok(())
    }

    fn check_format(&mut self, format: Format, step: &Step<'_>, outcome: Outcome) -> Result<()> {
        self.tally.format_commands = self.tally.format_commands.saturating_add(1);
        let sections = (step.from.start().section..=step.from.end().section)
            .map(|section| {
                let before = Screen::new(step.before, section)?;
                let selected = before.range_at(&step.selected(section)?);
                Ok((before, Screen::new(step.after, section)?, selected))
            })
            .collect::<Result<Vec<_>>>()?;
        let counted: Vec<&Letter> = sections
            .iter()
            .flat_map(|(before, _, selected)| before.get(selected))
            .filter(|letter| letter.can_have(format) && !letter.is_space())
            .collect();
        if outcome == Outcome::CannotFormat {
            ensure!(step.changed_nothing(), "it said no but changed the draft");
            if !counted.is_empty() {
                self.tally.refused = self.tally.refused.saturating_add(1);
            }
            return Ok(());
        }
        ensure!(!counted.is_empty(), "there was nothing to format");
        self.forget_formats();
        let is_on = counted
            .iter()
            .any(|letter| !letter.formats.contains(format));
        for section in 0..step.before.section_count() {
            let is_selected =
                (step.from.start().section..=step.from.end().section).contains(&section);
            ensure!(
                is_selected || step.before.file_text(section) == step.after.file_text(section),
                "it changed section {section}, which isn't selected"
            );
        }
        for (before, after, selected) in &sections {
            let intended: Vec<Letter> = before
                .letters
                .iter()
                .enumerate()
                .map(|(index, letter)| {
                    let mut letter = letter.clone();
                    if selected.contains(&index) && letter.can_have(format) {
                        letter.formats = if is_on {
                            letter.formats.with(format)
                        } else {
                            letter.formats.without(format)
                        };
                    }
                    letter
                })
                .collect();
            let same_source = |(old, new): (&Letter, &Letter)| {
                format == Format::Code
                    || before.text.get(old.source.clone()) == after.text.get(new.source.clone())
            };
            ensure!(
                is_same(&intended, &after.letters, Strictness::Exact)
                    && before.blocks == after.blocks
                    && intended.iter().zip(&after.letters).all(same_source)
                    && before.other_symbols() == after.other_symbols(),
                "the screen should show\n\n{}\n\nbut it shows\n\n{}\n\nfrom {:?}",
                describe(&intended),
                describe(&after.letters),
                after.text
            );
        }
        let words = |document: &Document, selection: Selection| -> Result<Vec<String>> {
            let mut words = Vec::new();
            for section in selection.start().section..=selection.end().section {
                let screen = Screen::new(document, section)?;
                let selected = selected_part(document, selection, section)?;
                let letters = screen.get(&screen.range_at(&selected)).iter();
                words.extend(
                    letters
                        .filter(|letter| !letter.is_space())
                        .map(|letter| letter.shown.clone()),
                );
            }
            Ok(words)
        };
        ensure!(
            words(step.before, step.from)? == words(step.after, step.to)?
                && (step.from.anchor < step.from.head) == (step.to.anchor < step.to.head),
            "it selects something else"
        );
        Ok(())
    }

    fn check_edit(&mut self, command: &Command, step: &Step<'_>) -> Result<()> {
        let is_backspace = *command == Command::Backspace;
        let key = match command {
            Command::Type(text) if !matches!(text.as_str(), "\n" | "\r" | "\r\n") => text.clone(),
            Command::Type(_) | Command::NewLine => {
                step.before.line_ending(step.from.start())?.into()
            }
            _ => String::new(),
        };
        let start = step.from.start();
        for section in start.section..=step.from.end().section {
            let before = Screen::new(step.before, section)?;
            let after = Screen::new(step.after, section)?;
            let mut removed = step.selected(section)?;
            if step.from.is_cursor() && key.is_empty() {
                let beside = character_beside(&before, start.offset, is_backspace, step)?;
                let Some(beside) = beside else {
                    let plain = without_character_beside(&before.text, start.offset, is_backspace)
                        .context("the cursor is inside a character")?;
                    ensure!(
                        after.text == plain,
                        "it should give {plain:?} but it gives {:?}",
                        after.text
                    );
                    let is_changed = |character: char| {
                        let count = |text: &str| text.matches(character).count();
                        count(&before.text) != count(&after.text)
                    };
                    if before
                        .text
                        .chars()
                        .any(|character| !character.is_whitespace() && is_changed(character))
                    {
                        self.next = NextFormats::LikeTextAround;
                    }
                    continue;
                };
                removed = beside;
            }
            let is_first_section = section == start.section;
            let typed = if is_first_section { key.as_str() } else { "" };
            self.check_replacement(&before, &after, removed, typed, step, is_first_section)?;
        }
        if matches!(command, Command::Type(_))
            && step.from.is_cursor()
            && let Some((typed, _)) = state_before_substitution(step.after)?
        {
            self.tally.substitutions = self.tally.substitutions.saturating_add(1);
            check_substitution(&typed, step)?;
            let after = Screen::new(step.after, start.section)?;
            self.next = formats_at(&after, step.to.head.offset, ViewMode::Faded)?;
        }
        let after = Screen::new(step.after, start.section)?;
        let around = formats_at(&after, step.to.head.offset, step.mode)?;
        self.next = self.next.unless(around);
        Ok(())
    }

    fn check_replacement(
        &mut self,
        before: &Screen,
        after: &Screen,
        removed: Range<usize>,
        typed: &str,
        step: &Step<'_>,
        is_first_section: bool,
    ) -> Result<()> {
        self.tally.edits = self.tally.edits.saturating_add(1);
        ensure!(step.to.is_cursor(), "it leaves something selected");
        let letters = before.range_at(&removed);
        let is_blank = typed.chars().all(char::is_whitespace);
        let is_line_break = matches!(typed, "\n" | "\r\n");

        let replace = |place: usize| -> String {
            let start_of = |letter: &Letter| {
                let start = letter.source.start;
                start.saturating_sub(usize::from(before.is_after_escape(start)))
            };
            let removed = before.get(&letters);
            let place = removed.first().map_or(place, start_of);
            let mut text = before.text.get(..place).unwrap_or("").to_string();
            text.push_str(typed);
            let mut end = place;
            for letter in removed {
                text.push_str(before.text.get(end..start_of(letter)).unwrap_or(""));
                end = letter.source.end;
            }
            text.push_str(before.text.get(end..).unwrap_or(""));
            text
        };
        let mut removed = removed;
        if step.mode == ViewMode::Hidden && removed.is_empty() && before.is_plain(&removed) {
            // Typing goes in the code, not in the symbols around it.
            let place = before.view.screen_position(removed.start);
            let offset = before.view.source_offset(place);
            let offset = offset.context("the cursor is nowhere")?;
            let is_after_indent = before
                .text
                .get(offset..step.to.head.offset.saturating_sub(typed.len()))
                .is_some_and(|skipped| {
                    skipped
                        .chars()
                        .all(|skipped| matches!(skipped, ' ' | '\t' | '>'))
                });
            if !before.is_in_table_rule(removed.start) {
                let offset = if is_after_indent {
                    step.to.head.offset.saturating_sub(typed.len())
                } else {
                    offset
                };
                let is_same_place = before.view.screen_position(offset) == place;
                ensure!(is_same_place, "it typed in another place");
                removed = offset..offset;
            }
        }
        let plain = [
            before.text.get(..removed.start).unwrap_or(""),
            typed,
            before.text.get(removed.end..).unwrap_or(""),
        ]
        .concat();
        let is_plain = before.is_plain(&removed);
        if step.mode == ViewMode::Hidden && !is_plain {
            // A Windows line ending is one character on screen.
            for end in [&mut removed.start, &mut removed.end] {
                if is_inside_line_break(&before.text, *end) {
                    *end = end.saturating_add(1);
                }
            }
        }
        let letters = before.range_at(&removed);
        let is_literal = is_plain
            || step.mode == ViewMode::Faded
                && (typed.is_empty()
                    || !removed.is_empty()
                    || is_line_break
                    || !is_blank && self.next == NextFormats::LikeTextAround
                    || self.next == NextFormats::Unknown && after.text == plain);
        let replaced = before
            .get(&letters)
            .iter()
            .find(|letter| !letter.is_space());
        let next = match replaced {
            Some(letter) => NextFormats::These(letter.formats),
            None => self.next.or_around(before, removed.start, step.mode)?,
        };
        if step.mode == ViewMode::Hidden && is_first_section {
            self.next = next;
        }
        if is_literal {
            ensure!(
                after.text == plain,
                "it should give {plain:?} but it gives {:?}",
                after.text
            );
            if is_first_section {
                let cursor = removed.start.saturating_add(typed.len());
                ensure!(
                    step.to.head.offset == cursor,
                    "the cursor should be at {cursor}, but it's at {}",
                    step.to.head.offset
                );
            }
            let removed = before.text.get(removed).unwrap_or("");
            let keeps_formats =
                removed.is_empty() || typed.is_empty() && removed.chars().all(char::is_whitespace);
            if step.mode == ViewMode::Faded && is_first_section && !keeps_formats {
                self.next = NextFormats::LikeTextAround;
            }
            return Ok(());
        }

        // Part of an image or a footnote's label can't go without the rest.
        let whole = before.get(&letters);
        let whole = whole.first().zip(whole.last()).map_or_else(
            || removed.clone(),
            |(first, last)| removed.start.min(first.source.start)..removed.end.max(last.source.end),
        );
        // A paragraph that joins the one before it loses its own symbols, such as a list marker.
        let through_end = removed.start..removed.end.saturating_add(1);
        let joined = before.blocks_in(&through_end).skip(1).last();
        let start_of_joined = joined.map_or(whole.end, |block| {
            let letter = before.letters.get(before.index_at(block.source.start));
            letter.map_or(block.source.end, |letter| {
                letter.source.start.min(block.source.end)
            })
        });
        let whole = whole.start..whole.end.max(start_of_joined);
        let plain_whole = [
            before.text.get(..whole.start).unwrap_or(""),
            typed,
            before.text.get(whole.end..).unwrap_or(""),
        ]
        .concat();
        if is_first_section && !typed.is_empty() {
            self.next = next;
        }
        let formats = next.known();

        let place = before.view.screen_position(removed.start);
        // Typing at either end of a link goes outside it.
        let letter_at = |index: Option<usize>| before.letters.get(index?);
        let after_place = letter_at(Some(letters.start));
        let link = after_place.and_then(|after| {
            let is_inside = letter_at(letters.start.checked_sub(1)).is_some_and(|before| {
                (before.block, before.link_index) == (after.block, after.link_index)
            });
            after
                .link
                .clone()
                .filter(|_| is_inside || !letters.is_empty() && after.block == place.block)
        });
        let intended: Vec<Letter> = before
            .letters
            .iter()
            .take(letters.start)
            .cloned()
            .chain(
                typed
                    .graphemes(true)
                    .filter(|_| !is_line_break)
                    .flat_map(|grapheme| {
                        grapheme.chars().map(|character| Letter {
                            shown: character.into(),
                            formats: formats.unwrap_or_default(),
                            kind: LetterKind::Text,
                            link: link.clone(),
                            link_index: None,
                            block: place.block,
                            source: 0..0,
                        })
                    }),
            )
            .chain(before.letters.iter().skip(letters.end).cloned())
            .collect();
        let new_letters = letters.start
            ..letters.start
                + if is_line_break {
                    0
                } else {
                    typed.chars().count()
                };
        let has_letters = |screen: &Screen, strictness, any_formats: bool| {
            // Joining a paragraph turns the line break before it into a letter.
            let is_shown = |letter: &&Letter| !letter.is_space();
            let first = before.get(&(0..letters.start)).iter().filter(is_shown);
            let first = first.count();
            let typed = typed.chars().filter(|typed| !typed.is_whitespace());
            let new_letters = first..first.saturating_add(typed.count());
            let shown: Vec<Letter> = screen
                .letters
                .iter()
                .filter(is_shown)
                .enumerate()
                .map(|(index, letter)| {
                    let mut letter = letter.clone();
                    if new_letters.contains(&index) {
                        if any_formats {
                            letter.formats = formats.unwrap_or_default();
                        }
                        // The writer sees the link's symbols, so the source says which side.
                        if step.mode == ViewMode::Faded {
                            letter.link.clone_from(&link);
                        }
                    }
                    letter
                })
                .collect();
            is_same(&intended, &shown, strictness)
        };
        let is_right =
            |screen: &Screen, strictness| has_letters(screen, strictness, formats.is_none());

        let places: Vec<usize> = if !letters.is_empty() || step.mode == ViewMode::Faded {
            vec![
                before
                    .get(&letters)
                    .first()
                    .map_or(removed.start, |letter| letter.source.start),
            ]
        } else {
            (0..=before.text.len())
                .filter(|offset| {
                    before.text.is_char_boundary(*offset)
                        && !is_inside_line_break(&before.text, *offset)
                        && !before.is_after_escape(*offset)
                        && before.view.screen_position(*offset) == place
                })
                .collect()
        };
        let join = |place: &usize| -> String {
            let rest = before.text.get(whole.end.max(*place)..);
            let start = before.text.get(..*place);
            [start.unwrap_or(""), typed, rest.unwrap_or("")].concat()
        };
        let joined: Vec<String> = places.iter().map(join).collect();
        let smallest: Vec<String> = places.into_iter().map(replace).collect();
        let check_cursor = |after: &Screen| {
            if step.mode == ViewMode::Faded {
                let written = after.text.get(..step.to.head.offset).unwrap_or("");
                let last = typed.chars().next_back();
                ensure!(
                    !is_first_section || last.is_none_or(|last| written.ends_with(last)),
                    "the cursor should be after {typed:?}"
                );
                return Ok(());
            }
            let index = after.index_at(step.to.head.offset);
            let shown = |letters: &[Letter]| -> usize {
                letters.iter().filter(|letter| !letter.is_space()).count()
            };
            let before_cursor = shown(after.get(&(0..index)));
            let expected = shown(intended.get(..new_letters.end).unwrap_or(&[]));
            ensure!(
                !is_first_section || before_cursor == expected,
                "the cursor should be after {expected} letters, but it's after {before_cursor}, at {} \
                 in {:?}",
                step.to.head.offset,
                after.text
            );
            Ok(())
        };
        let is_blank_block = |letters: &[Letter]| {
            let mut letters = letters.iter().filter(|letter| letter.block == place.block);
            letters.all(Letter::is_space)
        };
        let keeps_blocks = !is_line_break
            && !before
                .text
                .get(removed.clone())
                .is_some_and(|removed| removed.contains(['\n', '\r']))
            && !is_blank_block(&before.letters)
            && !is_blank_block(&intended);
        let mut works = Vec::new();
        for text in &smallest {
            let screen = Screen::of_text(text)?;
            if keeps_blocks
                && screen.hard_line_breaks() == before.hard_line_breaks()
                && shown_text(&screen.letters) == shown_text(&intended)
                && is_right(&screen, Strictness::Exact)
                && screen.blocks == before.blocks
            {
                works.push(text);
            }
        }
        let is_syntax = typed == " " || typed.contains(|typed: char| typed.is_ascii_punctuation());
        if !works.is_empty() && !(is_syntax && smallest.contains(&after.text)) {
            ensure!(
                works.contains(&&after.text)
                    || next == NextFormats::Unknown && is_right(after, Strictness::Words),
                "it should only change the letters, which gives {works:?}, but it gives {:?}",
                after.text
            );
            check_cursor(after)?;
            return Ok(());
        }
        if is_right(after, Strictness::Words) && (!keeps_blocks || after.blocks == before.blocks) {
            check_cursor(after)?;
            ensure!(
                !keeps_blocks
                    || !letters.is_empty()
                    || before.other_symbols() == after.other_symbols(),
                "it changed symbols that aren't formatting: {:?}",
                after.text
            );
            self.tally.adjusted = self.tally.adjusted.saturating_add(1);
            return Ok(());
        }
        if has_letters(after, Strictness::Exact, true)
            && (!keeps_blocks || after.blocks == before.blocks)
        {
            check_cursor(after)?;
            self.tally.unformatted = self.tally.unformatted.saturating_add(1);
            return Ok(());
        }
        ensure!(
            smallest.contains(&after.text)
                || joined.contains(&after.text)
                || after.text == plain
                || after.text == plain_whole,
            "it should show\n\n{}\n\nor give one of {smallest:?}, but it shows\n\n{}\n\nfrom {:?}",
            describe(&intended),
            describe(&after.letters),
            after.text
        );
        self.tally.reinterpreted = self.tally.reinterpreted.saturating_add(1);
        Ok(())
    }
}

/// The document as undo leaves it, if the last change turned typed symbols into formatting.
pub fn state_before_substitution(document: &Document) -> Result<Option<(Document, Selection)>> {
    let mut document = document.clone();
    let changes = document.undo()?;
    let Some(selection) = changes.last().map(|change| change.selection_after) else {
        return Ok(None);
    };
    let mut edits = changes.iter().flat_map(|change| &change.edits).peekable();
    let adds_escapes = edits.peek().is_some()
        && edits.all(|edit| edit.range.is_empty() && edit.text.chars().all(|added| added == '\\'));
    Ok(adds_escapes.then_some((document, selection)))
}

/// Checks that the state before formatting was finished shows the symbols as they were typed.
fn check_substitution(typed: &Document, step: &Step<'_>) -> Result<()> {
    let section = step.from.start().section;
    let typed = Screen::new(typed, section)?;
    let after = Screen::new(step.after, section)?;
    let (typed_text, after_text) = (shown_text(&typed.letters), shown_text(&after.letters));
    let mut typed_characters = typed_text.chars();
    ensure!(
        typed_text.len() > after_text.len()
            && after_text
                .chars()
                .all(|character| typed_characters.any(|typed| typed == character))
            && typed.blocks == after.blocks,
        "undoing the formatting should show the symbols, but it shows {typed_text:?}"
    );
    Ok(())
}

struct Step<'a> {
    before: &'a Document,
    after: &'a Document,
    from: Selection,
    to: Selection,
    mode: ViewMode,
}

impl Step<'_> {
    fn changed_nothing(&self) -> bool {
        self.from == self.to
            && (0..self.before.section_count())
                .all(|section| self.before.file_text(section) == self.after.file_text(section))
    }

    fn selected(&self, section: usize) -> Result<Range<usize>> {
        selected_part(self.before, self.from, section)
    }
}

fn selected_part(
    document: &Document,
    selection: Selection,
    section: usize,
) -> Result<Range<usize>> {
    let (start, end) = (selection.start(), selection.end());
    let from = if section == start.section {
        start.offset
    } else {
        0
    };
    let to = if section == end.section {
        end.offset
    } else {
        let text = document.section_text(section);
        text.context("the section is gone")?.len()
    };
    Ok(from..to)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strictness {
    /// Everything but spaces has the right formatting.
    Exact,
    /// Punctuation can also lose formatting that markdown can't give it.
    Words,
}

fn is_same(intended: &[Letter], actual: &[Letter], strictness: Strictness) -> bool {
    let intended: Vec<&Letter> = intended
        .iter()
        .filter(|letter| !letter.is_space())
        .collect();
    let actual: Vec<&Letter> = actual.iter().filter(|letter| !letter.is_space()).collect();
    intended.len() == actual.len()
        && intended.iter().zip(actual).all(|(intended, actual)| {
            let has_right_formats = intended.formats == actual.formats
                || strictness == Strictness::Words
                    && !intended.is_word()
                    && Format::ALL.iter().all(|format| {
                        intended.formats.contains(*format) || !actual.formats.contains(*format)
                    });
            intended.shown == actual.shown
                && intended.kind == actual.kind
                && has_right_formats
                && (intended.link == actual.link)
        })
}

fn formats_at(screen: &Screen, offset: usize, mode: ViewMode) -> Result<NextFormats> {
    if mode == ViewMode::Faded {
        let mut runs = screen.faded.blocks().iter().flat_map(|block| &block.runs);
        let is_inside_symbol = runs.any(|run| {
            run.kind == RunKind::Symbol && run.source.start < offset && offset < run.source.end
        });
        if is_inside_symbol {
            return Ok(NextFormats::Unknown);
        }
        // A letter can stop an underscore from working, and a full stop can stop a star.
        for typed in ["x", "."] {
            let text = [
                screen.text.get(..offset).unwrap_or(""),
                typed,
                screen.text.get(offset..).unwrap_or(""),
            ]
            .concat();
            let after = Screen::of_text(&text)?;
            let mut others = after.letters.clone();
            let mut at_place = others.extract_if(.., |letter| letter.source.start == offset);
            let formats = at_place.next().map(|letter| letter.formats);
            drop(at_place);
            if let Some(formats) = formats
                && is_same(&screen.letters, &others, Strictness::Exact)
            {
                return Ok(NextFormats::These(formats));
            }
        }
        return Ok(NextFormats::Unknown);
    }
    if screen.is_in_table_rule(offset) {
        return Ok(NextFormats::These(Formats::default()));
    }
    let place = screen.view.screen_position(offset);
    let index = screen.index_at(offset);
    let in_block = |letter: &&Letter| letter.block == place.block;
    let before = index
        .checked_sub(1)
        .and_then(|index| screen.letters.get(index))
        .filter(in_block);
    let after = screen.letters.get(index).filter(in_block);
    let Some(letter) = before.or(after) else {
        return Ok(NextFormats::These(Formats::default()));
    };
    let is_in_code = before.zip(after).is_some_and(|(before, after)| {
        after.formats.contains(Format::Code) && before.source.end == after.source.start
    });
    Ok(NextFormats::These(if is_in_code {
        letter.formats
    } else {
        letter.formats.without(Format::Code)
    }))
}

fn without_character_beside(text: &str, offset: usize, is_before: bool) -> Option<String> {
    let (before, after) = text.split_at_checked(offset)?;
    let shorter = if is_before {
        let character = before.graphemes(true).next_back().unwrap_or("");
        [before.strip_suffix(character)?, after]
    } else {
        let character = after.graphemes(true).next().unwrap_or("");
        [before, after.strip_prefix(character)?]
    };
    Some(shorter.concat())
}

/// What Backspace or Delete should remove with nothing selected, as a range of the source.
///
/// Returns `None` where the answer depends on the kind of block.
fn character_beside(
    screen: &Screen,
    offset: usize,
    is_before: bool,
    step: &Step<'_>,
) -> Result<Option<Range<usize>>> {
    if step.mode == ViewMode::Faded {
        let (before, after) = screen
            .text
            .split_at_checked(offset)
            .context("the cursor is inside a character")?;
        let length = |character: Option<&str>| character.map_or(0, str::len);
        return Ok(Some(if is_before {
            offset.saturating_sub(length(before.graphemes(true).next_back()))..offset
        } else {
            offset..offset.saturating_add(length(after.graphemes(true).next()))
        }));
    }
    if screen.is_in_table_rule(offset) {
        return Ok(None);
    }
    let place = screen.view.screen_position(offset);
    let block = screen
        .view
        .blocks()
        .get(place.block)
        .context("the cursor is in no block")?;
    let is_fixed = !holds_formatting(&block.kind);
    let (before, after) = block
        .text
        .split_at_checked(place.offset)
        .context("the cursor is inside a character")?;
    let character = if is_before {
        before.graphemes(true).next_back()
    } else {
        after.graphemes(true).next()
    };
    if is_fixed {
        return Ok(None);
    }
    let Some(character) = character else {
        let beside = screen.break_beside(&block.source, is_before);
        return Ok(beside.map(|beside| {
            if beside.is_empty() {
                offset..offset
            } else {
                beside
            }
        }));
    };
    let index = screen.index_at(offset);
    let mut left = character.len();
    let mut letters: Box<dyn Iterator<Item = &Letter>> = if is_before {
        Box::new(screen.letters.iter().take(index).rev())
    } else {
        Box::new(screen.letters.iter().skip(index))
    };
    let mut range = offset..offset;
    let mut is_first = true;
    while left > 0 {
        let letter = letters.next().context("the character isn't on screen")?;
        left = left.saturating_sub(letter.shown.len());
        range = if is_first {
            letter.source.clone()
        } else {
            range.start.min(letter.source.start)..range.end.max(letter.source.end)
        };
        is_first = false;
    }
    Ok(Some(range))
}
