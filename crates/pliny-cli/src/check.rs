use std::{
    collections::BTreeSet,
    iter,
    mem::discriminant,
    ops::{Range, RangeInclusive},
};

use anyhow::{Context as _, Error, Result, anyhow, ensure};
use pliny_doc::{
    BlockKind, Command, ContainerKind, Document, Outcome, Position, Selection, View, ViewBlock,
    ViewMode, Viewpoint,
};
use unicode_segmentation::UnicodeSegmentation as _;

/// A draft at one moment.
pub struct Draft<'a> {
    pub document: &'a Document,
    pub selection: Selection,
}

/// Runs a command, and checks what it did.
pub fn run(
    command: &Command,
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<Outcome> {
    let (before, from) = (document.clone(), viewpoint.clone());
    let outcome = command.run(document, viewpoint)?;
    let before = Draft {
        document: &before,
        selection: from.selection(),
    };
    let after = Draft {
        document,
        selection: viewpoint.selection(),
    };
    check(command, from.mode(), outcome, &before, &after)?;
    Ok(outcome)
}

/// Looks for lost words, symbols that nobody typed, and blocks away from the edit that change their
/// kind or leave their list. What an edit should do exactly is up to the scripts, and so is what
/// undo and redo give back.
pub fn check(
    command: &Command,
    mode: ViewMode,
    outcome: Outcome,
    before: &Draft<'_>,
    after: &Draft<'_>,
) -> Result<()> {
    if outcome != Outcome::Done {
        ensure!(
            has_same_text(before.document, after.document) && before.selection == after.selection,
            "it said no, but it changed something"
        );
        return Ok(());
    }
    match command {
        Command::Undo | Command::Redo => return Ok(()),
        Command::View(_) => {
            ensure!(
                has_same_text(before.document, after.document),
                "it changed the text"
            );
            return Ok(());
        }
        Command::Format(_) => {
            for section in 0..before.document.section_count() {
                check_same_screen(&view(before, section)?, &view(after, section)?)?;
            }
            return Ok(());
        }
        Command::Type(_)
        | Command::NewLine
        | Command::LineBreak
        | Command::Backspace
        | Command::Delete => {}
    }
    if matches!(command, Command::Type(_))
        && !has_same_text(before.document, after.document)
        && let Some((typed, selection)) =
            state_before_substitution(before.document, after.document)?
    {
        let typed = Draft {
            document: &typed,
            selection,
        };
        check_edit(command, mode, before, &typed)?;
        return check_substitution(&typed, after);
    }
    if *command == Command::Backspace && takes_back_line(mode, before, after)? {
        return Ok(());
    }
    check_edit(command, mode, before, after)
}

/// Whether Backspace gives back what was there before a step that only added a line break, as it
/// does right after Enter. If that step went over a selection, only the selection is gone.
fn takes_back_line(mode: ViewMode, before: &Draft<'_>, after: &Draft<'_>) -> Result<bool> {
    let mut document = before.document.clone();
    let changes = document.undo()?;
    let Some(change) = changes.last() else {
        return Ok(false);
    };
    let earlier = Draft {
        document: &document,
        selection: change.selection_after,
    };
    if !earlier.selection.is_cursor() {
        return Ok(check_edit(&Command::Backspace, mode, &earlier, after).is_ok());
    }
    let count = |document: &Document, is_counted: fn(char) -> bool| {
        let texts = (0..document.section_count()).filter_map(|index| document.section_text(index));
        texts
            .map(|text| text.matches(is_counted).count())
            .sum::<usize>()
    };
    let is_line_break = |character| matches!(character, '\n' | '\r');
    Ok(has_same_text(&document, after.document)
        && count(before.document, is_line_break) > count(&document, is_line_break)
        && count(before.document, char::is_alphabetic) <= count(&document, char::is_alphabetic))
}

/// The document as undo leaves it, if the last key press also turned typed symbols into
/// formatting. That is an undo step of its own.
pub fn state_before_substitution(
    before: &Document,
    after: &Document,
) -> Result<Option<(Document, Selection)>> {
    let mut typed = after.clone();
    let changes = typed.undo()?;
    let [change] = changes.as_slice() else {
        return Ok(None);
    };
    Ok((!has_same_text(before, &typed)).then_some((typed, change.selection_after)))
}

/// Finishing some formatting hides symbols, or what's between them, but the source keeps it all.
fn check_substitution(typed: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    for section in 0..typed.document.section_count() {
        let words = |draft| Ok::<_, Error>(words(source_letters(&text(draft, section)?)));
        let (typed, after) = (words(typed)?, words(after)?);
        ensure!(
            shown(&typed) == shown(&after),
            "finishing the formatting changed the words from {:?} to {:?}",
            shown(&typed),
            shown(&after)
        );
    }
    Ok(())
}

fn has_same_text(first: &Document, second: &Document) -> bool {
    (0..first.section_count()).all(|section| first.file_text(section) == second.file_text(section))
}

fn text(draft: &Draft<'_>, section: usize) -> Result<String> {
    let text = draft.document.section_text(section);
    text.context("the section is gone")
}

/// What the writer sees in hidden mode.
fn view(draft: &Draft<'_>, section: usize) -> Result<View> {
    View::new(draft.document, section, ViewMode::Hidden).context("the section has no view")
}

fn check_same_screen(before: &View, after: &View) -> Result<()> {
    let looks = |view: &View| -> Vec<_> {
        let blocks = view.blocks().iter();
        let words = |block: &ViewBlock| block.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let looks = blocks.map(|block| (words(block), block.kind.clone(), nesting(block)));
        looks.collect()
    };
    let (before, after) = (looks(before), looks(after));
    ensure!(
        before == after,
        "formatting changed more than the formatting: {before:?} became {after:?}"
    );
    Ok(())
}

/// A character that isn't a space.
#[derive(Clone, Copy, Debug)]
struct Letter {
    character: char,
    /// Whether there's a space, a line break or the start of a block before it.
    is_apart: bool,
    /// Where it is in the section. The characters of a footnote's label are all in one place.
    source: usize,
}

/// Every character on screen in hidden mode.
fn screen_letters(view: &View) -> Vec<Letter> {
    let characters = view.blocks().iter().flat_map(|block| {
        let runs = block.runs.iter().flat_map(|run| {
            let shown = block.text.get(run.screen.clone()).unwrap_or("");
            let is_source = shown.len() == run.source.len();
            shown.char_indices().map(move |(offset, character)| {
                let offset = if is_source { offset } else { 0 };
                (run.source.start.saturating_add(offset), character)
            })
        });
        iter::once((block.source.start, '\n')).chain(runs)
    });
    letters(characters)
}

fn source_letters(text: &str) -> Vec<Letter> {
    letters(text.char_indices())
}

fn letters(characters: impl Iterator<Item = (usize, char)>) -> Vec<Letter> {
    let mut letters = Vec::new();
    let mut is_apart = true;
    for (source, character) in characters {
        if !character.is_whitespace() {
            letters.push(Letter {
                character,
                is_apart,
                source,
            });
        }
        is_apart = character.is_whitespace();
    }
    letters
}

/// Leaves out everything but letters and digits.
fn words(letters: Vec<Letter>) -> Vec<Letter> {
    let mut words = Vec::new();
    let mut is_apart = false;
    for letter in letters {
        is_apart |= letter.is_apart;
        if letter.character.is_alphanumeric() {
            words.push(Letter { is_apart, ..letter });
            is_apart = false;
        }
    }
    words
}

fn shown(letters: &[Letter]) -> String {
    letters.iter().map(|letter| letter.character).collect()
}

/// An edit in one section.
struct Edit<'a> {
    command: &'a Command,
    selected: Range<usize>,
    typed: &'a str,
    /// Where the cursor is afterwards.
    cursor: usize,
    before: String,
    after: String,
}

/// The letters that an edit leaves above and below it.
type Kept = (Vec<Letter>, Vec<Letter>);

fn check_edit(
    command: &Command,
    mode: ViewMode,
    before: &Draft<'_>,
    after: &Draft<'_>,
) -> Result<()> {
    let (start, end) = (before.selection.start(), before.selection.end());
    for section in 0..before.document.section_count() {
        let (old, new) = (text(before, section)?, text(after, section)?);
        if !(start.section..=end.section).contains(&section) {
            ensure!(old == new, "it changed a section that isn't selected");
            continue;
        }
        let offset = |position: Position, other: usize| {
            let is_here = position.section == section;
            if is_here { position.offset } else { other }
        };
        let edit = Edit {
            command,
            selected: offset(start, 0)..offset(end, old.len()),
            typed: match command {
                Command::Type(typed) if section == start.section => typed,
                _ => "",
            },
            cursor: offset(after.selection.head, 0),
            before: old,
            after: new,
        };
        match mode {
            ViewMode::Hidden => edit.check_hidden(&view(before, section)?, &view(after, section)?),
            ViewMode::Faded => edit.check_faded(),
        }?;
    }
    Ok(())
}

/// What an edit has to keep.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Compared {
    /// Every character that isn't a space.
    Characters,
    Words,
    /// The words, but there can be others between them.
    WordsAndMore,
}

impl Edit<'_> {
    /// The source is what's on screen, and what's typed there can turn any of it into something
    /// else, so only the words have to stay. Enter can add a list marker or take one away.
    fn check_faded(&self) -> Result<()> {
        let start = self.selected.start;
        let mut selected = self.selected.clone();
        let mut after = source_letters(&self.after);
        if !self.is_deletion() && self.typed.trim().is_empty() {
            let is_marker = |text: Option<&str>| {
                let is_word = |character: char| character.is_alphabetic() && character != 'x';
                text.is_some_and(|text| !text.contains(is_word))
            };
            let added = start..self.cursor;
            if is_marker(self.after.get(added.clone())) {
                after.retain(|letter| !added.contains(&letter.source));
            }
            if is_marker(self.before.get(self.cursor..start)) {
                selected.start = self.cursor;
            }
        }
        let beside = self.before.split_at_checked(start);
        let beside = beside.context("the cursor is inside a character")?;
        let before = source_letters(&self.before);
        let kept = self.kept(&before, &selected, beside);
        self.pairs(kept, after, Compared::Words)?;
        Ok(())
    }

    fn check_hidden(&self, before: &View, after: &View) -> Result<()> {
        let start = before.screen_position(self.selected.start);
        let mut end = before.screen_position(self.selected.end).block;
        let (_, first) = block_at(before, self.selected.start)?;
        let (_, cursor) = block_at(after, self.cursor)?;
        let beside = first.text.split_at_checked(start.offset);
        let beside = beside.context("the cursor is inside a character")?;
        let kept = self.kept(&screen_letters(before), &self.selected, beside);

        // What's left of raw source can turn into text, and so can whatever refers to a footnote or
        // a definition that goes. A tab before some text makes code of it.
        let is_raw =
            |block: &ViewBlock| matches!(block.kind, BlockKind::Source | BlockKind::Properties);
        let is_code = |block: &ViewBlock| matches!(block.kind, BlockKind::Code { .. });
        let is_text =
            |block: &ViewBlock| matches!(block.kind, BlockKind::Paragraph | BlockKind::Heading(_));
        let mut touched = before
            .blocks()
            .iter()
            .take(end.saturating_add(1))
            .skip(start.block);
        if touched.any(is_raw)
            || is_text(first) && (is_raw(cursor) || is_code(cursor))
            || footnotes(before) != footnotes(after)
        {
            let after = source_letters(&self.after);
            return self.pairs(kept, after, Compared::WordsAndMore).map(drop);
        }

        // At the edge of a block, a deletion with only a cursor can join it to the next one.
        let mut first = start.block;
        if self.selected.is_empty() {
            let has_text = |block: &ViewBlock| block.kind != BlockKind::Blank;
            if *self.command == Command::Backspace && beside.0.is_empty() {
                let mut above = before.blocks().iter().take(first);
                first = above.rposition(has_text).unwrap_or(first);
            } else if *self.command == Command::Delete && beside.1.is_empty() {
                let mut below = before.blocks().iter().skip(end.saturating_add(1));
                let next = below.position(has_text);
                end = next.map_or(end, |next| end.saturating_add(next).saturating_add(1));
            }
        }
        let place = Place {
            touched: first..=end,
            edited: before
                .blocks()
                .get(end)
                .context("the edit is in no block")?,
            is_joined: end > start.block,
            cursor: nesting(cursor),
        };
        let pairs = self.pairs(kept, screen_letters(after), Compared::Characters)?;
        self.check_blocks(&pairs, &place, before, after)
    }

    fn is_deletion(&self) -> bool {
        matches!(self.command, Command::Backspace | Command::Delete)
    }

    /// The letters above and below the edit that should stay. A deletion with only a cursor can take
    /// the character beside it or nothing, so then there are two answers. `beside` is the text on
    /// both sides of the cursor.
    fn kept(&self, letters: &[Letter], selected: &Range<usize>, beside: (&str, &str)) -> Vec<Kept> {
        let (above, rest): (Vec<Letter>, Vec<Letter>) = letters
            .iter()
            .partition(|letter| letter.source < selected.start);
        let below = rest
            .into_iter()
            .filter(|letter| letter.source >= selected.end);
        let below: Vec<Letter> = below.collect();
        if !self.is_deletion() || !selected.is_empty() {
            return vec![(above, below)];
        }
        let count = |character: Option<&str>| {
            let characters = character.unwrap_or("").chars();
            characters.filter(|it| !it.is_whitespace()).count()
        };
        let gone: Vec<usize> = if *self.command == Command::Backspace {
            let count = count(beside.0.graphemes(true).next_back());
            above.iter().rev().take(count).map(|it| it.source).collect()
        } else {
            let count = count(beside.1.graphemes(true).next());
            below.iter().take(count).map(|it| it.source).collect()
        };
        let without = |letters: &[Letter]| -> Vec<Letter> {
            let letters = letters.iter().filter(|it| !gone.contains(&it.source));
            letters.copied().collect()
        };
        let shorter = (without(&above), without(&below));
        vec![shorter, (above, below)]
    }

    /// Every letter that stays, before and after the edit. Returns an error if the text after isn't
    /// one of the possible ones, with what was typed in the middle.
    fn pairs(
        &self,
        kept: Vec<Kept>,
        after: Vec<Letter>,
        compared: Compared,
    ) -> Result<Vec<(Letter, Letter)>> {
        let part = |letters| match compared {
            Compared::Characters => letters,
            Compared::Words | Compared::WordsAndMore => words(letters),
        };
        let typed = part(source_letters(self.typed));
        let after = part(after);
        let mut result = Err(anyhow!("there is nothing to compare"));
        for (above, below) in kept {
            let (above, below) = (part(above), part(below));
            let below_start = above.len().saturating_add(typed.len());
            let edited = above.len()..=below_start;
            let is_typed = |index: usize| edited.contains(&index) && index != below_start;
            let wanted = [above, typed.clone(), below].concat();
            let letters_above = after.iter().filter(|letter| letter.source < self.cursor);
            let is_cursor_right =
                compared == Compared::WordsAndMore || letters_above.count() == below_start;
            result = match_letters(&wanted, &after, &edited, compared).and_then(|pairs| {
                ensure!(is_cursor_right, "the cursor isn't right after the edit");
                let pairs = pairs.into_iter().enumerate();
                let kept = pairs.filter(|(index, _)| !is_typed(*index));
                Ok(kept.map(|(_, pair)| pair).collect())
            });
            if result.is_ok() {
                break;
            }
        }
        result
    }

    /// Compares the kinds of the blocks that the edit doesn't touch, and what they're in.
    fn check_blocks(
        &self,
        pairs: &[(Letter, Letter)],
        place: &Place<'_>,
        before: &View,
        after: &View,
    ) -> Result<()> {
        // A scene break has no letters, and text right above one can make a heading's line of it.
        let is_scene_break = |block: &&ViewBlock| block.kind == BlockKind::SceneBreak;
        let blocks = before.blocks().iter().enumerate();
        let away = blocks.filter(|(index, _)| !place.touched.contains(index));
        let away = away.filter(|(_, block)| is_scene_break(block)).count();
        ensure!(
            away <= after.blocks().iter().filter(is_scene_break).count(),
            "a scene break away from the edit is gone"
        );
        let mut last = None;
        for (letter, letter_after) in pairs {
            let (index, block) = block_at(before, letter.source)?;
            let (index_after, block_after) = block_at(after, letter_after.source)?;
            let is_new = last.is_none_or(|(last, _, _)| last != index);
            let is_new_after = last.is_none_or(|(_, last, _)| last != index_after);
            // On an empty line, an edit can join the text above and below.
            let is_beside_edit = last.is_none_or(|(_, _, source)| source < self.selected.end)
                && letter.source >= self.selected.end;
            let is_blank = place.edited.kind == BlockKind::Blank;
            last = Some((index, index_after, letter.source));
            if place.touched.contains(&index) {
                continue;
            }
            ensure!(
                block.kind == block_after.kind && place.keeps(index, block, block_after),
                "a block away from the edit changed: {:?} in {:?} became {:?} in {:?}",
                block.kind,
                nesting(block),
                block_after.kind,
                nesting(block_after)
            );
            ensure!(
                is_new == is_new_after || is_beside_edit && is_blank,
                "a block away from the edit joined another or was split"
            );
        }
        Ok(())
    }
}

/// Where an edit is among the blocks.
struct Place<'a> {
    touched: RangeInclusive<usize>,
    /// The last block that the edit touches.
    edited: &'a ViewBlock,
    /// Whether the edit goes from one block into another.
    is_joined: bool,
    /// What the cursor is in afterwards.
    cursor: Vec<ContainerKind>,
}

impl Place<'_> {
    /// Whether a block that the edit doesn't touch stays in its lists and quotes. What's below the
    /// edit in the same item can move out of that with the text, but not out of anything else.
    fn keeps(&self, index: usize, block: &ViewBlock, after: &ViewBlock) -> bool {
        let both = block.containers.iter().zip(&self.edited.containers);
        let shared = both.take_while(|(first, second)| first == second);
        let shared = if index < *self.touched.start() {
            0
        } else {
            shared.count()
        };
        let (own, after) = (nesting(block), nesting(after));
        let (around, inside) = own.split_at_checked(shared).unwrap_or_default();
        let Some(around_after) = after.strip_suffix(inside) else {
            return false;
        };
        let levels = around_after.len();
        let is_within = |place: &[ContainerKind]| {
            let mut both = place.iter().zip(around_after);
            levels <= place.len()
                && both.all(|(first, second)| discriminant(first) == discriminant(second))
        };
        levels == shared && is_within(around)
            || (self.is_joined || levels == shared.min(self.cursor.len()))
                && is_within(&self.cursor)
    }
}

/// The block at a place in the source.
fn block_at(view: &View, offset: usize) -> Result<(usize, &ViewBlock)> {
    let index = view.screen_position(offset).block;
    let block = view.blocks().get(index);
    Ok((index, block.context("a place is in no block")?))
}

/// Finds the wanted letters in the text after an edit. Two words can't become one, or one two,
/// except at the letters in `edited`.
fn match_letters(
    wanted: &[Letter],
    after: &[Letter],
    edited: &RangeInclusive<usize>,
    compared: Compared,
) -> Result<Vec<(Letter, Letter)>> {
    let can_have_more = compared == Compared::WordsAndMore;
    let mut rest = after.iter();
    let find = |letter: &Letter| {
        // Markdown shows U+FFFD in place of U+0000.
        let character = |letter: &Letter| match letter.character {
            '\0' => '\u{fffd}',
            character => character,
        };
        let is_same = |next: &&Letter| character(next) == character(letter);
        let next = if can_have_more {
            rest.find(is_same)
        } else {
            rest.next().filter(is_same)
        };
        Some((*letter, *next?))
    };
    let pairs: Vec<_> = wanted.iter().map_while(find).collect();
    ensure!(
        pairs.len() == wanted.len() && (can_have_more || rest.next().is_none()),
        "the words are different: {:?} should stay, but it gives {:?}",
        shown(wanted),
        shown(after)
    );
    let mut numbered = pairs.iter().enumerate();
    let is_same = numbered.all(|(index, (before, after))| {
        before.is_apart == after.is_apart || can_have_more || edited.contains(&index)
    });
    ensure!(is_same, "words away from the edit were joined or split");
    Ok(pairs)
}

/// The quotes, list items and footnotes that a block is in. A list counts its items again after an
/// edit, so their numbers don't matter.
fn nesting(block: &ViewBlock) -> Vec<ContainerKind> {
    let containers = block.containers.iter();
    let kinds = containers.map(|container| match &container.kind {
        ContainerKind::Item { number, done } => ContainerKind::Item {
            number: number.map(|_| 0),
            done: *done,
        },
        kind => kind.clone(),
    });
    kinds.collect()
}

fn footnotes(view: &View) -> BTreeSet<&str> {
    let containers = view.blocks().iter().flat_map(|block| &block.containers);
    let labels = containers.filter_map(|container| match &container.kind {
        ContainerKind::Footnote { label } => Some(label.as_str()),
        _ => None,
    });
    labels.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{self, Action};

    /// Checks a script of one command as if the editor had given what the script says.
    fn check_script(script: &str, mode: ViewMode, outcome: Outcome) -> Result<()> {
        let script = script::parse(&format!("title\n\n{script}\n"))?.remove(0);
        let step = &script.steps[0];
        let Action::Run(command) = &step.action else {
            panic!("the script has to run a command");
        };
        let (before, from) = script.before.open()?;
        let (after, to) = step.after.open()?;
        let draft = |document, viewpoint: &Viewpoint| Draft {
            document,
            selection: viewpoint.selection(),
        };
        let (before, after) = (draft(&before, &from), draft(&after, &to));
        check(command, mode, outcome, &before, &after)
    }

    fn check_all(mode: ViewMode, scripts: &[&str], error: Option<&str>) {
        for script in scripts {
            let result = check_script(script, mode, Outcome::Done);
            let result = result.map_err(|error| error.to_string());
            match error {
                None => assert_eq!(result, Ok(()), "{script}"),
                Some(error) => {
                    let actual = result.expect_err(script);
                    assert!(actual.contains(error), "{script}\n{actual}");
                }
            }
        }
    }

    #[test]
    fn it_accepts_what_the_editor_should_do() {
        let scripts = [
            "**one⟦⟧** two\n> edit.type \"x\"\n**onex⟦⟧** two",
            "one ⟦⟧two\n> edit.type \"*\"\none \\*⟦⟧two",
            "one⟦⟧ two\n> edit.backspace\non⟦⟧ two",
            "one 👨⟨U+200D⟩👩⟨U+200D⟩👧⟦⟧\n> edit.backspace\none ⟦⟧",
            "one\n\n⟦⟧two\n> edit.backspace\none⟦⟧two",
            "o**n⟦e**\n\n- t⟧wo\n> edit.backspace\no**n**⟦⟧wo",
            "- one⟦⟧\n  - two\n> edit.new_line\n- one\n- ⟦⟧\n  - two",
            "- ⟦⟧one\n  - two\n> edit.backspace\n⟦⟧one\n\n- two",
            "1. one⟦⟧\n2. two\n> edit.new_line\n1. one\n2. ⟦⟧\n3. two",
            "⟦one⟧ two\n> format.bold\n**⟦one⟧** two",
        ];
        check_all(ViewMode::Hidden, &scripts, None);
        let scripts = [
            "- one⟦⟧\n> edit.new_line\n- one\n- ⟦⟧",
            "2. ⟦⟧\n> edit.new_line\n⟦⟧",
            "**one⟦⟧** two\n> edit.backspace\n**on⟦⟧** two",
        ];
        check_all(ViewMode::Faded, &scripts, None);
    }

    #[test]
    fn it_notices_lost_changed_and_moved_words() {
        let scripts = [
            "one⟦⟧\n\ntwo three\n> edit.type \"x\"\nonex⟦⟧\n\ntwo",
            "one⟦⟧\n\ntwo three\n> edit.type \"x\"\nonex⟦⟧\n\ntwo there",
            "one⟦⟧\n\ntwo three\n> edit.type \"x\"\nonex⟦⟧\n\nthree two",
            "one⟦⟧ two\n> edit.type \"x\"\none⟦⟧ two",
            "one two⟦⟧\n> edit.backspace\none ⟦⟧",
            "one ⟦two⟧ three\n> edit.delete\none ⟦⟧",
        ];
        check_all(ViewMode::Hidden, &scripts, Some("the words are different"));
        check_all(ViewMode::Faded, &scripts, Some("the words are different"));
    }

    #[test]
    fn it_notices_backspace_that_takes_a_whole_typed_word() -> Result<()> {
        let mut document = Document::new(["one "]);
        let end = Position {
            section: 0,
            offset: 4,
        };
        let selection = Selection::cursor(end);
        let mut viewpoint = Viewpoint::new(&document, selection, ViewMode::Hidden);
        let after = document.clone();
        for key in ["t", "w", "o"] {
            let outcome = Command::Type(key.into()).run(&mut document, &mut viewpoint)?;
            assert_eq!(outcome, Outcome::Done);
        }
        let before = Draft {
            document: &document,
            selection: viewpoint.selection(),
        };
        let after = Draft {
            document: &after,
            selection,
        };

        let result = check(
            &Command::Backspace,
            ViewMode::Hidden,
            Outcome::Done,
            &before,
            &after,
        );

        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn it_notices_a_cursor_in_the_wrong_place() {
        let scripts = [
            "one ⟦⟧two\n> edit.type \"x\"\none ⟦⟧xtwo",
            "one ⟦⟧two\n> edit.type \"x\"\none xt⟦⟧wo",
            "one ⟦two⟧ three\n> edit.type \"x\"\none ⟦⟧x three",
        ];
        check_all(ViewMode::Hidden, &scripts, Some("the cursor isn't"));
        check_all(ViewMode::Faded, &scripts, Some("the cursor isn't"));
    }

    #[test]
    fn it_notices_words_joined_or_split_away_from_the_edit() {
        let scripts = [
            "one⟦⟧\n\ntwo three\n> edit.type \"x\"\nonex⟦⟧\n\ntwothree",
            "one⟦⟧\n\ntwo three\n> edit.type \"x\"\nonex⟦⟧\n\ntwo th ree",
        ];
        check_all(ViewMode::Hidden, &scripts, Some("joined or split"));
        check_all(ViewMode::Faded, &scripts, Some("joined or split"));
    }

    #[test]
    fn it_notices_symbols_that_nobody_typed() {
        let scripts = [
            "**one ⟦two⟧**\n> edit.backspace\n**one ⟦⟧**",
            "⟦⟧one\n> edit.type \"*\"\n\\\\*⟦⟧one",
            "one⟦⟧\n\n*two*\n> edit.type \"x\"\nonex⟦⟧\n\n*two",
        ];
        check_all(ViewMode::Hidden, &scripts, Some("the words are different"));
    }

    #[test]
    fn it_notices_blocks_away_from_the_edit_that_change() {
        let scripts = [
            "- one⟦⟧\n  - two\n> edit.type \"x\"\n- onex⟦⟧\n- two",
            "- one⟦⟧\n- two\n> edit.type \"x\"\n- onex⟦⟧\n\ntwo",
            "- one⟦⟧\n- two\n> edit.type \"x\"\n- onex⟦⟧\n  - two",
            "> one⟦⟧\n>\n> two\n> edit.type \"x\"\n> onex⟦⟧\n\ntwo",
            "one⟦⟧\n\ntwo\n> edit.type \"x\"\nonex⟦⟧\n\n- two",
            "one⟦⟧\n\n# two\n> edit.type \"x\"\nonex⟦⟧\n\ntwo",
            "- one\n  - two\n\nthree⟦⟧\n> edit.type \"x\"\n- one\n- two\n\nthreex⟦⟧",
        ];
        check_all(
            ViewMode::Hidden,
            &scripts,
            Some("a block away from the edit changed"),
        );
        let split = "one⟦⟧\n\ntwo\nthree\n> edit.type \"x\"\nonex⟦⟧\n\ntwo\n\nthree";
        check_all(
            ViewMode::Hidden,
            &[split],
            Some("joined another or was split"),
        );
        let scene_break = "one⟦⟧\n\n---\n> edit.type \"x\"\nonex⟦⟧\n";
        check_all(ViewMode::Hidden, &[scene_break], Some("a scene break"));
    }

    #[test]
    fn it_notices_formatting_that_changes_more() {
        let scripts = [
            "⟦one⟧ two\n> format.bold\n**⟦one⟧**",
            "⟦one⟧ two\n> format.bold\n\\*\\*⟦one⟧\\*\\* two",
            "- ⟦one⟧\n> format.bold\n**⟦one⟧**",
        ];
        check_all(ViewMode::Hidden, &scripts, Some("formatting changed more"));
        check_all(ViewMode::Faded, &scripts, Some("formatting changed more"));
    }

    #[test]
    fn a_command_that_says_no_has_to_change_nothing() {
        let result = |script| check_script(script, ViewMode::Hidden, Outcome::CannotFormat);

        assert!(result("⟦one⟧ two\n> format.bold\n⟦one⟧ two").is_ok());
        assert!(result("⟦one⟧ two\n> format.bold\n**⟦one⟧** two").is_err());
        assert!(result("⟦one⟧ two\n> format.bold\none⟦⟧ two").is_err());
    }
}
