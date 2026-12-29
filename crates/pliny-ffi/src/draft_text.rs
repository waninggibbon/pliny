use std::{
    ops::Range,
    sync::{Mutex, MutexGuard, PoisonError},
};

use pliny_doc::{
    self as doc, BlockFormat, Change, Document, Edit, Origin, Position, Selection, View, Viewpoint,
};

use crate::{
    joined::{Joined, LINE_BREAK, common_ends},
    types::{
        Command, DraftError, FormatState, Outcome, Page, TextRange, TextSelection, Update, ViewMode,
    },
};

/// The one section that this shows.
const SECTION: usize = 0;

/// A draft, and where the writer is in it.
///
/// Positions are UTF-16 offsets in the page's text, which is only what shows in the current mode.
/// Several places in the source can look like one on the page, so this keeps the real selection.
#[derive(uniffi::Object)]
pub struct DraftText(Mutex<State>);

struct State {
    document: Document,
    viewpoint: Viewpoint,
    joined: Joined,
    /// Where the ends of `selected` show.
    shown: Shown,
    /// The viewpoint's selection when `shown` was worked out.
    selected: Selection,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown {
    anchor: usize,
    head: usize,
}

// Every method returns a `Result`, also if it can't fail. Without one, the generated Swift would end
// the app at a panic instead of throwing.
#[uniffi::export]
impl DraftText {
    /// Takes the exact text of a file, with the cursor at its start.
    #[uniffi::constructor]
    pub fn new(file_text: &str, mode: ViewMode) -> Result<Self, DraftError> {
        let document = Document::new([file_text]);
        let start = Selection::cursor(position(0));
        let viewpoint = Viewpoint::new(&document, start, mode.into());
        let joined = Joined::new(view(&document, &viewpoint)?);
        let mut state = State {
            document,
            viewpoint,
            joined,
            shown: Shown { anchor: 0, head: 0 },
            selected: start,
        };
        state.show_selection();
        Ok(Self(Mutex::new(state)))
    }

    /// Copies the whole text, so call it once and then follow the updates.
    pub fn page(&self) -> Result<Page, DraftError> {
        Ok(self.state().page())
    }

    pub fn set_mode(&self, mode: ViewMode) -> Result<Page, DraftError> {
        let mut state = self.state();
        let state = &mut *state;
        let command = doc::Command::View(mode.into());
        let doc::Outcome::Done = command.run(&mut state.document, &mut state.viewpoint)? else {
            return Ok(state.page());
        };
        state.joined = Joined::new(view(&state.document, &state.viewpoint)?);
        state.show_selection();
        Ok(state.page())
    }

    pub fn run(&self, command: Command) -> Result<Update, DraftError> {
        let mut state = self.state();
        let state = &mut *state;
        let command = state.command(command)?;
        let outcome = command.run(&mut state.document, &mut state.viewpoint)?;
        state.update(outcome.into())
    }

    /// Puts an automatic correction, such as a curly quote or a fixed typo, in place of a range. It
    /// has an undo step of its own, and the selection stays with the text around it.
    ///
    /// The outcome is `CannotCorrect` where `allows_correction` says no, if anything else on the
    /// page would change, or while the cursor is on an empty line after a line break.
    pub fn correct(&self, range: TextRange, text: &str) -> Result<Update, DraftError> {
        let mut state = self.state();
        let range = state.range(range)?;
        let outcome = state.correct(&range, text)?;
        state.update(outcome)
    }

    /// Whether an automatic correction can change a range, or put something in at an empty one. It
    /// can't in frontmatter, code, raw source, addresses or symbols, or in more than one block.
    pub fn allows_correction(&self, range: TextRange) -> Result<bool, DraftError> {
        let state = self.state();
        state.joined.is_prose(&state.range(range)?)
    }

    /// Moves the selection and returns what's selected now. That can be more, because with one end in
    /// a code block or table it takes in all of it. An end inside an emoji or a footnote's label
    /// moves to the edge.
    ///
    /// Selecting what is selected already changes nothing. Any other move ends the run of typing.
    pub fn select(&self, selection: TextSelection) -> Result<TextSelection, DraftError> {
        let mut state = self.state();
        let shown = Shown {
            anchor: selection.anchor.try_into()?,
            head: selection.head.try_into()?,
        };
        // What's selected can be only hidden symbols, which looks like a cursor.
        let is_real = shown.anchor != shown.head || state.viewpoint.selection().is_cursor();
        if shown == state.shown && is_real {
            return Ok(shown.into());
        }
        let selection = Selection {
            anchor: state.position(shown.anchor)?,
            head: state.position(shown.head)?,
        };
        Ok(state.select(selection, shown))
    }

    /// Selects the whole source. Selecting the whole page leaves out hidden symbols at its edges,
    /// so deleting that would keep the marker of a heading or list item at the start.
    pub fn select_all(&self) -> Result<TextSelection, DraftError> {
        let mut state = self.state();
        let selection = Selection {
            anchor: position(0),
            head: position(state.source()?.len()),
        };
        let shown = Shown {
            anchor: 0,
            head: state.joined.length(),
        };
        Ok(state.select(selection, shown))
    }

    /// Makes the next key press start a new undo step. Call it when the writer pauses, or clicks
    /// where the cursor is already.
    pub fn end_run(&self) -> Result<(), DraftError> {
        self.state().document.end_run();
        Ok(())
    }

    /// The selection as markdown for the clipboard, or nothing if there's none.
    pub fn copy_markdown(&self) -> Result<Option<String>, DraftError> {
        let state = self.state();
        let copied = state.viewpoint.copy(&state.document)?;
        Ok(copied.filter(|copied| !copied.is_empty()))
    }

    /// The text that shows in a range, with a line feed for every line break.
    pub fn plain_text(&self, range: TextRange) -> Result<String, DraftError> {
        let state = self.state();
        state.joined.plain_text(&state.range(range)?)
    }

    /// Reads the whole draft, which takes a while in a long one.
    pub fn format_state(&self) -> Result<FormatState, DraftError> {
        let state = self.state();
        Ok(state.viewpoint.format_state(&state.document)?.into())
    }

    /// The exact text to save.
    pub fn file_text(&self) -> Result<String, DraftError> {
        let text = self.state().document.file_text(SECTION);
        text.ok_or(DraftError::NoSuchPosition)
    }

    pub fn can_undo(&self) -> Result<bool, DraftError> {
        Ok(self.state().document.can_undo())
    }

    pub fn can_redo(&self) -> Result<bool, DraftError> {
        Ok(self.state().document.can_redo())
    }
}

impl DraftText {
    /// After a panic in an earlier call, the page can be behind the document. The next update catches
    /// up, because it compares the two.
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn page(&self) -> Page {
        Page {
            text: self.joined.text(),
            blocks: self.joined.styled_blocks(),
            selection: self.shown.into(),
        }
    }

    /// Follows a change to the document or the viewpoint.
    fn update(&mut self, outcome: Outcome) -> Result<Update, DraftError> {
        let view = view(&self.document, &self.viewpoint)?;
        let (joined, change) = self.joined.after(view);
        self.joined = joined;
        let (text, blocks) = change.unzip();
        let text = text.flatten();
        let (selected, shown) = (self.selected, self.shown);
        let selection = self.viewpoint.selection();
        let start = match &text {
            Some(change) => change.range.location.try_into()?,
            None => usize::MAX,
        };
        let seen = |before, now, place| (before == now && place <= start).then_some(place);
        self.show_selection_at(
            seen(selected.anchor, selection.anchor, shown.anchor),
            seen(selected.head, selection.head, shown.head),
        );
        Ok(Update {
            outcome,
            text,
            blocks,
            selection: self.shown.into(),
        })
    }

    fn show_selection(&mut self) {
        self.show_selection_at(None, None);
    }

    /// The end of one table cell and the start of the next can be one place in the source. Each end
    /// of the selection stays on the side where the writer has seen it.
    fn show_selection_at(&mut self, anchor: Option<usize>, head: Option<usize>) {
        let selection = self.viewpoint.selection();
        let place = |end: Position, seen: Option<usize>| {
            let seen = seen.filter(|seen| self.joined.starts_block_at(*seen, end.offset));
            seen.unwrap_or_else(|| self.joined.screen_offset(end.offset))
        };
        self.shown = Shown {
            anchor: place(selection.anchor, anchor),
            head: place(selection.head, head),
        };
        self.selected = selection;
    }

    /// `shown` is where the caller sees the selection.
    fn select(&mut self, selection: Selection, shown: Shown) -> TextSelection {
        self.viewpoint.select(&self.document, selection);
        self.document.end_run();
        self.show_selection_at(Some(shown.anchor), Some(shown.head));
        self.shown.into()
    }

    /// The place in the source of one on the page. Where an end of the selection shows, it's the
    /// real place of that end. One inside something that stands for other text is its end, or its
    /// start if the cursor is at the end already, so that it can move past it both ways.
    fn position(&self, offset: usize) -> Result<Position, DraftError> {
        let selection = self.viewpoint.selection();
        if offset == self.shown.head {
            Ok(selection.head)
        } else if offset == self.shown.anchor {
            Ok(selection.anchor)
        } else {
            let source = self.joined.source_offset(offset)?;
            let is_past = offset < self.shown.head && source == selection.head.offset;
            let start = self.joined.label_start(offset)?.filter(|_| is_past);
            Ok(position(start.unwrap_or(source)))
        }
    }

    fn range(&self, range: TextRange) -> Result<Range<usize>, DraftError> {
        let start = usize::try_from(range.location)?;
        let end = start.checked_add(range.length.try_into()?);
        let end = end.filter(|end| *end <= self.joined.length());
        Ok(start..end.ok_or(DraftError::NoSuchPosition)?)
    }

    fn source(&self) -> Result<String, DraftError> {
        source(&self.document)
    }

    fn command(&self, command: Command) -> Result<doc::Command, DraftError> {
        let start = self.viewpoint.selection().start();
        Ok(match command {
            Command::Type { text } if text.chars().eq([LINE_BREAK]) => doc::Command::LineBreak,
            Command::Type { text } => doc::Command::Type(self.with_line_breaks(&text, start)?),
            Command::Paste { text } => doc::Command::Paste(self.with_line_breaks(&text, start)?),
            Command::NewLine => doc::Command::NewLine,
            Command::LineBreak => doc::Command::LineBreak,
            Command::Backspace => doc::Command::Backspace,
            Command::Delete => doc::Command::Delete,
            Command::DeleteWordBefore => doc::Command::DeleteWordBefore,
            Command::DeleteWordAfter => doc::Command::DeleteWordAfter,
            Command::DeleteTo { offset } => {
                doc::Command::DeleteTo(self.position(offset.try_into()?)?.offset)
            }
            Command::Cut => doc::Command::Cut,
            Command::Indent => doc::Command::Indent,
            Command::Outdent => doc::Command::Outdent,
            Command::Undo => doc::Command::Undo,
            Command::Redo => doc::Command::Redo,
            Command::Format { format } => doc::Command::Format(format.into()),
            Command::Heading {
                level: level @ 1..=6,
            } => doc::Command::Block(BlockFormat::Heading(level)),
            Command::Heading { .. } => return Err(DraftError::NoSuchHeading),
            Command::BulletedList => doc::Command::Block(BlockFormat::BulletedList),
            Command::NumberedList => doc::Command::Block(BlockFormat::NumberedList),
            Command::Quote => doc::Command::Block(BlockFormat::Quote),
            Command::Paragraph => doc::Command::Block(BlockFormat::Paragraph),
        })
    }

    /// Text from the page has [`LINE_BREAK`] in it, which markdown doesn't read as a line break. This
    /// has the line ending for a place in the draft instead.
    fn with_line_breaks(&self, text: &str, place: Position) -> Result<String, DraftError> {
        Ok(text.replace(LINE_BREAK, self.document.line_ending(place)?))
    }

    /// Types the text over the range in a copy, which writes the markdown that it needs, and then
    /// makes the same edit here as a substitution.
    fn correct(&mut self, range: &Range<usize>, text: &str) -> Result<Outcome, DraftError> {
        // Selecting again after the change would make a blank line of the empty one.
        if self.viewpoint.is_on_line_of_paragraph() || !self.joined.is_prose(range)? {
            return Ok(Outcome::CannotCorrect);
        }
        let corrected = Selection {
            anchor: position(self.joined.source_offset(range.start)?),
            head: position(self.joined.source_offset(range.end)?),
        };
        // The last line break in the range is the one before its end.
        let text = self.with_line_breaks(text, corrected.head)?;
        let mut copy = self.document.without_history();
        let mut viewpoint = Viewpoint::new(&copy, corrected, self.viewpoint.mode());
        let typed = doc::Command::Type(text.clone());
        let doc::Outcome::Done = typed.run(&mut copy, &mut viewpoint)? else {
            return Ok(Outcome::CannotCorrect);
        };
        let joined = Joined::new(view(&copy, &viewpoint)?);
        let shown = match self.viewpoint.mode() {
            doc::ViewMode::Hidden => text.replace("\r\n", "\n"),
            doc::ViewMode::Faded => text,
        };
        if !self.joined.differs_only_in(range, &shown, &joined)? {
            return Ok(Outcome::CannotCorrect);
        }

        let (before, after) = (self.source()?, source(&copy)?);
        if before == after {
            return Ok(Outcome::Done);
        }
        let (above, below) = common_ends(&before, &after);
        let old_end = before.len() - below;
        let new_end = after.len() - below;
        let start = corrected.anchor;
        let moved = |place: Position| {
            let is_before = place < start || place == start && !range.is_empty();
            position(match place.offset.checked_sub(old_end) {
                Some(past) if !is_before => new_end + past,
                _ if place.offset <= above => place.offset,
                _ => new_end,
            })
        };
        let selection = self.viewpoint.selection();
        let selection_after = Selection {
            anchor: moved(selection.anchor),
            head: moved(selection.head),
        };
        let formats = self.viewpoint.format_state(&self.document)?.formats;
        self.document.apply(Change {
            edits: vec![Edit {
                section: SECTION,
                range: above..old_end,
                text: after.get(above..new_end).unwrap_or_default().into(),
            }],
            origin: Origin::Substitution,
            selection_before: selection,
            selection_after,
        })?;
        self.viewpoint.select(&self.document, selection_after);
        self.wait_with(formats)?;
        Ok(Outcome::Done)
    }

    /// Turns formats on or off for what's typed next, where the text around the cursor doesn't have
    /// them.
    fn wait_with(&mut self, formats: doc::Formats) -> Result<(), DraftError> {
        if !self.viewpoint.selection().is_cursor() {
            return Ok(());
        }
        let around = self.viewpoint.format_state(&self.document)?.formats;
        let differ = |format: &doc::Format| formats.contains(*format) != around.contains(*format);
        for format in doc::Format::ALL.into_iter().filter(differ) {
            let command = doc::Command::Format(format);
            let doc::Outcome::Done = command.run(&mut self.document, &mut self.viewpoint)? else {
                break;
            };
        }
        Ok(())
    }
}

impl From<Shown> for TextSelection {
    fn from(shown: Shown) -> Self {
        Self {
            anchor: shown.anchor.into(),
            head: shown.head.into(),
        }
    }
}

fn position(offset: usize) -> Position {
    Position {
        section: SECTION,
        offset,
    }
}

fn source(document: &Document) -> Result<String, DraftError> {
    let text = document.section_text(SECTION);
    text.ok_or(DraftError::NoSuchPosition)
}

fn view(document: &Document, viewpoint: &Viewpoint) -> Result<View, DraftError> {
    View::new(document, SECTION, viewpoint.mode()).ok_or(DraftError::NoSuchPosition)
}
