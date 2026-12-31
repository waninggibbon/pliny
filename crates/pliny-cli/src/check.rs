use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    mem::discriminant,
    ops::{Range, RangeInclusive},
    slice,
};

use anyhow::{Context as _, Error, Result, anyhow, bail, ensure};
use pliny_doc::{
    BlockFormat, BlockKind, BlockList, Blocks, Command, Container, ContainerKind, Document, Format,
    Formats, Found, Insertion, Link, Outcome, Position, Run, RunKind, Search, Selection,
    Substitutions, View, ViewBlock, ViewMode, Viewpoint, text_after_on_line,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::script;

/// A draft at one moment.
pub struct Draft<'a> {
    pub document: &'a Document,
    pub selection: Selection,
    /// Whether the cursor is on an empty line of a paragraph, and not on a blank line.
    pub is_on_line: bool,
}

impl<'a> Draft<'a> {
    fn new(document: &'a Document, viewpoint: &Viewpoint) -> Self {
        Self {
            document,
            selection: viewpoint.selection(),
            is_on_line: viewpoint.is_on_line_of_paragraph(),
        }
    }
}

/// Runs a command, and checks what it did.
pub fn run(
    command: &Command,
    document: &mut Document,
    viewpoint: &mut Viewpoint,
) -> Result<Outcome> {
    let (start, from) = (document.clone(), viewpoint.clone());
    let outcome = script::run_limited(command, document, viewpoint)?;
    let after = Draft::new(document, viewpoint);
    if let Command::DeleteWordBefore
    | Command::DeleteWordAfter
    | Command::DeleteTo(_)
    | Command::Cut = command
    {
        check_deletion(command, (start, from), outcome, &after, viewpoint)?;
        return Ok(outcome);
    }
    if let Command::Replace(text) | Command::ReplaceAll(text) = command {
        let before = Draft::new(&start, &from);
        let replaced = match command {
            Command::ReplaceAll(_) => from.search().find_all(&start, from.mode()),
            _ => selected_match(from.search(), from.mode(), &before)
                .into_iter()
                .collect(),
        };
        check_replaced(
            text,
            &replaced,
            from.search(),
            from.mode(),
            outcome,
            &before,
            &after,
        )?;
        return Ok(outcome);
    }
    if outcome == Outcome::Done
        && let Some(pasted) = markdown_put_in(command, &start, &from, &after)?
    {
        let mut document = start.clone();
        let mut pasting = from.clone();
        let selection = from.selection();
        let text_after = text_after_on_line(&start, from.mode(), selection.end())?;
        if *command == Command::Insert(Insertion::CodeBlock)
            && let Some(end) = text_after
        {
            let wider = Selection {
                anchor: selection.start(),
                head: end,
            };
            pasting.select(&document, wider);
        }
        let pasted_over = pasting.clone();
        let pasted_outcome =
            script::run_limited(&Command::Paste(pasted.clone()), &mut document, &mut pasting)?;
        ensure!(
            pasted_outcome == Outcome::Done && has_same_text(&document, after.document),
            "it isn't what a paste of its markdown gives"
        );
        check(
            &Command::Paste(pasted),
            from.mode(),
            pasted_outcome,
            &Draft::new(&start, &pasted_over),
            &Draft::new(&document, &pasting),
        )?;
        let before = Draft::new(&start, &from);
        if let Command::Insert(insertion) = command {
            check_inserted(*insertion, &before, &after)?;
        }
        return Ok(outcome);
    }
    let is_enter = match command {
        Command::NewLine => true,
        Command::Type(text) => matches!(text.as_str(), "\n" | "\r" | "\r\n"),
        _ => false,
    };
    if is_enter
        && from.mode() == ViewMode::Hidden
        && outcome == Outcome::Done
        && let Some((typed, selection)) = started_by_enter(&after)?
    {
        let typed = Draft {
            document: &typed,
            selection,
            is_on_line: false,
        };
        let before = Draft::new(&start, &from);
        check(command, from.mode(), outcome, &before, &typed)?;
        check_started_by_enter(&typed, &after)?;
        return Ok(outcome);
    }
    let substituted = system_substitution(command, &from, &start, &after)?;
    let typed = substituted.as_ref().map(|(typed, selection)| Draft {
        document: typed,
        selection: *selection,
        is_on_line: after.is_on_line,
    });
    let checked = typed.as_ref().unwrap_or(&after);
    if let Some(typed) = &typed {
        check_system_substitution(from.substitutions(), from.mode(), typed, &after)?;
    }
    if is_enter && outcome == Outcome::Done && from.mode() == ViewMode::Faded {
        check_faded_enter(start, from, checked)?;
    } else {
        let before = Draft::new(&start, &from);
        let command = &with_text_for_html(command, &before)?;
        check(command, from.mode(), outcome, &before, checked)?;
        if let Command::Paste(pasted) = command
            && outcome == Outcome::Done
        {
            let around = typed_formats(&start, &from)?;
            if let Some(around) = around.filter(|_| from.mode() == ViewMode::Hidden) {
                check_pasted_formats(pasted, around, &after)?;
            }
            let turned_on = from.format_state(&start)?.formats;
            let next = typed_formats(after.document, viewpoint)?;
            let is_faded = from.mode() == ViewMode::Faded;
            let stays_on = is_faded && next == Some(turned_on) && is_in_address(&before)?;
            let around = if stays_on { next } else { around };
            check_next_letters(pasted, around, &before, &after, viewpoint)?;
        }
    }
    Ok(outcome)
}

/// The same command, but a paste of raw HTML that goes after some text has a backslash before it.
/// Without that text it's a block of its own, and with the backslash it looks as it does there.
fn with_text_for_html(command: &Command, before: &Draft<'_>) -> Result<Command> {
    let Command::Paste(pasted) = command else {
        return Ok(command.clone());
    };
    let html = pasted.trim_start_matches([' ', '\t']);
    let start = before.selection.start();
    let old = view(before, start.section, ViewMode::Hidden)?;
    let (block, (above, _)) = text_beside(&old, start.offset)?;
    let is_after_text = above
        .split('\n')
        .next_back()
        .is_some_and(|line| !line.trim().is_empty());
    let has_blocks = |text: &str| -> Result<bool> {
        let alone = Document::new([text]);
        let alone = View::new(&alone, 0, ViewMode::Hidden).context("the paste has no view")?;
        Ok(alone
            .blocks()
            .iter()
            .any(|block| block.kind != BlockKind::Paragraph))
    };
    let spaces = pasted.strip_suffix(html).unwrap_or("");
    let text = [spaces, "\\", html].concat();
    let is_joined = html.starts_with('<')
        && is_after_text
        && is_paragraph_or_heading(block)
        && has_blocks(html)?
        && !has_blocks(text.trim())?;
    Ok(Command::Paste(if is_joined {
        text
    } else {
        pasted.clone()
    }))
}

/// Deleting a word or a part of a row does what selecting it and pressing Backspace does. Next to
/// the edge of a block, it's Backspace or Delete.
fn check_deletion(
    command: &Command,
    (start, from): (Document, Viewpoint),
    outcome: Outcome,
    after: &Draft<'_>,
    viewpoint: &Viewpoint,
) -> Result<()> {
    let is_cursor = from.selection().is_cursor();
    if *command == Command::Cut {
        if is_cursor {
            ensure!(
                has_same_text(&start, after.document) && from.selection() == after.selection,
                "a cut without a selection changed something"
            );
            return Ok(());
        }
        if outcome == Outcome::Done {
            check_cut_and_paste(&start, &from, after, viewpoint)?;
        }
    }
    let mut selecting = from.clone();
    let place = is_cursor
        .then(|| deleted_to(command, &start, &from))
        .flatten();
    if let Some(offset) = place {
        let cursor = from.selection().head;
        if offset == cursor.offset {
            let is_same = has_same_text(&start, after.document);
            ensure!(is_same, "a deletion of nothing changed the text");
            return Ok(());
        }
        let place = Position { offset, ..cursor };
        selecting.select(
            &start,
            Selection {
                anchor: place.min(cursor),
                head: place.max(cursor),
            },
        );
    }
    let is_after = *command == Command::DeleteWordAfter;
    let plain = if is_after && place.is_none() {
        Command::Delete
    } else {
        Command::Backspace
    };
    let (mut document, mut viewpoint) = (start.clone(), selecting.clone());
    document.end_run();
    let wanted = script::run_limited(&plain, &mut document, &mut viewpoint)?;
    ensure!(
        outcome == wanted
            && has_same_text(&document, after.document)
            && (outcome != Outcome::Done || viewpoint.selection() == after.selection),
        "it isn't the same as selecting that and deleting it"
    );
    if outcome != Outcome::Done {
        return check(
            &plain,
            from.mode(),
            outcome,
            &Draft::new(&start, &from),
            after,
        );
    }
    let selected = Draft::new(&start, &selecting);
    check(&plain, from.mode(), outcome, &selected, after)
}

/// How far a deletion from a cursor goes, or `None` for a single character.
fn deleted_to(command: &Command, document: &Document, from: &Viewpoint) -> Option<usize> {
    let cursor = from.selection().head;
    let is_before = match command {
        Command::DeleteTo(offset) => return Some(*offset),
        _ => *command == Command::DeleteWordBefore,
    };
    let view = View::new(document, cursor.section, from.mode())?;
    let place = view.screen_position(cursor.offset);
    let text = &view.blocks().get(place.block)?.text;
    let (above, below) = text.split_at_checked(place.offset)?;
    let is_word = |character: char| {
        character.is_alphanumeric()
            || matches!(character, '_' | '\u{fffc}' | '\u{2600}'..='\u{27bf}' | '\u{1f000}'..)
    };
    let offset = if is_before {
        let words = above.trim_end_matches(|character| !is_word(character));
        let start = text.split_word_bound_indices().map(|(start, _)| start);
        start
            .take_while(|start| *start < words.len())
            .last()
            .unwrap_or(0)
    } else {
        let gap = below.len()
            - below
                .trim_start_matches(|character| !is_word(character))
                .len();
        let ends = text.split_word_bound_indices();
        let mut ends = ends.map(|(start, word)| start.saturating_add(word.len()));
        let start = place.offset.saturating_add(gap);
        ends.find(|end| *end > start).unwrap_or(text.len())
    };
    let to = pliny_doc::ScreenPosition { offset, ..place };
    (to != place).then(|| view.source_offset(to)).flatten()
}

/// Pasting right after a cut brings every letter back, and in hidden mode in the same order. If the
/// selection was only a part of one line, the draft also looks the same as before, with the same
/// formatting, links and footnotes. In faded mode that's only so if the cut left the rest as it was.
/// In hidden mode a cut with symbols in it can end formatting that has no others to go on with, and a
/// paste doesn't bring that back, so then the formatting isn't compared.
fn check_cut_and_paste(
    start: &Document,
    from: &Viewpoint,
    after: &Draft<'_>,
    viewpoint: &Viewpoint,
) -> Result<()> {
    let copied = from.copy(start)?.context("nothing was copied")?;
    check_copied_blocks(start, from, &copied)?;
    let (mut document, mut viewpoint) = (after.document.clone(), viewpoint.clone());
    let outcome = script::run_limited(
        &Command::Paste(copied.clone()),
        &mut document,
        &mut viewpoint,
    )?;
    if outcome != Outcome::Done {
        return Ok(());
    }
    let letters = |document: &Document, mode| -> Result<String> {
        let mut letters = String::new();
        for section in 0..document.section_count() {
            let view = View::new(document, section, mode).context("no view")?;
            let blocks = view.blocks().iter();
            let characters = blocks.flat_map(|block| block.text.chars());
            letters.extend(characters.filter(|character| character.is_alphabetic()));
        }
        Ok(letters)
    };
    let is_kept = |mode| -> Result<bool> {
        let texts = [letters(start, mode)?, letters(&document, mode)?];
        let mut letters = texts.map(|text| text.chars().collect::<Vec<_>>());
        if from.mode() == ViewMode::Faded {
            letters
                .iter_mut()
                .for_each(|letters| letters.sort_unstable());
        }
        let [kept, all] = letters;
        let mut all = all.iter();
        Ok(kept.iter().all(|letter| all.any(|other| other == letter)))
    };
    // A label can become an address, and half a link is text, so in faded mode either may differ.
    ensure!(
        is_kept(ViewMode::Hidden)? || from.mode() == ViewMode::Faded && is_kept(ViewMode::Faded)?,
        "cutting and pasting lost some text: {copied:?}"
    );
    let selection = from.selection();
    let (first, last) = (selection.start(), selection.end());
    let is_faded = from.mode() == ViewMode::Faded;
    if first.section != last.section || is_faded && !leaves_the_rest(start, selection, after, true)?
    {
        return Ok(());
    }
    let view = View::new(start, first.section, ViewMode::Hidden).context("no view")?;
    let (index, block) = block_at(&view, first.offset)?;
    let [above, below] = [first, last].map(|end| view.screen_position(end.offset).offset);
    let above = block
        .text
        .get(..above)
        .unwrap_or("")
        .split('\n')
        .next_back();
    let below = block.text.get(below..).unwrap_or("").split('\n').next();
    let is_text = |text: Option<&str>| text.is_some_and(|text| !text.trim().is_empty());
    let is_one = block_at(&view, last.offset)?.0 == index;
    // Pasting the symbols that start a block can start another one.
    let is_plain = block.kind == BlockKind::Paragraph && nesting(block).is_empty();
    let has_marker = is_faded && !is_plain && first.offset <= block.source.start;
    let is_part = is_one && !has_marker && (is_text(above) || is_text(below));
    if is_part && is_paragraph_or_heading(block) {
        let is_cut_at = |end: Position| {
            let mut runs = block.runs.iter();
            runs.any(|run| {
                let is_inside = run.source.start < end.offset && end.offset < run.source.end;
                run.kind == RunKind::Literal && is_inside
            })
        };
        // Half an HTML tag is text.
        let is_cut = is_cut_at(first) || is_cut_at(last);
        let mut old = block_looks(start, first.section, is_cut)?;
        let mut new = block_looks(&document, first.section, is_cut)?;
        let source = start.section_text(first.section).unwrap_or_default();
        let has_symbols = source
            .get(first.offset..last.offset)
            .is_some_and(|gone| gone.contains(['*', '_', '~', '`']));
        let is_reformatted = has_symbols
            && !leaves_the_rest(start, selection, after, true)?
            && leaves_the_rest(start, selection, after, false)?;
        if is_reformatted {
            let looks = old.iter_mut().chain(&mut new);
            let characters = looks.flat_map(|look| &mut look.characters);
            characters.for_each(|(_, formats, ..)| *formats = Formats::default());
        }
        ensure!(
            old == new,
            "cutting and pasting changed the look: {copied:?}: {old:?} {new:?}"
        );
    }
    Ok(())
}

/// What a copy has to keep of a block, and the text if it's code.
type CopiedBlock = (BlockKind, Vec<ContainerKind>, Option<String>);

/// Over more than one section, a copy has every block as it is in the draft, with the lists and
/// quotes it's in and the text of code. The one that the selection starts in the middle of is text.
fn check_copied_blocks(start: &Document, from: &Viewpoint, copied: &str) -> Result<()> {
    let selection = from.selection();
    let (first, last) = (selection.start(), selection.end());
    if first.section == last.section {
        return Ok(());
    }
    let mut wanted = Vec::new();
    for section in first.section..=last.section {
        let view = View::new(start, section, ViewMode::Hidden).context("no view")?;
        for end in [first, last].iter().filter(|end| end.section == section) {
            let (_, block) = block_at(&view, end.offset)?;
            // A part of a table is copied as text. In faded mode a copy that starts or ends in some
            // symbols or source is what's selected.
            let is_cell = matches!(block.kind, BlockKind::TableCell { .. });
            if is_cell || from.mode() == ViewMode::Faded && is_cut_inside(block, end.offset) {
                return Ok(());
            }
        }
        let from = (section == first.section).then_some((first.offset, from.mode()));
        let to = (section == last.section).then_some(last.offset);
        let source = start.section_text(section).unwrap_or_default();
        wanted.extend(copied_blocks(&view, &source, from, to)?);
    }
    // Hidden mode shows nothing of an empty item or heading, so by itself it isn't copied. The paste
    // shows whether text is missing.
    let is_one = matches!(
        wanted.as_slice(),
        [(BlockKind::Paragraph | BlockKind::Heading(_), ..)]
    );
    if from.mode() == ViewMode::Hidden && is_one && copied.trim().is_empty() {
        return Ok(());
    }
    let view = View::new(&Document::new([copied]), 0, ViewMode::Hidden).context("no view")?;
    let mut found = copied_blocks(&view, copied, None, None)?;
    // Without the text before it, raw HTML can be a block.
    if let Some((kind, ..)) = found.first_mut()
        && *kind == BlockKind::Source
        && copied.trim_start().starts_with('<')
        && wanted
            .first()
            .is_some_and(|(kind, ..)| *kind == BlockKind::Paragraph)
    {
        *kind = BlockKind::Paragraph;
    }
    ensure!(
        wanted == found,
        "the copy {copied:?} has other blocks than the selection: {wanted:?} became {found:?}"
    );
    Ok(())
}

/// Whether a place is in a block's source and not beside any of its text.
fn is_cut_inside(block: &ViewBlock, offset: usize) -> bool {
    let is_edge = [block.source.start, block.source.end].contains(&offset);
    let mut runs = block.runs.iter();
    let is_text = runs.any(|run| (run.source.start..=run.source.end).contains(&offset));
    !is_edge && (!is_text || !holds_formatting(block))
}

fn holds_formatting(block: &ViewBlock) -> bool {
    is_paragraph_or_heading(block) || matches!(block.kind, BlockKind::TableCell { .. })
}

/// The blocks with text between two places in a section, or from its start or to its end.
fn copied_blocks(
    view: &View,
    source: &str,
    from: Option<(usize, ViewMode)>,
    to: Option<usize>,
) -> Result<Vec<CopiedBlock>> {
    let mut start = 0;
    let mut cut = None;
    if let Some((offset, mode)) = from {
        let (index, block) = block_at(view, offset)?;
        let place = view.screen_position(offset).offset;
        let above = block.text.get(..place).unwrap_or("");
        let symbols = source.get(block.source.start..offset).unwrap_or("").trim();
        let is_past_marker =
            (block.text.is_empty() || mode == ViewMode::Faded) && !symbols.is_empty();
        let is_past_text = is_past_marker || !above.trim().is_empty();
        let has_text_below = offset == block.source.start
            || place < block.text.len()
            || block.kind == BlockKind::SceneBreak;
        let is_inside = !holds_formatting(block) && offset < block.source.end && has_text_below;
        if is_inside || !is_past_text {
            start = block.source.start;
        } else {
            start = offset;
            cut = Some(index);
        }
    }
    let selected = start..to.unwrap_or(usize::MAX);
    let mut copied = Vec::new();
    for (index, block) in view.blocks().iter().enumerate() {
        let is_whole = selected.start <= block.source.start && block.source.end <= selected.end;
        let mut places = characters(block, false).map(|(place, _)| place);
        let is_selected = is_whole || places.any(|place| selected.contains(&place));
        let is_cut = cut == Some(index);
        // A paragraph of nothing but unusual spaces can be a blank line in the copy.
        let is_plain = block.kind == BlockKind::Paragraph && nesting(block).is_empty();
        let is_empty = block.text.trim().is_empty() && (is_cut || is_plain);
        if !is_selected || is_empty || is_blank(block) {
            continue;
        }
        if is_cut {
            copied.push((BlockKind::Paragraph, Vec::new(), None));
            continue;
        }
        // Items lose the indentation of the ones they're in.
        let outer = block
            .containers
            .iter()
            .rposition(|own| own.kind != ContainerKind::Quote && own.source.start < selected.start);
        let nesting = nesting(block).split_off(outer.map_or(0, |outer| outer + 1));
        let code = is_code(block).then(|| block.text.trim().to_string());
        copied.push((block.kind.clone(), nesting, code));
    }
    Ok(copied)
}

/// One character on screen, with its formatting, its link, and what it is.
type Character = (char, Formats, Option<Link>, RunKind);

/// Everything in a block but spaces, with where it is in the source. Raw HTML can count as text.
fn characters(
    block: &ViewBlock,
    is_html_text: bool,
) -> impl Iterator<Item = (usize, Character)> + '_ {
    block.runs.iter().flat_map(move |run| {
        let link = run.link.and_then(|link| block.links.get(link));
        let kind = match run.kind {
            RunKind::Literal if is_html_text => RunKind::Prose,
            _ => run.kind.clone(),
        };
        let text = block.text.get(run.screen.clone()).unwrap_or("");
        let is_source = text.len() == run.source.len();
        let characters = text.char_indices();
        let characters = characters.filter(|(_, character)| !character.is_whitespace());
        characters.map(move |(offset, character)| {
            let offset = if is_source { offset } else { 0 };
            let look = (character, run.formats, link.cloned(), kind.clone());
            (run.source.start.saturating_add(offset), look)
        })
    })
}

/// How a block looks in hidden mode, without the spaces at the ends of its lines.
#[derive(Debug, PartialEq, Eq)]
struct BlockLook {
    lines: Vec<String>,
    kind: BlockKind,
    nesting: Vec<ContainerKind>,
    characters: Vec<Character>,
}

/// How each block of a section looks.
fn block_looks(document: &Document, section: usize, is_html_text: bool) -> Result<Vec<BlockLook>> {
    let view = View::new(document, section, ViewMode::Hidden).context("no view")?;
    let blocks = view.blocks().iter().map(|block| {
        let lines = block.text.split('\n').map(|line| line.trim().into());
        let characters = characters(block, is_html_text).map(|(_, character)| character);
        BlockLook {
            lines: lines.collect(),
            kind: block.kind.clone(),
            nesting: nesting(block),
            characters: characters.collect(),
        }
    });
    Ok(blocks.collect())
}

/// Whether a deletion leaves everything else as it was. In faded mode it can take one of a pair of
/// symbols, or the one that a block starts with.
fn leaves_the_rest(
    start: &Document,
    selection: Selection,
    after: &Draft<'_>,
    has_formats: bool,
) -> Result<bool> {
    let (first, last) = (selection.start(), selection.end());
    let rest = |document: &Document, gone: Range<usize>| -> Result<Vec<_>> {
        let view = View::new(document, first.section, ViewMode::Hidden).context("no view")?;
        let blocks = view.blocks().iter().map(|block| {
            let characters = characters(block, false);
            let kept = characters.filter(|(source, _)| !gone.contains(source));
            let kept = kept.map(|(_, (character, formats, link, kind))| {
                (character, has_formats.then_some(formats), link, kind)
            });
            (block.kind.clone(), nesting(block), kept.collect::<Vec<_>>())
        });
        Ok(blocks.collect())
    };
    Ok(rest(start, first.offset..last.offset)? == rest(after.document, 0..0)?)
}

/// Enter in faded mode adds a line at the cursor and leaves the rest of the source as it is. Where
/// hidden mode does that too, both do the same. At the end of a table's row and in unfinished
/// frontmatter it adds just a line. It deletes what's selected first, as Backspace does in faded
/// mode.
fn check_faded_enter(
    mut document: Document,
    mut viewpoint: Viewpoint,
    after: &Draft<'_>,
) -> Result<()> {
    let mut has_same_ending = true;
    if !viewpoint.selection().is_cursor() {
        let (start, from) = (document.clone(), viewpoint.clone());
        let ending = start.line_ending(from.selection().start())?;
        let outcome = script::run_limited(&Command::Backspace, &mut document, &mut viewpoint)?;
        let (selected, deleted) = (Draft::new(&start, &from), Draft::new(&document, &viewpoint));
        check(
            &Command::Backspace,
            ViewMode::Faded,
            outcome,
            &selected,
            &deleted,
        )?;
        let cursor = viewpoint.selection().head;
        let view = view(&deleted, cursor.section, ViewMode::Faded)?;
        let (_, block) = block_at(&view, cursor.offset)?;
        if nesting(block).contains(&ContainerKind::Table) {
            return check_same_edit(&deleted, after);
        }
        // The selection can hold the only line endings.
        has_same_ending = document.line_ending(cursor)? == ending;
    }
    if let Some(place) = after_spaces(&Draft::new(&document, &viewpoint))? {
        viewpoint.select(&document, Selection::cursor(place));
    }
    let before = Draft::new(&document, &viewpoint);
    let cursor = before.selection.head;
    let faded = view(&before, cursor.section, ViewMode::Faded)?;
    if has_line_below(&before)? {
        ensure!(
            adds_line(&before, after)?,
            "Enter in a table or frontmatter in faded mode does more than add a line"
        );
        return Ok(());
    }
    check_source(&before, after)?;
    let above = text(&before, cursor.section)?;
    let above = Document::new([above.get(..cursor.offset).unwrap_or("")]);
    let above = Draft {
        document: &above,
        selection: Selection::cursor(Position {
            section: 0,
            ..cursor
        }),
        is_on_line: false,
    };
    let is_before_symbols = is_before_symbols(&before)?;
    let is_only_in_source =
        is_only_in_source(&before)? || !is_before_symbols && is_only_in_source(&above)?;
    if !is_only_in_source || is_before_symbols {
        check_one_marker(&before, after)?;
        check_blocks_beside(&before, after)?;
    }
    let mut hidden = document.clone();
    for command in [Command::View(ViewMode::Hidden), Command::NewLine] {
        let outcome = script::run_limited(&command, &mut hidden, &mut viewpoint)?;
        ensure!(outcome == Outcome::Done, "hidden mode refuses Enter");
    }
    let hidden = Draft::new(&hidden, &viewpoint);
    let block = block_at(&faded, cursor.offset)?.1;
    let is_text = is_paragraph_or_heading(block);
    // Hidden mode only adds a line ending where it finds no way to start a paragraph or item.
    let marks = |draft| -> Result<(usize, String)> {
        let source = text(draft, cursor.section)?;
        Ok((source.matches('\n').count(), source.replace(is_mark, "")))
    };
    let ((line_count, old), (hidden_count, new)) = (marks(&before)?, marks(&hidden)?);
    let is_stuck = is_text && hidden_count == line_count + 1 && old == new;
    let is_source = block.kind == BlockKind::Source;
    let can_compare = has_same_ending && !is_only_in_source && !is_source && !is_stuck;
    let can_compare = can_compare
        && check_source(&before, &hidden).is_ok()
        && check_one_marker(&before, &hidden).is_ok();
    let is_same = check_same_edit(&hidden, after);
    if is_same.is_err() && !can_compare {
        return check_line_start(&before, after);
    }
    is_same?;
    if !nesting(block).contains(&ContainerKind::Table) {
        check_left_quote(&before, after)?;
    }
    // In code Enter adds a line ending, and only the words have to stay.
    let mode = if is_code(block) {
        ViewMode::Faded
    } else {
        ViewMode::Hidden
    };
    check_edit(&Command::NewLine, mode, &before, after)?;
    if is_text {
        check_letter_after_enter(hidden.document, &viewpoint)?;
    }
    Ok(())
}

/// Enter adds nothing but a line at the cursor and what splits formatting there. Only the symbols of
/// the empty line that it leaves a list or quote from can go, and blank lines beside the cursor.
fn check_source(before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let section = before.selection.head.section;
    let (old, new) = (text(before, section)?, text(after, section)?);
    let new = without_new_indentation(&old, &new, after.selection.head.offset);
    let shorter = without_blank_line_below(&old, &new, after.selection.head.offset);
    let is_kept = shorter.is_some_and(|new| check_added(before, after, &old, &new).is_ok());
    if is_kept {
        Ok(())
    } else {
        check_added(before, after, &old, &new)
    }
}

fn check_added(before: &Draft<'_>, after: &Draft<'_>, old: &str, new: &str) -> Result<()> {
    let Position { section, offset } = before.selection.head;
    if old == new {
        return Ok(());
    }
    let shared = |pairs: &mut dyn Iterator<Item = (char, char)>| -> usize {
        let same = pairs.take_while(|(old, new)| old == new);
        same.map(|(old, _)| old.len_utf8()).sum()
    };
    let above = shared(&mut old.chars().zip(new.chars()));
    let below = old.len() - shared(&mut old.chars().rev().zip(new.chars().rev()));
    let gone = old.get(above..below).unwrap_or("");
    let added = new.get(above..(below + new.len()).saturating_sub(old.len()));
    for symbols in ["\\", "&#", "```", "~~~"] {
        ensure!(
            !added.is_some_and(|added| added.contains(symbols)),
            "Enter in faded mode adds {symbols}"
        );
    }
    for mark in ["`", "~"] {
        let lines = new.split(['\n', '\r']);
        let longest = lines
            .map(|line| {
                let line =
                    line.trim_start_matches(|character| "> \t-+*.)0123456789".contains(character));
                line.len() - line.trim_start_matches(mark).len()
            })
            .max();
        let fence = mark.repeat(longest.unwrap_or(0));
        ensure!(
            fence.len() < "```".len() || old.contains(&fence),
            "Enter in faded mode adds {fence}"
        );
    }
    // Text that's added between two equal ones can be on either side of them.
    let start = if above < below {
        above
    } else {
        offset.clamp(below, above)
    };
    let end = below.max(start);

    let view = view(before, section, ViewMode::Faded)?;
    let between = start.min(offset)..end.max(offset);
    let mut runs = view.blocks().iter().flat_map(|block| &block.runs);
    let is_text = |run: &Run| {
        let shared = run.source.start.max(between.start)..run.source.end.min(between.end);
        let text = old.get(shared).unwrap_or("");
        run.kind != RunKind::Symbol && !text.trim().is_empty()
    };
    let quotes = |text: &str| text.matches('>').count();
    let is_kept = gone.chars().all(is_mark) && quotes(gone) <= quotes(added.unwrap_or(""));
    if is_kept && !runs.any(is_text) {
        return Ok(());
    }
    let (index, block) = block_at(&view, offset)?;
    let mut shown = block.runs.iter().filter(|run| run.kind != RunKind::Symbol);
    let is_empty = shown.all(|run| old.get(run.source.clone()).unwrap_or("").trim().is_empty());
    let around = |text: &str, offset: usize| -> [String; 2] {
        let (above, below) = text.split_at_checked(offset).unwrap_or_default();
        let above = above
            .rsplit_once(['\n', '\r'])
            .map_or("", |(above, _)| above);
        let below = below
            .split_once(['\n', '\r'])
            .map_or("", |(_, below)| below);
        let is_kept = |character: &char| !is_mark(*character);
        [above, below].map(|text| text.chars().filter(is_kept).collect())
    };
    let [above, below] = around(old, offset);
    let found = around(new, after.selection.head.offset);
    // A nested list whose first item goes out starts at 1 again.
    let is_item = |own: &&Container| matches!(own.kind, ContainerKind::Item { .. });
    let depth = block.containers.iter().filter(is_item).count();
    let mut blocks_above = view.blocks().iter().take(index);
    let is_first = blocks_above
        .rfind(|above| above.kind != BlockKind::Blank)
        .is_some_and(|above| above.containers.iter().filter(is_item).count() < depth);
    let rest = below.trim_start_matches(|character: char| character.is_ascii_digit());
    let is_same = found == [above.as_str(), &below]
        || is_first && depth > 1 && found == [above, format!("1{rest}")];
    ensure!(
        is_empty && is_same,
        "Enter in faded mode changes more than the line at the cursor"
    );
    Ok(())
}

/// The text after Enter with the lines below the cursor's as they were, if they're only indented more
/// or less. What's in an item goes along with it.
fn without_new_indentation(old: &str, new: &str, offset: usize) -> String {
    let (above, below) = new.split_at_checked(offset).unwrap_or_default();
    let own = below.split_inclusive('\n').next().unwrap_or("");
    let below = below.get(own.len()..).unwrap_or("");
    let lines = || {
        old.split_inclusive('\n')
            .rev()
            .zip(below.split_inclusive('\n').rev())
    };
    let lines = lines().take_while(|(old, new)| {
        old.trim_start_matches(is_mark) == new.trim_start_matches(is_mark)
    });
    let (old_length, new_length) = lines.fold((0, 0), |(old_length, new_length), (old, new)| {
        (old_length + old.len(), new_length + new.len())
    });
    let kept = below.get(..below.len() - new_length).unwrap_or("");
    let old = old.get(old.len() - old_length..).unwrap_or("");
    [above, own, kept, old].concat()
}

/// The text after Enter without the blank line that it adds below the line with the cursor, if it
/// does.
fn without_blank_line_below(old: &str, new: &str, offset: usize) -> Option<String> {
    let below = new.get(offset..).unwrap_or("");
    let mut lines = below.split_inclusive('\n');
    let own = lines.next().map_or(0, str::len);
    let blank = lines
        .next()
        .filter(|line| line.ends_with('\n') && line.chars().all(is_mark))?;
    let rest = below.get(own + blank.len()..)?;
    let above = new.get(..offset + own)?;
    old.ends_with(rest).then(|| [above, rest].concat())
}

/// Whether a character is a quote's mark or a space, which is all that a blank line can have.
fn is_mark(character: char) -> bool {
    character.is_whitespace() || character == '>'
}

/// What's after the cursor starts a line, and the cursor goes along with it.
fn check_line_start(before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let letters = |draft: &Draft<'_>, has_symbols: bool| -> Result<[String; 2]> {
        let Position { section, offset } = draft.selection.head;
        let source = text(draft, section)?;
        let start = source
            .get(..offset)
            .and_then(|above| above.rfind(['\n', '\r']));
        let start = start.map_or(0, |line_break| line_break + 1);
        let view = view(draft, section, ViewMode::Faded)?;
        let runs = view.blocks().iter().flat_map(|block| &block.runs);
        let runs: Vec<_> = runs.filter(|run| run.kind == RunKind::Symbol).collect();
        let part = |part: Range<usize>| {
            let letters = source.char_indices().filter(|(place, letter)| {
                let is_symbol = || runs.iter().any(|run| run.source.contains(place));
                let is_letter = part.contains(place) && letter.is_alphabetic();
                is_letter && (has_symbols || !is_symbol())
            });
            letters.map(|(_, letter)| letter).collect()
        };
        Ok([part(start..offset), part(offset..source.len())])
    };
    let goes_along = |has_symbols| -> Result<bool> {
        let [_, old] = letters(before, has_symbols)?;
        let [_, new] = letters(after, has_symbols)?;
        Ok(new.ends_with(&old))
    };
    let [above, _] = letters(after, false)?;
    let is_start = above.is_empty() && (goes_along(true)? || goes_along(false)?);
    ensure!(
        is_start && !has_same_text(before.document, after.document),
        "Enter in faded mode starts no line at the cursor"
    );
    Ok(())
}

/// The place that Enter in a list item goes by, if it's not the cursor. Spaces after the cursor stay
/// on their line, because in front of the next item's text they would move what's nested in it.
fn after_spaces(draft: &Draft<'_>) -> Result<Option<Position>> {
    let Position { section, offset } = draft.selection.head;
    let source = text(draft, section)?;
    let view = view(draft, section, ViewMode::Faded)?;
    let (_, block) = block_at(&view, offset)?;
    let place = after_formats(block, offset);
    let mut runs = block.runs.iter();
    let text_start = runs.find(|run| run.kind != RunKind::Symbol);
    let text_start = text_start.map_or(offset, |run| run.source.start);
    let above = source.get(text_start..offset).unwrap_or("");
    let rest = first_line(source.get(place..).unwrap_or(""));
    let below = rest.trim_start_matches([' ', '\t']);
    let spaces = rest.len() - below.len();
    let is_in_item = matches!(nesting(block).last(), Some(ContainerKind::Item { .. }));
    let is_between = !above.trim().is_empty() && !below.trim().is_empty() && spaces > 0;
    let is_moved = is_paragraph_or_heading(block) && is_in_item && is_between;
    let is_moved = is_moved && !starts_item(below)? && !is_only_in_source(draft)?;
    Ok(is_moved.then_some(Position {
        section,
        offset: place + spaces,
    }))
}

/// The place after the symbols that close formatting at the cursor.
fn after_formats(block: &ViewBlock, offset: usize) -> usize {
    block.runs.iter().fold(offset, |place, run| {
        let before = block.runs.iter().rfind(|run| run.source.end <= place);
        let ends_formats =
            before.is_some_and(|before| before.formats != run.formats || before.link != run.link);
        let is_closing = run.kind == RunKind::Symbol && run.source.start == place && ends_formats;
        if is_closing { run.source.end } else { place }
    })
}

/// What's after the cursor in a list item can have a marker of its own, and gets no other.
fn check_one_marker(before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let has_marks = |draft: &Draft<'_>| -> Result<bool> {
        let Position { section, offset } = draft.selection.head;
        let source = text(draft, section)?;
        let above = source.get(..offset).unwrap_or("");
        Ok(last_line(above).chars().all(is_mark))
    };
    ensure!(
        !is_before_marker(before)? || has_marks(after)?,
        "Enter in faded mode adds a marker before another one"
    );
    Ok(())
}

/// Whether the cursor is after a list item's marker, and what's after the cursor starts with another
/// one.
fn is_before_marker(draft: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = draft.selection.head;
    let source = text(draft, section)?;
    let view = view(draft, section, ViewMode::Faded)?;
    let (_, block) = block_at(&view, offset)?;
    let place = after_formats(block, offset);
    let (above, below) = source.split_at_checked(place).unwrap_or_default();
    let is_in_item = matches!(nesting(block).last(), Some(ContainerKind::Item { .. }));
    let is_in_item = is_in_item && is_paragraph_or_heading(block);
    let mut runs = block.runs.iter();
    let is_formatted = runs.any(|run| {
        let is_inside = run.source.start <= place && place < run.source.end;
        is_inside && run.formats != Formats::default()
    });
    Ok(
        is_in_item
            && !is_formatted
            && !last_line(above).chars().all(is_mark)
            && starts_item(below)?,
    )
}

fn starts_item(rest: &str) -> Result<bool> {
    let blocks = alone(first_line(rest).trim_start())?;
    let first = blocks.first().and_then(|block| block.containers.first());
    Ok(first.is_some_and(|first| matches!(first.kind, ContainerKind::Item { .. })))
}

/// The blocks above and below the cursor stay what they are and in what they're in, unless the
/// cursor leaves a list or quote. If there's a marker or another block's symbols after the cursor,
/// they can take in what's below, so that isn't compared.
fn check_blocks_beside(before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let Position { section, offset } = before.selection.head;
    let old = view(before, section, ViewMode::Faded)?;
    let new = view(after, section, ViewMode::Faded)?;
    let (index, own) = block_at(&old, offset)?;
    if own.kind == BlockKind::Source {
        return Ok(());
    }
    let looks = |blocks: Option<Blocks<'_, ViewBlock>>| -> Vec<_> {
        let is_empty = |block: &ViewBlock| is_paragraph_or_heading(block) && !has_text(block);
        let blocks = blocks.into_iter().flatten();
        let blocks = blocks.filter(|block| block.kind != BlockKind::Blank && !is_empty(block));
        let looks = blocks.map(|block| {
            let mut containers = nesting(block);
            for container in &mut containers {
                // What's in a task that the cursor splits goes along with the new one.
                if let ContainerKind::Item { done, .. } = container {
                    *done = None;
                }
            }
            (block.kind.clone(), containers)
        });
        looks.collect()
    };
    let source = text(before, section)?;
    let place = after_formats(own, offset);
    let rest = first_line(source.get(place..).unwrap_or(""));
    let is_plain = alone(rest)?
        .iter()
        .all(|block| block.containers.is_empty() && is_paragraph_or_heading(block));
    let is_end = rest.trim().is_empty() && own.source.end <= place + rest.len();
    let is_before_symbols = is_before_symbols(before)? && !is_before_marker(before)?;
    let below = if is_before_symbols {
        index
    } else if is_plain || is_end {
        index + 1
    } else {
        old.blocks().len()
    };
    // Markdown makes a heading of text right above an empty bullet.
    let is_underline = last_line(source.get(..offset).unwrap_or("")).trim() == "-";
    let above = looks(old.blocks().range(..index).filter(|_| !is_underline));
    let below = looks(old.blocks().range(below..));
    let (_, line) = block_at(&new, after.selection.head.offset)?;
    let is_leaving = !is_before_symbols && line.containers.len() < own.containers.len();
    let new = looks(Some(new.blocks().iter()));
    let is_same = |(old, new): (&(BlockKind, Vec<_>), &(BlockKind, Vec<_>))| {
        old.0 == new.0 && (is_leaving || old.1 == new.1)
    };
    ensure!(
        above.len() + below.len() <= new.len()
            && above.iter().zip(&new).all(is_same)
            && below.iter().rev().zip(new.iter().rev()).all(is_same),
        "Enter in faded mode changes a block away from the cursor"
    );
    Ok(())
}

/// Whether the cursor is right before the symbols of a block, past the marks of what it's in.
fn is_before_symbols(draft: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = draft.selection.head;
    let source = text(draft, section)?;
    let (above, below) = source.split_at_checked(offset).unwrap_or_default();
    let line = last_line(above);
    let faded = view(draft, section, ViewMode::Faded)?;
    let (_, block) = block_at(&faded, offset)?;
    let mut runs = block.runs.iter();
    // Formatting and links are part of the text.
    let text = runs.find(|run| {
        run.kind != RunKind::Symbol || run.formats != Formats::default() || run.link.is_some()
    });
    let is_first = block.source.start + line.len() == offset
        && text.is_none_or(|text| offset < text.source.start);
    let is_empty = |block: &ViewBlock| !has_text(block) && !is_code(block);
    let is_marker_done = line.ends_with([' ', '\t', '>']) && alone(line)?.iter().all(is_empty);
    let line_start = offset - line.len();
    let mut containers = block.containers.iter();
    let is_in_line = line.chars().all(is_mark) && !block.containers.is_empty()
        || containers.any(|own| (line_start..offset).contains(&own.source.start));
    // A check box belongs to the marker before it.
    let is_inside = below.starts_with(['[', ' ', '\t', '\n', '\r']);
    Ok(is_first && is_in_line && is_marker_done && !below.is_empty() && !is_inside)
}

/// The blocks that a line would be by itself.
fn alone(line: &str) -> Result<Vec<ViewBlock>> {
    let view = View::new(&Document::new([line]), 0, ViewMode::Faded);
    Ok(view
        .context("the section has no view")?
        .blocks()
        .iter()
        .cloned()
        .collect())
}

fn first_line(text: &str) -> &str {
    text.split(['\n', '\r']).next().unwrap_or("")
}

fn last_line(text: &str) -> &str {
    text.rsplit(['\n', '\r']).next().unwrap_or("")
}

fn has_text(block: &ViewBlock) -> bool {
    block.runs.iter().any(|run| {
        let text = block.text.get(run.screen.clone()).unwrap_or("");
        run.kind != RunKind::Symbol && !text.trim().is_empty()
    })
}

/// Leaving a quote takes its marks from the blank lines beside the cursor too.
fn check_left_quote(before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let quotes = |draft: &Draft<'_>, is_beside: bool| -> Result<usize> {
        let Position { section, offset } = draft.selection.head;
        let view = view(draft, section, ViewMode::Faded)?;
        let (index, block) = block_at(&view, offset)?;
        let beside = [index.checked_sub(1), Some(index + 1)];
        let beside = beside.into_iter().flatten();
        let beside = beside.filter_map(|index| view.blocks().get(index));
        let blanks = beside.filter(|block| is_beside && block.kind == BlockKind::Blank);
        Ok(blanks
            .map(quote_count)
            .max()
            .unwrap_or_else(|| quote_count(block)))
    };
    let own = quotes(after, false)?;
    ensure!(
        own >= quotes(before, false)? || quotes(after, true)? <= own,
        "Enter leaves a quote mark beside the line that it takes out of the quote"
    );
    Ok(())
}

/// A letter typed on the empty line that Enter leaves gives the same blocks in both modes. In a list
/// item it can join the text right below in faded mode, because markdown has no way to keep an empty
/// item apart from that. Where Enter could only add a line ending, there's no paragraph to look at.
fn check_letter_after_enter(hidden: &Document, viewpoint: &Viewpoint) -> Result<()> {
    let Position { section, offset } = viewpoint.selection().head;
    let lines = view(&Draft::new(hidden, viewpoint), section, ViewMode::Faded)?;
    let (index, line) = block_at(&lines, offset)?;
    let above = index
        .checked_sub(1)
        .and_then(|above| lines.blocks().get(above));
    let is_apart = above.is_none_or(|above| above.kind == BlockKind::Blank);
    let is_item = matches!(nesting(line).last(), Some(ContainerKind::Item { .. }));
    if line.kind != BlockKind::Blank || is_item || !is_apart {
        return Ok(());
    }
    let type_letter = |mode| -> Result<_> {
        let (mut document, mut viewpoint) = (hidden.clone(), viewpoint.clone());
        for command in [Command::View(mode), Command::Type("x".into())] {
            let outcome = script::run_limited(&command, &mut document, &mut viewpoint)?;
            ensure!(
                outcome == Outcome::Done,
                "a letter typed after Enter is refused"
            );
        }
        let view = view(
            &Draft::new(&document, &viewpoint),
            section,
            ViewMode::Hidden,
        )?;
        let blocks = view.blocks().iter();
        let blocks = blocks.filter(|block| block.kind != BlockKind::Blank);
        let blocks = blocks.map(|block| {
            let words: String = block
                .text
                .chars()
                .filter(|letter| letter.is_alphanumeric())
                .collect();
            (block.kind.clone(), nesting(block), words)
        });
        Ok(blocks.collect::<Vec<_>>())
    };
    ensure!(
        type_letter(ViewMode::Hidden)? == type_letter(ViewMode::Faded)?,
        "a letter typed after Enter in faded mode gives other blocks than in hidden mode"
    );
    Ok(())
}

/// Whether the cursor is where Enter in faded mode adds just a line: at the end of what is or could
/// be a row of a table, or in frontmatter that nothing closes yet.
fn has_line_below(draft: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = draft.selection.head;
    let source = text(draft, section)?;
    let (above, below) = source
        .split_at_checked(offset)
        .context("the cursor is inside a character")?;
    let start = above
        .rfind(['\n', '\r'])
        .map_or(0, |line_break| line_break + 1);
    let line = above.get(start..).unwrap_or("");
    let is_end = below.is_empty() || below.starts_with(['\n', '\r']);
    let first = line.find('|');

    let view = view(draft, section, ViewMode::Faded)?;
    let (_, block) = block_at(&view, start)?;
    let is_in_table = nesting(block).contains(&ContainerKind::Table);
    let is_text = block.kind == BlockKind::Paragraph;
    let is_lead = |first: usize| {
        let mut runs = view.blocks().iter().flat_map(|block| &block.runs);
        let is_shown = |run: &Run| {
            let is_before = start < run.source.end && run.source.start < start + first;
            is_before && run.kind != RunKind::Symbol
        };
        let lead = line.get(..first).unwrap_or("");
        lead.trim().is_empty() || lead.ends_with([' ', '\t', '>']) && !runs.any(is_shown)
    };
    let is_row = is_end && (is_in_table || is_text && first.is_some_and(is_lead));

    let is_closed = View::new(&Document::new([above]), 0, ViewMode::Faded)
        .context("the section has no view")?
        .blocks()
        .first()
        .is_some_and(|block| block.kind == BlockKind::Properties);
    let lines = above.replace("\r\n", "\n");
    let mut lines = lines.split(['\n', '\r']);
    let is_open = lines.next().is_some_and(|first| first.trim_end() == "---")
        && lines.all(|line| !line.trim().is_empty())
        && offset >= "---".len();
    Ok(is_row || is_open && !is_closed)
}

/// Whether an edit only adds a line ending at the cursor, and the quote marks and indentation that
/// keep the new line in the same quotes and list items.
fn adds_line(before: &Draft<'_>, after: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = before.selection.head;
    let (old, new) = (text(before, section)?, text(after, section)?);
    let ending = before.document.line_ending(before.selection.head)?;
    let added = old.split_at_checked(offset).and_then(|(above, below)| {
        let added = new.strip_prefix(above)?.strip_suffix(below)?;
        added.strip_prefix(ending)
    });
    let is_symbol = |character: char| matches!(character, '>' | ' ' | '\t');
    let view = view(before, section, ViewMode::Faded)?;
    let mut containers = nesting(block_at(&view, offset)?.1);
    containers.retain(|container| *container != ContainerKind::Table);
    let quotes = containers.iter();
    let quotes = quotes.filter(|container| **container == ContainerKind::Quote);
    let quotes = quotes.count();
    let is_indented = containers
        .last()
        .is_some_and(|last| *last != ContainerKind::Quote);
    let own = old.get(..offset).unwrap_or("");
    let own = own.rsplit(['\n', '\r']).next().unwrap_or("");
    let lead = own.len() - own.trim_start_matches(is_symbol).len();
    let (lead, row) = own.split_at_checked(lead).unwrap_or_default();
    let is_frontmatter = old.starts_with("---");
    let is_inside = |added: &str| {
        let indentation = added.rsplit('>').next().unwrap_or("");
        added.matches('>').count() == quotes
            && (!is_indented || indentation.len() > 1 || indentation == "\t")
    };
    let cursor = Position {
        section,
        offset: new.len().saturating_sub(old.len().saturating_sub(offset)),
    };
    // A row can be in a quote without the quote's mark.
    let is_like_row = |added: &str| {
        let is_bare = added.is_empty() && !is_indented && !lead.contains('>');
        row.starts_with('|') && (added == lead || is_bare)
    };
    let is_line =
        |added: &str| is_inside(added) || is_like_row(added) || is_frontmatter && added.is_empty();
    Ok(
        added.is_some_and(|added| added.chars().all(is_symbol) && is_line(added))
            && after.selection == Selection::cursor(cursor),
    )
}

fn check_same_edit(wanted: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    ensure!(
        has_same_text(wanted.document, after.document) && wanted.selection == after.selection,
        "Enter in faded mode does something else than in hidden mode"
    );
    Ok(())
}

/// Whether the cursor is in faded mode inside the symbols and address of a link or image. Letters
/// there don't take the formatting that's turned on, but it stays on for text after a paste.
fn is_in_address(draft: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = draft.selection.head;
    let view = view(draft, section, ViewMode::Faded)?;
    let (_, block) = block_at(&view, offset)?;
    let mut runs = block.runs.iter();
    let is_inside = runs.any(|run| {
        run.source.start < offset
            && offset < run.source.end
            && matches!(
                run.kind,
                RunKind::Literal | RunKind::Symbol | RunKind::Image { .. }
            )
    });
    Ok(draft.selection.is_cursor() && holds_formatting(block) && is_inside)
}

/// Whether the cursor is where hidden mode has no place for it: inside some symbols, an image or a
/// character code, on the line under a table's headings, or beside the symbols around some code or
/// frontmatter.
fn is_only_in_source(draft: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = draft.selection.head;
    let (hidden, faded) = (
        view(draft, section, ViewMode::Hidden)?,
        view(draft, section, ViewMode::Faded)?,
    );
    let source = text(draft, section)?;
    let above = source.get(..offset).unwrap_or("");
    let line = last_line(above);
    let has_marker = line.contains(|character| !matches!(character, ' ' | '\t' | '>'));
    // More spaces after a marker's own aren't inside it.
    let is_after_marker = has_marker && line.ends_with(' ');
    let is_inside = |run: &Run| {
        let rest = source.get(offset..run.source.end).unwrap_or("");
        run.source.start < offset
            && !rest.is_empty()
            && !(is_after_marker && rest.trim().is_empty())
    };
    let is_replaced = |run: &Run| run.screen.len() != run.source.len();
    let mut shown = hidden.blocks().iter().flat_map(|block| &block.runs);
    let mut runs = faded.blocks().iter().flat_map(|block| &block.runs);
    let is_in_symbols = runs.any(|run| run.kind == RunKind::Symbol && is_inside(run))
        || shown.any(|run| is_replaced(run) && is_inside(run));

    let (_, block) = block_at(&faded, offset)?;
    let has_fence = matches!(block.kind, BlockKind::Code { .. } | BlockKind::Properties);
    let is_fence = |run: &Run| {
        let text = block.text.get(run.screen.clone()).unwrap_or("");
        run.kind == RunKind::Symbol && !text.trim().is_empty()
    };
    let is_beside = |run: Option<&Run>, place: usize| run.is_some_and(is_fence) && offset == place;
    if is_paragraph_or_heading(block) && has_text(block) && is_before_symbols(draft)? {
        return Ok(false);
    }
    let is_beside_fence = has_fence
        && (is_beside(block.runs.first(), block.source.start)
            || is_beside(block.runs.last(), block.source.end));
    Ok(is_in_symbols || is_beside_fence || block.kind == BlockKind::TableRule)
}

/// Looks for lost words, symbols that nobody typed, a misplaced cursor, and blocks and links away
/// from the edit that change. What an edit should do exactly is up to the scripts. The sweep and the
/// random edits check what undo and redo give back.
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
        Command::FindNext
        | Command::FindPrevious
        | Command::Replace(_)
        | Command::ReplaceAll(_) => {
            ensure!(
                has_same_text(before.document, after.document),
                "finding changed the text"
            );
            return Ok(());
        }
        Command::View(_) => {
            ensure!(
                has_same_text(before.document, after.document),
                "it changed the text"
            );
            return Ok(());
        }
        Command::Format(_) => {
            for section in 0..before.document.section_count() {
                let view = |draft| view(draft, section, ViewMode::Hidden);
                check_same(view(before)?.blocks(), view(after)?.blocks())
                    .context("formatting changed more than the formatting")?;
            }
            return Ok(());
        }
        Command::Block(format) => return check_block_command(*format, before, after),
        Command::ToggleDone => return check_toggled(before, after),
        Command::Link(address) => return check_linked(Some(address), before, after),
        Command::Unlink => return check_linked(None, before, after),
        Command::Insert(insertion) => return check_inserted(*insertion, before, after),
        Command::Indent | Command::Outdent => {
            return check_indents(*command == Command::Indent, mode, before, after);
        }
        Command::Type(typed)
            if typed == "\t" && mode == ViewMode::Hidden && takes_indent(before)? =>
        {
            return check_indents(true, mode, before, after);
        }
        Command::Paste(pasted) => return check_paste(pasted, mode, before, before, after),
        Command::Type(_)
        | Command::NewLine
        | Command::LineBreak
        | Command::Backspace
        | Command::Delete
        | Command::DeleteWordBefore
        | Command::DeleteWordAfter
        | Command::DeleteTo(_)
        | Command::Cut => {}
    }
    if matches!(command, Command::Type(_))
        && !has_same_text(before.document, after.document)
        && let Some((typed, selection)) =
            state_before_substitution(before.document, after.document)?
    {
        let typed = Draft {
            document: &typed,
            selection,
            is_on_line: false,
        };
        check_edit(command, mode, before, &typed)?;
        if *command == Command::Type(" ".into()) {
            return check_started_block(&typed, after);
        }
        return check_substitution(mode, &typed, after);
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
        is_on_line: false,
    };
    let is_taken_back = if earlier.selection.is_cursor() {
        has_same_text(&document, after.document)
    } else {
        check_edit(&Command::Backspace, mode, &earlier, after).is_ok()
    };
    // The step can be from the other mode.
    let mut modes = [ViewMode::Hidden, ViewMode::Faded].into_iter();
    let is_line = |mode| check_edit(&Command::NewLine, mode, &earlier, before).is_ok();
    Ok(is_taken_back && modes.any(is_line))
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

/// The document as undo leaves it, if the system put something in place of the key just typed.
/// That keeps the run of typing going, where a heading or list that the key started ends it.
fn system_substitution(
    command: &Command,
    viewpoint: &Viewpoint,
    before: &Document,
    after: &Draft<'_>,
) -> Result<Option<(Document, Selection)>> {
    let is_line_end = match command {
        Command::NewLine | Command::LineBreak => true,
        Command::Type(text) => matches!(text.as_str(), "\n" | "\r" | "\r\n"),
        _ => false,
    };
    let is_typed = matches!(command, Command::Type(_)) && after.document.is_in_run();
    if !(is_typed || is_line_end) || viewpoint.substitutions().is_empty() {
        return Ok(None);
    }
    state_before_substitution(before, after.document)
}

/// A substitution of the system changes one block, by putting a replacement's text in place of its
/// shortcut, a curly quote in place of a straight one, or both.
fn check_system_substitution(
    substitutions: &Substitutions,
    mode: ViewMode,
    typed: &Draft<'_>,
    after: &Draft<'_>,
) -> Result<()> {
    let cursor = typed.selection.head;
    for section in 0..typed.document.section_count() {
        if section != cursor.section {
            ensure!(
                typed.document.file_text(section) == after.document.file_text(section),
                "a substitution changed another section"
            );
        }
    }
    let (old, new) = (
        view(typed, cursor.section, mode)?,
        view(after, cursor.section, mode)?,
    );
    ensure!(
        old.blocks().len() == new.blocks().len(),
        "a substitution changed the blocks"
    );
    let mut changed = None;
    for (old, new) in iter::zip(old.blocks(), new.blocks()) {
        if old.text == new.text {
            check_same(iter::once(old), iter::once(new))
                .context("a block away from the substitution changed")?;
        } else {
            ensure!(changed.is_none(), "a substitution changed two blocks");
            changed = Some((old, new));
        }
    }
    let (old, new) = changed.context("a substitution changed nothing on screen")?;
    let quotes = substitutions.quotes.iter().flat_map(|quotes| {
        [
            &quotes.double_open,
            &quotes.double_close,
            &quotes.single_open,
            &quotes.single_close,
        ]
    });
    let quotes: Vec<&str> = quotes.map(String::as_str).collect();
    let quoted = || {
        ["\"", "'"]
            .into_iter()
            .flat_map(|key| quotes.iter().map(move |quote| (key, *quote)))
    };
    let mut pairs: Vec<(String, String)> = quoted()
        .chain(substitutions.quotes.iter().map(|_| ("'", "\u{2019}")))
        .map(|(key, quote)| (key.into(), quote.into()))
        .collect();
    for replacement in &substitutions.replacements {
        for typed in written_ignoring_case(&old.text, &replacement.shortcut) {
            let is_capital = |text: &str| text.chars().next().is_some_and(char::is_uppercase);
            let text = if is_capital(typed) && !is_capital(&replacement.shortcut) {
                let mut characters = replacement.text.chars();
                let first = characters.next().into_iter().flat_map(char::to_uppercase);
                first.chain(characters).collect()
            } else {
                replacement.text.clone()
            };
            pairs.push((typed.into(), text.clone()));
            pairs.extend(
                quoted().map(|(key, quote)| (format!("{typed}{key}"), format!("{text}{quote}"))),
            );
        }
    }
    let is_substituted = pairs.iter().any(|(from, to)| {
        old.text.match_indices(from.as_str()).any(|(index, _)| {
            let head = old.text.get(..index);
            let rest = old.text.get(index + from.len()..);
            head.zip(rest)
                .is_some_and(|(head, rest)| format!("{head}{to}{rest}") == new.text)
        })
    });
    ensure!(
        is_substituted,
        "the substitution turned {:?} into {:?}, which no shortcut or quote does",
        old.text,
        new.text
    );
    Ok(())
}

/// The ways a word is written in a text, apart from capitals.
fn written_ignoring_case<'a>(text: &'a str, word: &str) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    for (start, _) in text.char_indices() {
        let rest = text.get(start..).unwrap_or_default();
        let mut length = 0;
        let mut characters = rest.chars();
        let is_same = word.chars().all(|wanted| {
            characters.next().is_some_and(|character| {
                length += character.len_utf8();
                character.to_lowercase().eq(wanted.to_lowercase())
            })
        });
        if is_same && let Some(written) = rest.get(..length) {
            found.insert(written);
        }
    }
    found
}

/// Finishing some formatting hides symbols, or what's between them, but the source keeps it all.
/// It changes only the block with the cursor.
fn check_substitution(mode: ViewMode, typed: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let (cursor, cursor_after) = (typed.selection.head, after.selection.head);
    for section in 0..typed.document.section_count() {
        if section == cursor.section {
            let (old, new) = (view(typed, section, mode)?, view(after, section, mode)?);
            check_elsewhere((&old, cursor.offset), (&new, cursor_after.offset))?;
        }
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

/// What a block command or a typed symbol should do.
struct Asked<'a> {
    format: BlockFormat,
    change: BlockChange,
    /// The section with a typed symbol, and where it is there. It goes away.
    symbol: Option<(usize, Range<usize>)>,
    before: &'a Draft<'a>,
    after: &'a Draft<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockChange {
    On,
    Off,
    /// All of the paragraphs with text have the format, but the selection has an empty one too.
    OnOrOff,
    /// Nothing but the symbol is on the first line of the paragraph, so the rest stays as it is.
    OnlySymbol,
}

/// Turning a typed symbol into a heading, list or quote takes only that out of the text.
fn check_started_block(typed: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let cursor = typed.selection.head;
    let old = view(typed, cursor.section, ViewMode::Hidden)?;
    let (block, (symbol, rest)) = text_beside(&old, cursor.offset)?;
    let line = rest.split('\n').next().unwrap_or_default();
    let is_alone = line.trim().is_empty() && !rest.trim().is_empty();
    let asked = Asked {
        format: match symbol.trim() {
            "-" | "*" | "+" => BlockFormat::BulletedList,
            "1." | "1)" => BlockFormat::NumberedList,
            ">" => BlockFormat::Quote,
            "[]" | "[ ]" | "[x]" | "[X]" => BlockFormat::TaskList,
            symbol => {
                let is_heading = symbol.chars().all(|character| character == '#');
                ensure!(is_heading, "{symbol:?} isn't the symbol of a block");
                BlockFormat::Heading(symbol.len().try_into()?)
            }
        },
        change: if is_alone {
            BlockChange::OnlySymbol
        } else {
            BlockChange::On
        },
        symbol: Some((cursor.section, block.source.start..cursor.offset)),
        before: typed,
        after,
    };
    let new = view(after, cursor.section, ViewMode::Hidden)?;
    let (_, started) = block_at(&new, after.selection.head.offset)?;
    ensure!(
        asked.is_met(BlockChange::On, block, started),
        "the paragraph with the cursor isn't what was typed"
    );
    asked.check()
}

/// The markdown that a command puts in as a paste would, if it's one that does that.
fn markdown_put_in(
    command: &Command,
    start: &Document,
    from: &Viewpoint,
    after: &Draft<'_>,
) -> Result<Option<String>> {
    Ok(match command {
        Command::Insert(Insertion::SceneBreak) => {
            let cursor = after.selection.head;
            let new = view(after, cursor.section, ViewMode::Hidden)?;
            let (index, at_cursor) = block_at(&new, cursor.offset)?;
            // With text after it, the cursor goes to the start of the next block, which can be a
            // scene break that was there before.
            let is_below = at_cursor.source.start >= cursor.offset;
            let blocks = new.blocks().iter().take(index + usize::from(!is_below));
            let mut breaks = blocks.filter(|block| block.kind == BlockKind::SceneBreak);
            let scene_break = breaks.next_back().context("there's no scene break")?;
            let source = text(after, cursor.section)?;
            let source = source.get(scene_break.source.clone()).unwrap_or("");
            Some(if source.trim_end().ends_with("---") {
                "---".into()
            } else {
                "***".into()
            })
        }
        Command::Insert(Insertion::CodeBlock) => {
            let cursor = after.selection.head;
            let new = view(after, cursor.section, ViewMode::Hidden)?;
            let (_, at_cursor) = block_at(&new, cursor.offset)?;
            ensure!(is_code(at_cursor), "the cursor isn't in the code");
            let source = text(after, cursor.section)?;
            let source = source.get(at_cursor.source.clone()).unwrap_or("");
            let fence = source.trim_start_matches(|character| character != '`');
            let fence = "`".repeat(fence.len() - fence.trim_start_matches('`').len());
            let code = if at_cursor.text.is_empty() && from.mode() == ViewMode::Faded {
                format!("{fence}\n\n{fence}")
            } else if at_cursor.text.is_empty() {
                format!("{fence}\n{fence}")
            } else {
                format!("{fence}\n{}\n{fence}", at_cursor.text)
            };
            let end = from.selection().end();
            Some(match text_after_on_line(start, from.mode(), end)? {
                Some(_) => format!("{code}\n"),
                None => code,
            })
        }
        Command::Link(address) if from.selection().is_cursor() && from.link(start)?.is_none() => {
            let label: String = address
                .chars()
                .map(|character| match character {
                    '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '~' | '!' | '#' => {
                        format!("\\{character}")
                    }
                    _ => character.to_string(),
                })
                .collect();
            let needs_brackets = address.contains(|character: char| {
                character.is_whitespace() || matches!(character, '(' | ')')
            });
            let escaped: String = address
                .chars()
                .map(|character| match character {
                    '\\' | '<' | '>' | '"' => format!("\\{character}"),
                    _ => character.to_string(),
                })
                .collect();
            let destination = if needs_brackets {
                format!("<{escaped}>")
            } else {
                escaped
            };
            Some(format!("[{label}]({destination})"))
        }
        _ => None,
    })
}

/// Blocks and formatting stay as they are, and letters only get the address that was asked for, or
/// lose their link. With nothing selected outside a link, the address goes in as a link.
fn check_linked(address: Option<&str>, before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let wanted = address.map(String::from);
    for section in 0..before.document.section_count() {
        let (old, new) = (
            view(before, section, ViewMode::Hidden)?,
            view(after, section, ViewMode::Hidden)?,
        );
        let (old, mut new) = (looks(&old), looks(&new));
        if new.len() != old.len() {
            let added = address.map_or(0, |address| {
                address
                    .chars()
                    .filter(|character| character.is_alphanumeric())
                    .count()
            });
            ensure!(
                before.selection.is_cursor() && new.len() == old.len() + added,
                "a link changed the text"
            );
            let place = iter::zip(&old, &new).position(|(old, new)| old != new);
            let place = place.unwrap_or(old.len());
            let inserted: Vec<Look> = new.drain(place..place + added).collect();
            ensure!(
                inserted.iter().all(|look| look.address == wanted),
                "the address that went in isn't a link to itself"
            );
        }
        for (old, new) in iter::zip(&old, &new) {
            ensure!(
                old.character == new.character && old.formats == new.formats,
                "a link changed the text or its formatting"
            );
            ensure!(
                old.address == new.address || new.address == wanted,
                "a link went somewhere else than asked"
            );
        }
        let shape = |view: &View| -> Vec<_> {
            let blocks = view.blocks();
            let shapes = blocks
                .iter()
                .map(|block| (block.kind.clone(), nesting(block)));
            shapes.collect()
        };
        ensure!(
            shape(&view(before, section, ViewMode::Hidden)?)
                == shape(&view(after, section, ViewMode::Hidden)?),
            "a link changed the blocks"
        );
    }
    Ok(())
}

/// The draft before Enter's substitution, if it made a scene break or code of the paragraph above.
fn started_by_enter(after: &Draft<'_>) -> Result<Option<(Document, Selection)>> {
    let mut typed = after.document.clone();
    let changes = typed.undo()?;
    let [change] = changes.as_slice() else {
        return Ok(None);
    };
    let cursor = after.selection.head;
    let view = view(after, cursor.section, ViewMode::Hidden)?;
    let (_, block) = block_at(&view, cursor.offset)?;
    let is_started = matches!(block.kind, BlockKind::SceneBreak | BlockKind::Code { .. });
    let typed_view = View::new(&typed, cursor.section, ViewMode::Hidden);
    let typed_view = typed_view.context("the section is gone")?;
    let (_, line) = block_at(&typed_view, change.selection_after.head.offset)?;
    let was_line = line.text.is_empty() && !is_code(line);
    Ok((is_started && was_line).then_some((typed, change.selection_after)))
}

/// What Enter made of the symbols above is what a paste of their markdown over them and the new
/// line gives.
fn check_started_by_enter(typed: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let cursor = typed.selection.head;
    let view = view(typed, cursor.section, ViewMode::Hidden)?;
    let (index, _) = block_at(&view, cursor.offset)?;
    let blocks = view.blocks();
    let above = blocks.range(..index).context("there's no block above")?;
    let mut above = above.into_iter().rev();
    let symbols = above
        .find(|block| block.kind != BlockKind::Blank)
        .context("there's no paragraph above")?;
    let is_first = blocks
        .iter()
        .take(index)
        .all(|block| block.kind == BlockKind::Blank || block.source == symbols.source);
    let item = symbols.containers.iter().rfind(|own| is_item(own));
    let source = text(typed, cursor.section)?;
    let marker = item.and_then(|item| source.get(item.source.start..)?.trim_start().chars().next());
    let markdown = match symbols.text.as_str() {
        "---" if marker == Some('*') => "---".to_string(),
        "---" if is_first || item.is_some() => "***".to_string(),
        "***" if marker == Some('*') => "---".to_string(),
        text @ ("---" | "***" | "___") => text.to_string(),
        text => {
            let language = text
                .strip_prefix("```")
                .context("these aren't symbols of a block")?;
            format!("```{language}\n```")
        }
    };
    let start = symbols
        .runs
        .first()
        .map_or(symbols.source.start, |run| run.source.start);
    let selected = Draft {
        selection: Selection {
            anchor: Position {
                offset: start,
                ..cursor
            },
            head: cursor,
        },
        ..*typed
    };
    check_as_paste(&markdown, ViewMode::Hidden, &selected, after)
}

/// A scene break and a code block go in as a paste of their markdown does, and the code holds what
/// was selected. A footnote adds its reference and its note, and no other letters change.
fn check_inserted(insertion: Insertion, before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let cursor = after.selection.head;
    let new = view(after, cursor.section, ViewMode::Hidden)?;
    let (_, at_cursor) = block_at(&new, cursor.offset)?;
    match insertion {
        Insertion::SceneBreak => Ok(()),
        Insertion::CodeBlock => {
            let selected = |draft: &Draft<'_>| -> Result<String> {
                let (start, end) = (draft.selection.start(), draft.selection.end());
                let mut letters = String::new();
                for section in start.section..=end.section {
                    let view = view(draft, section, ViewMode::Faded)?;
                    let range = match (section == start.section, section == end.section) {
                        (true, true) => start.offset..end.offset,
                        (true, false) => start.offset..usize::MAX,
                        (false, true) => 0..end.offset,
                        (false, false) => 0..usize::MAX,
                    };
                    for block in view.blocks().iter() {
                        for run in &block.runs {
                            let shown = block.text.get(run.screen.clone()).unwrap_or("");
                            if run.source.start >= range.start && run.source.end <= range.end {
                                letters.extend(shown.chars().filter(|it| !it.is_whitespace()));
                            }
                        }
                    }
                }
                Ok(letters)
            };
            let code: String = at_cursor
                .text
                .chars()
                .filter(|it| !it.is_whitespace())
                .collect();
            let wanted = selected(before)?;
            ensure!(
                wanted.is_empty() || code.contains(&wanted) || wanted.contains(&code),
                "the code isn't the selected text: {code:?} for {wanted:?}"
            );
            Ok(())
        }
        Insertion::Footnote => {
            let label = at_cursor
                .containers
                .iter()
                .find_map(|container| match &container.kind {
                    ContainerKind::Footnote { label } => Some(label.clone()),
                    _ => None,
                });
            let label = label.context("the cursor isn't in a footnote")?;
            ensure!(
                at_cursor.text.trim().is_empty(),
                "the cursor isn't in a new footnote"
            );
            for section in 0..before.document.section_count() {
                let is_new = |block: &ViewBlock, run: &Run| {
                    let is_note = block.containers.iter().any(|container| {
                        container.kind
                            == ContainerKind::Footnote {
                                label: label.clone(),
                            }
                    });
                    let shown = block.text.get(run.screen.clone()).unwrap_or("");
                    let is_reference = run.kind == RunKind::FootnoteReference && shown == label;
                    section == cursor.section && (is_note || is_reference)
                };
                let old = linked_letters(&view(before, section, ViewMode::Hidden)?, |_, _| false);
                let new = linked_letters(&view(after, section, ViewMode::Hidden)?, is_new);
                ensure!(old == new, "a footnote changed other text");
            }
            let references = |draft: &Draft<'_>| -> Result<usize> {
                let view = view(draft, cursor.section, ViewMode::Hidden)?;
                let blocks = view.blocks();
                let runs = blocks.iter().flat_map(|block| {
                    block.runs.iter().filter(|run| {
                        run.kind == RunKind::FootnoteReference
                            && block.text.get(run.screen.clone()) == Some(label.as_str())
                    })
                });
                Ok(runs.count())
            };
            ensure!(
                references(after)? == references(before)? + 1,
                "the footnote has no reference"
            );
            Ok(())
        }
    }
}

/// Whatever an insertion does to the selection, the text is what a paste of its markdown gives.
fn check_as_paste(
    pasted: &str,
    mode: ViewMode,
    before: &Draft<'_>,
    after: &Draft<'_>,
) -> Result<()> {
    let mut document = before.document.clone();
    let mut viewpoint = Viewpoint::new(&document, before.selection, mode);
    let outcome = script::run_limited(
        &Command::Paste(pasted.into()),
        &mut document,
        &mut viewpoint,
    )?;
    ensure!(
        outcome == Outcome::Done && has_same_text(&document, after.document),
        "it isn't what a paste of its markdown gives"
    );
    let pasted_draft = Draft::new(&document, &viewpoint);
    check_paste(pasted, mode, before, before, &pasted_draft)
}

/// Only the characters in check boxes change, each to a tick or a space, and the selection stays.
fn check_toggled(before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    ensure!(
        before.selection == after.selection,
        "ticking a box moved the selection"
    );
    for section in 0..before.document.section_count() {
        let (old, new) = (text(before, section)?, text(after, section)?);
        ensure!(
            old.len() == new.len(),
            "ticking a box changed more than the box"
        );
        let changed = iter::zip(old.bytes(), new.bytes()).filter(|(old, new)| old != new);
        for (old, new) in changed {
            ensure!(
                matches!((old, new), (b' ', b'x' | b'X') | (b'x' | b'X', b' ')),
                "ticking a box changed more than the box"
            );
        }
        let boxes = |draft| -> Result<Vec<usize>> {
            let view = view(draft, section, ViewMode::Hidden)?;
            Ok(view
                .blocks()
                .iter()
                .map(|block| check_boxes(block).len())
                .collect())
        };
        ensure!(boxes(before)? == boxes(after)?, "a check box came or went");
    }
    Ok(())
}

fn check_block_command(format: BlockFormat, before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let mut has_all = true;
    let mut has_empty = false;
    for section in 0..before.document.section_count() {
        let view = view(before, section, ViewMode::Hidden)?;
        for (index, block) in view.blocks().iter().enumerate() {
            if is_selected(before, &view, section, index)? && is_paragraph(block) {
                let is_empty = block.text.trim().is_empty();
                has_empty |= is_empty;
                has_all &= is_empty || has_block_format(block, format);
            }
        }
    }
    let change = match (has_all, has_empty) {
        (false, _) => BlockChange::On,
        (true, false) => BlockChange::Off,
        (true, true) => BlockChange::OnOrOff,
    };
    let asked = Asked {
        format,
        change,
        symbol: None,
        before,
        after,
    };
    asked.check()
}

const INDENT: char = '\u{2003}';

/// What the check types to see how text at a place looks.
const LETTERS: &str = "xyz";

fn indent_count(block: &ViewBlock) -> usize {
    let text = block.text.trim_start_matches([' ', '\t']);
    text.chars().take_while(|own| *own == INDENT).count()
}

/// Whether Tab indents a block, if the cursor is at its start.
fn can_indent(block: &ViewBlock) -> bool {
    block.kind == BlockKind::Paragraph && items(block).is_empty()
}

/// Whether the cursor is on a blank line or at the start of a paragraph that Tab indents.
fn takes_indent(draft: &Draft<'_>) -> Result<bool> {
    let Position { section, offset } = draft.selection.start();
    let view = view(draft, section, ViewMode::Hidden)?;
    let (block, (above, _)) = text_beside(&view, offset)?;
    let is_start = above
        .trim_start_matches(' ')
        .trim_start_matches(INDENT)
        .is_empty();
    let is_blank_line = block.kind == BlockKind::Blank && !draft.is_on_line;
    Ok(draft.selection.is_cursor() && (is_blank_line || is_start && can_indent(block)))
}

/// What Tab or Shift+Tab should do in one section.
struct Moved<'a> {
    is_in: bool,
    /// Whether the selection is only part of one block, and doesn't start where its text does. It's
    /// `None` if it starts after a space, which can be written as a character code, or goes on in a
    /// block without selected text.
    is_inside: Option<bool>,
    old: &'a BlockList<ViewBlock>,
    selected: Vec<bool>,
}

impl Moved<'_> {
    fn containers(&self, index: usize) -> &[Container] {
        let block = self.old.get(index);
        block.map_or(&[], |block| &block.containers)
    }

    /// How many containers the innermost list item of a selected block is in.
    fn item(&self, index: usize) -> Option<usize> {
        let is_selected = self.selected.get(index) == Some(&true);
        let depth = self.containers(index).iter().rposition(is_item)?;
        is_selected.then_some(depth)
    }

    fn is_chosen(&self, item: &Container) -> bool {
        (0..self.old.len()).any(|index| {
            let depth = self.item(index);
            depth.is_some_and(|depth| self.containers(index).get(depth) == Some(item))
        })
    }

    /// Whether an item inside the innermost one that a block is in is selected.
    fn is_around_chosen(&self, block: &ViewBlock) -> bool {
        let own = block.containers.iter().rfind(|own| is_item(own));
        (0..self.old.len()).any(|index| {
            let outside = self
                .item(index)
                .and_then(|depth| self.containers(index).get(..depth));
            own.is_some_and(|own| outside.is_some_and(|outside| outside.contains(own)))
        })
    }

    /// Whether an item has one above it to go into, or one around it to leave. The symbols of one
    /// that starts with raw source are part of that.
    fn can_move(&self, index: usize, depth: usize) -> bool {
        let own = self.containers(index);
        let outside = own.get(..depth);
        let mut inside = self.old.iter().filter(|block| {
            let item = own.get(depth);
            item.is_some_and(|item| block.containers.contains(item))
        });
        if inside
            .next()
            .is_some_and(|first| first.kind == BlockKind::Source)
        {
            return false;
        }
        if !self.is_in {
            let around = outside.and_then(|outside| outside.last());
            return around.is_some_and(is_item);
        }
        let Some(item) = own.get(depth) else {
            return false;
        };
        let above =
            self.old.iter().take(index).rposition(|block| {
                block.kind != BlockKind::Blank && !block.containers.contains(item)
            });
        let Some(above) = above else {
            return false;
        };
        let containers = self.containers(above);
        let beside = containers.get(depth).filter(|beside| is_item(beside));
        beside.is_some_and(|beside| {
            containers.get(..depth) == outside
                && (!self.is_chosen(beside) || self.can_move(above, depth))
        })
    }

    /// The first list that a block is in.
    fn list(&self, index: usize) -> Option<(usize, usize)> {
        let own = self.containers(index);
        let depth = own.iter().position(is_item)?;
        let is_in_list = |other: &usize| {
            let other = self.old.get(*other);
            other.is_some_and(|other| {
                let containers = &other.containers;
                other.kind == BlockKind::Blank
                    || containers.get(..depth) == own.get(..depth)
                        && containers.get(depth).is_some_and(is_item)
            })
        };
        let blocks = (0..=index).rev().take_while(is_in_list);
        let is_text = |index: &usize| {
            let block = self.old.get(*index);
            block.is_some_and(|block| block.kind != BlockKind::Blank)
        };
        Some((blocks.filter(is_text).last()?, depth))
    }

    /// Whether a block goes along with a selected item, and all of the ones in that list can move.
    fn moves(&self, index: usize) -> bool {
        let own = self.containers(index);
        let list = self.list(index);
        // One in another item that's selected goes along with that.
        let outermost = |index: usize| {
            let depth = self.item(index)?;
            let mut outside = self.containers(index).get(..depth)?.iter();
            (!outside.any(|own| self.is_chosen(own))).then_some(depth)
        };
        let mut others = (0..self.old.len()).filter(|other| self.list(*other) == list);
        own.iter().any(|own| self.is_chosen(own))
            && others.all(|other| outermost(other).is_none_or(|depth| self.can_move(other, depth)))
    }

    /// Compares a block with what should be left of it.
    fn check_block(&self, index: usize, old: &ViewBlock, new: &ViewBlock) -> Result<()> {
        ensure!(
            old.kind == new.kind,
            "a block became another: {:?} became {:?}",
            old.kind,
            new.kind
        );
        let level = items(old).len();
        let wanted = match (self.moves(index), self.is_in) {
            (false, _) => level,
            (true, true) => level + 1,
            (true, false) => level.saturating_sub(1),
        };
        ensure!(
            items(new).len() == wanted,
            "a block is in {} list items instead of {wanted}: {:?} became {:?}",
            items(new).len(),
            nesting(old),
            nesting(new)
        );
        let others = |block: &ViewBlock| -> Vec<ContainerKind> {
            let kinds = nesting(block).into_iter();
            let is_other = |kind: &ContainerKind| !matches!(kind, ContainerKind::Item { .. });
            kinds.filter(is_other).collect()
        };
        ensure!(
            others(old) == others(new),
            "a block left a quote, or went into one"
        );
        // What's below an item that moves out goes in that, and not in the one it was in.
        let is_left = self.is_around_chosen(old);
        ensure!(
            is_left || check_boxes(old).last() == check_boxes(new).last(),
            "a check box changed"
        );
        ensure!(
            addresses(old) == addresses(new),
            "a link goes somewhere else"
        );
        let is_indented = can_indent(old) && self.selected.get(index) == Some(&true);
        // Without its indents, text can have spaces at the start that don't show.
        let line = first_line(&old.text).trim_start_matches([' ', '\t']);
        let line = line.trim_start_matches(INDENT);
        if line.is_empty() || line.starts_with([' ', '\t']) {
            return Ok(());
        }
        let count = indent_count(old);
        let changed = if self.is_in {
            count + 1
        } else {
            count.saturating_sub(1)
        };
        let wanted = match self.is_inside {
            _ if !is_indented => count,
            Some(true) => count,
            Some(false) => changed,
            None => indent_count(new).clamp(count.min(changed), count.max(changed)),
        };
        ensure!(
            indent_count(new) == wanted,
            "a paragraph has {} indents instead of {wanted}",
            indent_count(new)
        );
        Ok(())
    }
}

/// Tab and Shift+Tab move list items by one level and indent paragraphs, and leave all other blocks
/// what they are and where they are. In code Tab types a tab.
fn check_indents(is_in: bool, mode: ViewMode, before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    let (start, end) = (before.selection.start(), before.selection.end());
    let is_same = has_same_text(before.document, after.document);
    let first = view(before, start.section, mode)?;
    let (index, block) = block_at(&first, start.offset)?;
    let is_one = start.section == end.section && block_at(&first, end.offset)?.0 == index;
    let is_source =
        is_code(block) || matches!(block.kind, BlockKind::Source | BlockKind::Properties);
    if is_one && is_source {
        // In front of raw source it would make code.
        let (_, (above, _)) = text_beside(&first, start.offset)?;
        let is_in_front = block.kind == BlockKind::Source && above.trim().is_empty();
        if is_same && (!is_in || mode == ViewMode::Faded || is_in_front) {
            return Ok(());
        }
        ensure!(is_in && !is_same, "it does the wrong thing in code");
        return check_edit(&Command::Type("\t".into()), mode, before, after);
    }
    if is_one && is_same && nesting(block).contains(&ContainerKind::Table) {
        return Ok(());
    }
    if before.selection.is_cursor() && block.kind == BlockKind::Blank {
        return check_indented_line(is_in, before, after);
    }
    for section in 0..before.document.section_count() {
        let (old, new) = (
            view(before, section, ViewMode::Hidden)?,
            view(after, section, ViewMode::Hidden)?,
        );
        let is_table = |block: &ViewBlock| nesting(block).contains(&ContainerKind::Table);
        let mut selected = Vec::new();
        for (index, block) in old.blocks().iter().enumerate() {
            let is_text = block.kind != BlockKind::Blank;
            selected.push(is_text && is_selected(before, &old, section, index)?);
        }
        let mut chosen =
            iter::zip(old.blocks(), &selected).filter(|(_, is_selected)| **is_selected);
        if chosen.all(|(block, _)| is_table(block) || block.kind == BlockKind::SceneBreak) {
            selected.fill(false);
        }
        let above = if section == start.section {
            text_beside(&old, start.offset)?.1.0
        } else {
            ""
        };
        let has_spaces = above.contains(' ');
        let above = above.trim_start_matches(' ').trim_start_matches(INDENT);
        let count = selected.iter().filter(|selected| **selected).count();
        let is_inside = count == 1 && start.section == end.section && !above.is_empty();
        let is_unsure = has_spaces
            || is_inside && block_at(&old, start.offset)?.0 != block_at(&old, end.offset)?.0;
        let moved = Moved {
            is_in,
            is_inside: (!is_unsure).then_some(is_inside),
            old: old.blocks(),
            selected,
        };
        let (letters, letters_after) = (screen_letters(&old), screen_letters(&new));
        let last = letters.len();
        let pairs = match_letters(
            &letters,
            &letters_after,
            &(last..=last),
            Compared::Characters,
        )?;
        check_selection(before, after, section, &letters, &letters_after)?;
        let mut last = None;
        for (letter, letter_after) in &pairs {
            let (index, block) = block_at(&old, letter.source)?;
            let (index_after, block_after) = block_at(&new, letter_after.source)?;
            let is_new = last.is_none_or(|(last, _)| last != index);
            let is_new_after = last.is_none_or(|(_, last)| last != index_after);
            ensure!(
                is_new == is_new_after,
                "a block joined another or was split"
            );
            last = Some((index, index_after));
            ensure!(
                formats_at(block, letter.source) == formats_at(block_after, letter_after.source),
                "the formatting of {:?} changed",
                letter.character
            );
            if is_new {
                moved.check_block(index, block, block_after)?;
            }
        }
        if section == start.section && before.selection.is_cursor() {
            let (index, block) = block_at(&old, start.offset)?;
            let (_, block_after) = block_at(&new, after.selection.head.offset)?;
            // Without an indent, nothing is left of a line that had only that.
            if block_after.kind != BlockKind::Blank {
                moved.check_block(index, block, block_after)?;
            }
        }
        check_first_numbers(old.blocks(), new.blocks())?;
        let item_count = |view: &View| {
            let containers = view.blocks().iter().flat_map(|block| &block.containers);
            let items = containers.filter(|own| is_item(own));
            items
                .map(|item| item.source.start)
                .collect::<BTreeSet<_>>()
                .len()
        };
        ensure!(
            item_count(&new) <= item_count(&old),
            "an item without text was added"
        );
    }
    Ok(())
}

/// Tab on a blank line starts a paragraph of its own there, and Shift+Tab does nothing.
fn check_indented_line(is_in: bool, before: &Draft<'_>, after: &Draft<'_>) -> Result<()> {
    if !is_in || before.is_on_line {
        let is_same = has_same_text(before.document, after.document);
        ensure!(
            is_same || is_in,
            "Shift+Tab on a blank line changes the text"
        );
        if is_same {
            return Ok(());
        }
    }
    let Position { section, offset } = after.selection.head;
    let (old, new) = (
        view(before, section, ViewMode::Hidden)?,
        view(after, section, ViewMode::Hidden)?,
    );
    let (_, (above, _)) = text_beside(&new, offset)?;
    ensure!(above.ends_with(INDENT), "the cursor isn't after an indent");
    if !before.is_on_line {
        let is_blank = |block: &&ViewBlock| block.kind == BlockKind::Blank;
        let (_, line) = block_at(&new, offset)?;
        ensure!(
            line.kind == BlockKind::Paragraph && line.text.trim().is_empty(),
            "an indented line isn't a paragraph of its own"
        );
        let shown = |view: &View| -> Vec<ViewBlock> {
            let blocks = view.blocks().iter();
            let blocks = blocks.filter(|block| !is_blank(block) && block.source != line.source);
            blocks.cloned().collect()
        };
        let old = old.blocks().iter().filter(|block| !is_blank(block));
        check_same(&old.cloned().collect::<Vec<_>>(), &shown(&new))?;
    }
    Ok(())
}

/// A nested list that gets another first item, or gets a new one, starts at 1.
fn check_first_numbers(old: &BlockList<ViewBlock>, new: &BlockList<ViewBlock>) -> Result<()> {
    let firsts = |blocks: &BlockList<ViewBlock>| -> Vec<(String, u64)> {
        let mut above: &[Container] = &[];
        let mut firsts = Vec::new();
        for block in blocks.iter().filter(|block| block.kind != BlockKind::Blank) {
            let own = &block.containers;
            for (depth, item) in own.iter().enumerate().skip(1) {
                let is_shared = above.get(..depth) == own.get(..depth);
                let beside = above.get(depth).filter(|_| is_shared);
                if let ContainerKind::Item {
                    number: Some(number),
                    ..
                } = item.kind
                    && !beside.is_some_and(is_item)
                {
                    firsts.push((block.text.trim().into(), number));
                }
            }
            above = own;
        }
        firsts
    };
    let old = firsts(old);
    for first in firsts(new) {
        ensure!(
            first.1 == 1 || old.contains(&first),
            "a nested list starts at {}",
            first.1
        );
    }
    Ok(())
}

fn is_paragraph(block: &ViewBlock) -> bool {
    matches!(
        block.kind,
        BlockKind::Paragraph | BlockKind::Heading(_) | BlockKind::Blank
    )
}

/// Whether a selection starts in a block, or has any of its text.
fn is_selected(draft: &Draft<'_>, view: &View, section: usize, index: usize) -> Result<bool> {
    let (start, end) = (draft.selection.start(), draft.selection.end());
    let first = block_at(view, start.offset)?.0;
    let last = block_at(view, end.offset)?.0;
    if start.section == section && index == first {
        return Ok(true);
    }
    let is_after_start = start.section < section || start.section == section && first < index;
    let is_text_before_end = || {
        let place = view.screen_position(end.offset);
        index < last || index == last && place.offset > 0
    };
    let is_before_end = section < end.section || section == end.section && is_text_before_end();
    Ok(is_after_start && is_before_end)
}

fn items(block: &ViewBlock) -> Vec<&ContainerKind> {
    let containers = block.containers.iter().filter(|own| is_item(own));
    containers.map(|container| &container.kind).collect()
}

fn quote_count(block: &ViewBlock) -> usize {
    let kinds = block.containers.iter().map(|container| &container.kind);
    kinds.filter(|kind| **kind == ContainerKind::Quote).count()
}

/// The check boxes of the items that a block is in, and whether they're done.
fn check_boxes(block: &ViewBlock) -> Vec<Option<bool>> {
    let boxes = items(block).into_iter().map(|item| match item {
        ContainerKind::Item { done, .. } => *done,
        _ => None,
    });
    boxes.collect()
}

fn has_block_format(block: &ViewBlock, format: BlockFormat) -> bool {
    let items = items(block);
    let is_in_list = |is_wanted: bool| {
        items.last().is_some_and(|item| {
            let is_numbered = matches!(
                item,
                ContainerKind::Item {
                    number: Some(_),
                    ..
                }
            );
            is_numbered == is_wanted
        })
    };
    match format {
        BlockFormat::Heading(level) => block.kind == BlockKind::Heading(level) && items.is_empty(),
        BlockFormat::BulletedList => is_in_list(false) && !is_task(block),
        BlockFormat::NumberedList => is_in_list(true),
        BlockFormat::TaskList => is_task(block),
        BlockFormat::Quote => quote_count(block) > 0,
        BlockFormat::Paragraph => false,
    }
}

fn is_task(block: &ViewBlock) -> bool {
    check_boxes(block).last().is_some_and(Option::is_some)
}

impl Asked<'_> {
    /// Whether a paragraph is now what it should be.
    fn is_met(&self, change: BlockChange, old: &ViewBlock, new: &ViewBlock) -> bool {
        let is_plain =
            || matches!(new.kind, BlockKind::Paragraph | BlockKind::Blank) && items(new).is_empty();
        let quotes = (quote_count(old), quote_count(new));
        match (change, self.format) {
            (BlockChange::OnOrOff, _) => {
                let either = [BlockChange::On, BlockChange::Off];
                either.iter().any(|change| self.is_met(*change, old, new))
            }
            (BlockChange::OnlySymbol, _) => is_same_place(old, new),
            (BlockChange::On, BlockFormat::Quote) if self.symbol.is_some() => quotes.0 < quotes.1,
            (BlockChange::On, BlockFormat::Quote) => quotes.0.max(1) <= quotes.1,
            (BlockChange::Off, BlockFormat::Quote) => quotes.0 > quotes.1,
            (_, BlockFormat::Paragraph) | (BlockChange::Off, _) => {
                is_plain() && quotes.0 == quotes.1
            }
            // Another list becomes bulleted with its check boxes. A bulleted task loses its box.
            (BlockChange::On, BlockFormat::BulletedList) => {
                let is_bulleted = |block| {
                    has_block_format(block, BlockFormat::BulletedList)
                        || is_task(block) && !has_block_format(block, BlockFormat::NumberedList)
                };
                let was_bulleted_task = is_task(old) && is_bulleted(old);
                is_bulleted(new) && !(was_bulleted_task && is_task(new)) && quotes.0 == quotes.1
            }
            (BlockChange::On, format) => has_block_format(new, format) && quotes.0 == quotes.1,
        }
    }

    /// Whether a selected paragraph has to leave its lists.
    fn leaves_lists(&self) -> bool {
        match self.format {
            BlockFormat::Heading(_) | BlockFormat::Paragraph => true,
            BlockFormat::BulletedList | BlockFormat::NumberedList | BlockFormat::TaskList => {
                self.change == BlockChange::Off
            }
            BlockFormat::Quote => false,
        }
    }

    fn check(&self) -> Result<()> {
        for section in 0..self.before.document.section_count() {
            self.check_section(section)?;
        }
        Ok(())
    }

    /// Every letter stays in order with its formatting, apart from the ones of a typed symbol. The
    /// selected paragraphs become what was asked. Other blocks stay what they are, and in the same
    /// place unless a selected one is in the same list. The same letters are selected.
    fn check_section(&self, section: usize) -> Result<()> {
        let (before, after) = (self.before, self.after);
        let view = |draft| view(draft, section, ViewMode::Hidden);
        let (old, new) = (view(before)?, view(after)?);
        let mut letters = screen_letters(&old);
        if let Some((_, symbol)) = self.symbol.as_ref().filter(|(place, _)| *place == section) {
            letters.retain(|letter| !symbol.contains(&letter.source));
        }
        let letters_after = screen_letters(&new);
        let last = letters.len();
        let pairs = match_letters(
            &letters,
            &letters_after,
            &(last..=last),
            Compared::Characters,
        )?;
        check_selection(before, after, section, &letters, &letters_after)?;

        let mut edited = Vec::new();
        for (index, block) in old.blocks().iter().enumerate() {
            edited.extend(is_selected(before, &old, section, index)?.then_some(block));
        }
        let is_in_same_list = |block: &ViewBlock| {
            edited.iter().any(|edited| {
                let mut both = iter::zip(&block.containers, &edited.containers);
                let other = both.find(|(own, other)| own != other || is_item(own));
                other.is_some_and(|(own, other)| is_item(own) && is_item(other))
            })
        };
        let mut last = None;
        let mut left: Vec<&Container> = Vec::new();
        for (letter, letter_after) in &pairs {
            let (index, block) = block_at(&old, letter.source)?;
            let (index_after, block_after) = block_at(&new, letter_after.source)?;
            let is_new = last.is_none_or(|(last, _)| last != index);
            let is_new_after = last.is_none_or(|(_, last)| last != index_after);
            ensure!(
                is_new == is_new_after,
                "a block joined another or was split"
            );
            last = Some((index, index_after));
            ensure!(
                formats_at(block, letter.source) == formats_at(block_after, letter_after.source),
                "the formatting of {:?} changed",
                letter.character
            );
            if !is_new {
                continue;
            }
            let is_selected = is_selected(before, &old, section, index)?;
            if is_selected && is_paragraph(block) {
                ensure!(
                    self.is_met(self.change, block, block_after),
                    "a selected paragraph isn't what was asked: {:?} in {:?} became {:?} in {:?}",
                    block.kind,
                    nesting(block),
                    block_after.kind,
                    nesting(block_after)
                );
            } else {
                ensure!(
                    block.kind == block_after.kind,
                    "a block that can't change became another: {:?} became {:?}",
                    block.kind,
                    block_after.kind
                );
            }
            ensure!(
                is_selected || is_in_same_list(block) || nesting(block) == nesting(block_after),
                "a block that isn't selected moved: from {:?} to {:?}",
                nesting(block),
                nesting(block_after)
            );
            if self.leaves_lists() && is_selected && is_paragraph(block) {
                left.extend(block.containers.iter().filter(|own| is_item(own)));
            }
            let gone = block.containers.iter().filter(|own| left.contains(own));
            let gone_count = gone.count();
            let most = items(block).len().saturating_sub(gone_count);
            ensure!(
                gone_count == 0 || items(block_after).len() <= most,
                "what's nested in an item that left its list didn't move out with it"
            );
            let (boxes, boxes_after) = (check_boxes(block), check_boxes(block_after));
            let is_on = self.change != BlockChange::Off;
            let changes_box = |is_wanted: &dyn Fn(&Option<bool>, &Option<bool>) -> bool| {
                is_on
                    && boxes.len() == boxes_after.len()
                    && iter::zip(&boxes, &boxes_after)
                        .all(|(old, new)| old == new || is_wanted(old, new))
            };
            let gets_box = self.format == BlockFormat::TaskList
                && changes_box(&|old, new| old.is_none() && new.is_some());
            let loses_box = self.format == BlockFormat::BulletedList
                && changes_box(&|old, new| old.is_some() && new.is_none());
            ensure!(
                boxes.ends_with(&boxes_after)
                    || boxes.len() < boxes_after.len()
                    || gets_box
                    || loses_box,
                "a check box changed"
            );
            ensure!(
                addresses(block) == addresses(block_after),
                "a link goes somewhere else"
            );
        }
        let scene_breaks = |view: &View| {
            let kinds = view.blocks().iter().map(|block| &block.kind);
            kinds.filter(|kind| **kind == BlockKind::SceneBreak).count()
        };
        ensure!(
            scene_breaks(&old) == scene_breaks(&new),
            "a scene break came or went"
        );
        Ok(())
    }
}

/// The same letters are selected.
fn check_selection(
    before: &Draft<'_>,
    after: &Draft<'_>,
    section: usize,
    letters: &[Letter],
    letters_after: &[Letter],
) -> Result<()> {
    let ends = |draft: &Draft<'_>| [draft.selection.start(), draft.selection.end()];
    for (place, place_after) in iter::zip(ends(before), ends(after)) {
        ensure!(
            place.section == place_after.section,
            "the selection moved to another section"
        );
        let count = |letters: &[Letter], place: Position| {
            let before = letters.iter().filter(|letter| letter.source < place.offset);
            before.count()
        };
        ensure!(
            place.section != section || count(letters, place) == count(letters_after, place_after),
            "the selection isn't at the same letters"
        );
    }
    Ok(())
}

fn formats_at(block: &ViewBlock, offset: usize) -> Option<Formats> {
    let mut runs = block.runs.iter();
    let run = runs.find(|run| run.source.contains(&offset));
    run.map(|run| run.formats)
}

fn is_item(container: &Container) -> bool {
    matches!(container.kind, ContainerKind::Item { .. })
}

fn has_same_text(first: &Document, second: &Document) -> bool {
    (0..first.section_count()).all(|section| first.file_text(section) == second.file_text(section))
}

fn text(draft: &Draft<'_>, section: usize) -> Result<String> {
    let text = draft.document.section_text(section);
    text.context("the section is gone")
}

fn selected_match(search: &Search, mode: ViewMode, draft: &Draft<'_>) -> Option<Found> {
    let selection = draft.selection;
    search
        .is_selected(draft.document, mode, selection)
        .then(|| Found {
            section: selection.start().section,
            range: selection.start().offset..selection.end().offset,
        })
}

/// Replacing puts the text in place of each match and changes nothing else that shows. In faded
/// mode only letters and digits count, because what's typed there can move symbols. Afterwards a
/// match is selected, or there's a cursor, or the selection stays.
fn check_replaced(
    text: &str,
    replaced: &[Found],
    search: &Search,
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
    ensure!(
        after.selection.is_cursor()
            || after.selection == before.selection
            || search.is_selected(after.document, mode, after.selection),
        "it selected something that isn't a match"
    );
    let text = text.replace(['\r', '\n'], " ");
    let kept = |shown: &str| -> String {
        match mode {
            ViewMode::Hidden => shown.into(),
            ViewMode::Faded => shown.chars().filter(|it| it.is_alphanumeric()).collect(),
        }
    };
    for section in 0..before.document.section_count() {
        let old = view(before, section, mode)?;
        let new = view(after, section, mode)?;
        let mut expected = Vec::new();
        for block in old.blocks() {
            let mut shown = String::new();
            let mut end = 0;
            let holds = |found: &&Found| {
                found.section == section
                    && block.source.start <= found.range.start
                    && found.range.end <= block.source.end
            };
            for found in replaced.iter().filter(holds) {
                let start = block.screen_offset(found.range.start);
                shown.push_str(
                    block
                        .text
                        .get(end..start)
                        .context("a match is out of order")?,
                );
                shown.push_str(&text);
                end = block.screen_offset(found.range.end);
            }
            shown.push_str(
                block
                    .text
                    .get(end..)
                    .context("a match is out of its block")?,
            );
            expected.push(shown);
        }
        let expected = expected.join("\n");
        let actual: Vec<&str> = new
            .blocks()
            .iter()
            .map(|block| block.text.as_str())
            .collect();
        let actual = actual.join("\n");
        ensure!(
            kept(&expected) == kept(&actual),
            "replacing shows {actual:?} where it should show {expected:?}"
        );
    }
    Ok(())
}

fn view(draft: &Draft<'_>, section: usize, mode: ViewMode) -> Result<View> {
    View::new(draft.document, section, mode).context("the section has no view")
}

/// Compares what the blocks hold apart from their spaces, and what they're in.
fn check_same<'a>(
    before: impl IntoIterator<Item = &'a ViewBlock>,
    after: impl IntoIterator<Item = &'a ViewBlock>,
) -> Result<()> {
    let looks = |blocks: &mut dyn Iterator<Item = &'a ViewBlock>| -> Vec<_> {
        let looks = blocks.map(|block| {
            let words = block.text.split_whitespace().collect::<Vec<_>>().join(" ");
            (words, block.kind.clone(), nesting(block), addresses(block))
        });
        looks.collect()
    };
    let (before, after) = (
        looks(&mut before.into_iter()),
        looks(&mut after.into_iter()),
    );
    ensure!(
        before == after,
        "the blocks changed: {before:?} became {after:?}"
    );
    Ok(())
}

/// Compares all blocks but the ones at two places.
fn check_elsewhere((before, place): (&View, usize), (after, end): (&View, usize)) -> Result<()> {
    let others = iter::zip(around(before, place)?, around(after, end)?);
    for (before, after) in others {
        check_same(before, after).context("a block away from the edit changed")?;
    }
    Ok(())
}

/// The blocks above and below the one at a place in the source.
fn around(view: &View, offset: usize) -> Result<[Blocks<'_, ViewBlock>; 2]> {
    let (index, _) = block_at(view, offset)?;
    let above = view.blocks().range(..index);
    let below = view.blocks().range(index + 1..);
    above
        .zip(below)
        .map(<[_; 2]>::from)
        .context("a place is in no block")
}

/// Where the links and images in a block go.
fn addresses(block: &ViewBlock) -> Vec<String> {
    let images = block.runs.iter().filter_map(|run| match &run.kind {
        RunKind::Image { address, .. } => Some(address),
        _ => None,
    });
    let links = block.links.iter().map(|link| &link.address);
    links.chain(images).cloned().collect()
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

/// The letters that a view shows, with the address of the link each is in and of the image each
/// stands for, leaving out the runs that `is_left_out` picks.
fn linked_letters(
    view: &View,
    is_left_out: impl Fn(&ViewBlock, &Run) -> bool,
) -> Vec<(char, Option<String>, Option<String>)> {
    let mut letters = Vec::new();
    for block in view.blocks().iter() {
        for run in block.runs.iter().filter(|run| !is_left_out(block, run)) {
            let link = run.link.and_then(|link| block.links.get(link));
            let address = link.map(|link| link.address.clone());
            let image = match &run.kind {
                RunKind::Image { address, .. } => Some(address.clone()),
                _ => None,
            };
            let shown = block.text.get(run.screen.clone()).unwrap_or("");
            let shown = shown.chars().filter(|character| !character.is_whitespace());
            letters.extend(shown.map(|character| (character, address.clone(), image.clone())));
        }
    }
    letters
}

/// Where the list items start that are inside so many other containers, with the numbers they show.
fn items_at(view: &View, depth: usize) -> BTreeMap<usize, Option<u64>> {
    let containers = view.blocks().iter();
    let containers = containers.filter_map(|block| block.containers.get(depth));
    let items = containers.filter_map(|own| match own.kind {
        ContainerKind::Item { number, .. } => Some((own.source.start, number)),
        _ => None,
    });
    items.collect()
}

/// Whether a place is between two symbols, or in a block with symbols that are text or with bold text
/// right after other bold text. In faded mode, an edit there can change which ones markdown makes
/// pairs of.
fn has_loose_symbols(draft: &Draft<'_>, place: Position) -> Result<bool> {
    let view = view(draft, place.section, ViewMode::Hidden)?;
    let (_, block) = block_at(&view, place.offset)?;
    let source = text(draft, place.section)?;
    let own = source.get(block.source.clone()).unwrap_or("");
    let symbols = ['*', '_', '~'];
    let sides = source.split_at_checked(place.offset);
    let is_between =
        sides.is_some_and(|(above, below)| above.ends_with(symbols) && below.starts_with(symbols));
    Ok(is_between || block.text.contains(symbols) || own.contains("****"))
}

/// How a letter or digit looks in hidden mode.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Look {
    character: char,
    formats: Formats,
    /// Where its link goes.
    address: Option<String>,
}

/// Every letter and digit on screen in hidden mode.
fn looks(view: &View) -> Vec<Look> {
    let looks = view.blocks().iter().flat_map(|block| {
        block.runs.iter().flat_map(|run| {
            let link = run.link.and_then(|link| block.links.get(link));
            let text = block.text.get(run.screen.clone()).unwrap_or("");
            let characters = text.chars().filter(|character| character.is_alphanumeric());
            characters.map(move |character| Look {
                character,
                formats: run.formats,
                address: link.map(|link| link.address.clone()),
            })
        })
    });
    looks.collect()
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
    /// Whether anything is selected, in this section or another one.
    has_selection: bool,
    typed: &'a str,
    /// What goes in place of the selection in code.
    typed_in_code: &'a str,
    /// Whether the cursor is on an empty line of a paragraph, and not on a blank line.
    is_on_line: bool,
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
            has_selection: !before.selection.is_cursor(),
            typed: match command {
                Command::Type(typed) if section == start.section => typed,
                _ => "",
            },
            typed_in_code: match command {
                Command::Type(typed) if section == start.section => typed,
                Command::NewLine | Command::LineBreak if section == start.section => "\n",
                _ => "",
            },
            is_on_line: before.is_on_line,
            cursor: offset(after.selection.head, 0),
            before: old,
            after: new,
        };
        let (before, after) = (view(before, section, mode)?, view(after, section, mode)?);
        match mode {
            ViewMode::Hidden => edit.check_hidden(&before, &after),
            ViewMode::Faded => edit.check_faded(&before, &after),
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
    /// else, so only the words have to stay. A letter in some text has to leave the other blocks as
    /// they are too. Enter can add a list marker or take one away.
    fn check_faded(&self, view: &View, view_after: &View) -> Result<()> {
        let start = self.selected.start;
        let mut selected = self.selected.clone();
        let mut after = source_letters(&self.after);
        if !self.is_deletion() && self.typed.trim().is_empty() {
            let is_symbol = |part: &str| {
                let part = part.trim_start_matches('>');
                let number = part.strip_suffix(['.', ')']).unwrap_or("");
                let is_number = number.bytes().all(|byte| byte.is_ascii_digit());
                matches!(part, "" | "-" | "*" | "+" | "[" | "]" | "[x]" | "[X]")
                    || !number.is_empty() && is_number
            };
            let is_marker = |text: Option<&str>| {
                text.is_some_and(|text| text.split_whitespace().all(is_symbol))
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
        let gone = match self.command {
            Command::Backspace => beside.0.chars().next_back(),
            Command::Delete => beside.1.chars().next(),
            _ => None,
        };
        let is_deleted = self.selected.is_empty() && gone.is_some_and(char::is_alphanumeric);
        let (_, block) = block_at(view, start)?;
        let (_, block_after) = block_at(view_after, self.cursor)?;
        // A letter in the block's own symbols can change what's around it.
        let is_in_text = is_beside_text(block, start) && is_beside_text(block_after, self.cursor);
        if is_in_text && (self.is_letter() || is_deleted) {
            let is_same = is_same_place(block, block_after);
            ensure!(is_same || is_deleted, "typing a letter changed its block");
            if is_same {
                check_elsewhere((view, start), (view_after, self.cursor))?;
            }
        }
        Ok(())
    }

    /// Whether the edit is a letter or digit typed at a cursor.
    fn is_letter(&self) -> bool {
        let is_letter = !self.typed.is_empty() && self.typed.chars().all(char::is_alphanumeric);
        is_letter && self.selected.is_empty()
    }

    /// A letter typed in some text changes nothing but that text.
    fn check_letter(&self, before: &View, after: &View) -> Result<()> {
        check_elsewhere((before, self.selected.start), (after, self.cursor))?;
        let (block, (above, below)) = text_beside(before, self.selected.start)?;
        let (block_after, (above_after, below_after)) = text_beside(after, self.cursor)?;
        let is_same_block = is_same_place(block, block_after);
        ensure!(is_same_block, "typing a letter changed its block");
        // A space at the start of a line, or of one in a quote, shows once a letter is before it.
        let source = self.before.get(self.selected.start..).unwrap_or("");
        let is_space = |text: &str| text.starts_with(char::is_whitespace);
        let is_same_below = match (is_space(below), is_space(below_after)) {
            (false, true) => is_space(source.trim_start_matches('>')),
            (was_space, is_space) => was_space == is_space,
        };
        // Markdown leaves out a space at the start of a block.
        let is_space = |it: &str| !it.trim().is_empty() && it.ends_with(char::is_whitespace);
        let above_after = above_after.strip_suffix(self.typed);
        let is_same_above = above_after.is_some_and(|it| is_space(it) == is_space(above));
        ensure!(
            is_same_above && is_same_below,
            "a typed letter isn't where it was typed"
        );
        Ok(())
    }

    /// A letter typed on a blank line is a paragraph of its own, in what the line is in.
    fn check_own_paragraph(&self, before: &ViewBlock, after: &ViewBlock) -> Result<()> {
        ensure!(
            after.text.trim() == self.typed,
            "a letter typed on a blank line joined the text beside it"
        );
        ensure!(
            after.kind == BlockKind::Paragraph && nesting(before) == nesting(after),
            "a letter typed on a blank line isn't in a paragraph there"
        );
        Ok(())
    }

    fn check_hidden(&self, before: &View, after: &View) -> Result<()> {
        let start = before.screen_position(self.selected.start);
        let mut end = before.screen_position(self.selected.end).block;
        let (first, beside) = text_beside(before, self.selected.start)?;
        let (_, cursor) = block_at(after, self.cursor)?;
        let kept = self.kept(&screen_letters(before), &self.selected, beside);
        if self.is_letter() && first.kind == BlockKind::Blank && !self.is_on_line {
            self.check_own_paragraph(first, cursor)?;
        }

        let is_raw =
            |block: &ViewBlock| matches!(block.kind, BlockKind::Source | BlockKind::Properties);
        let was_text = is_paragraph_or_heading(first);
        let has_words = !first.text.trim().is_empty();
        let is_plain = self.is_letter() && !is_raw(first) && has_words;

        // What's left of raw source can turn into text, and so can whatever refers to a footnote or
        // a definition that goes.
        let touched = before.blocks().range(start.block..=end);
        let mut touched = touched.into_iter().flatten();
        let is_only_spaces = !self.typed.is_empty() && self.typed.trim().is_empty();
        ensure!(
            !is_only_spaces
                || !is_code(cursor)
                || touched.clone().any(|block| is_code(block) || is_raw(block)),
            "a typed space made code"
        );
        if !is_plain
            && (touched.any(is_raw)
                || was_text && is_raw(cursor)
                || footnotes(before) != footnotes(after))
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
            selection_start: (!self.selected.is_empty()).then_some(self.selected.start),
            cursor: nesting(cursor),
        };
        let pairs = self.pairs(kept, screen_letters(after), Compared::Characters)?;
        self.check_blocks(&pairs, &place, before, after)?;
        let touched = before.blocks().range(place.touched);
        let mut touched = touched.into_iter().flatten();
        let becomes_code = was_text && has_words && is_code(cursor) && !touched.any(is_code);
        ensure!(!becomes_code, "some text became code");
        self.check_code(&pairs, before, after)?;
        if is_plain {
            self.check_letter(before, after)?;
        }
        Ok(())
    }

    /// All code keeps its spaces and line breaks, apart from what's selected and typed.
    fn check_code(&self, pairs: &[(Letter, Letter)], before: &View, after: &View) -> Result<()> {
        // A lone carriage return is a line break too.
        let is_same = |old: &str, new: &str| old.replace('\r', "\n") == new.replace('\r', "\n");
        let (first, (above, _)) = text_beside(before, self.selected.start)?;
        let (last, (_, below)) = text_beside(before, self.selected.end)?;
        let edited = first.source.start..=last.source.start;
        for (letter, letter_after) in pairs {
            let (_, block) = block_at(before, letter.source)?;
            let (_, block_after) = block_at(after, letter_after.source)?;
            let is_away = is_code(block) && !edited.contains(&block.source.start);
            ensure!(
                !is_away || is_same(&block.text, &block_after.text),
                "some code away from the edit changed: {:?} became {:?}",
                block.text,
                block_after.text
            );
        }
        let (_, cursor) = block_at(after, self.cursor)?;
        if !is_code(first) || first.source != last.source {
            return Ok(());
        }
        // Code without any text left can go, unless something is typed at a cursor in it.
        let is_replaced =
            above.is_empty() && below.is_empty() && (self.is_deletion() || self.has_selection);
        // An empty line below code that nothing closes isn't always part of it.
        let is_below = cursor.kind == BlockKind::Blank && below.trim().is_empty();
        ensure!(
            is_code(cursor) || is_replaced || is_below,
            "an edit in some code took the cursor out of it"
        );
        if !is_code(cursor) || cursor.text.is_empty() {
            return Ok(());
        }
        let mut wanted = vec![[above, self.typed_in_code, below].concat()];
        if self.is_deletion() && self.selected.is_empty() {
            let (mut above, mut below) = (above.graphemes(true), below.graphemes(true));
            if *self.command == Command::Backspace {
                above.next_back();
            } else {
                below.next();
            }
            wanted.push([above.as_str(), below.as_str()].concat());
        }
        // If nothing closes the code, spaces that are alone on its last line don't always show.
        let ends_in_spaces = |text: &str, block: &ViewBlock| {
            let last = text.get(..block.source.end).unwrap_or("");
            let last = last.rsplit(['\n', '\r']).next().unwrap_or("");
            !last.is_empty() && last.trim().is_empty()
        };
        let has_spaces = ends_in_spaces(&self.before, first) || ends_in_spaces(&self.after, cursor);
        let is_same = |old: &str, new: &str| {
            let without_spaces = |text: &str| {
                let (above, last) = text.trim_end().rsplit_once('\n').unwrap_or(("", text));
                (above.to_string(), last.trim().to_string())
            };
            is_same(old, new) || has_spaces && without_spaces(old) == without_spaces(new)
        };
        ensure!(
            wanted.iter().any(|wanted| is_same(wanted, &cursor.text)),
            "the code around the edit changed: {:?} became {:?}",
            first.text,
            cursor.text
        );
        Ok(())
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
            let (links, links_after) = (addresses(block), addresses(block_after));
            let is_same = links.iter().all(|link| links_after.contains(link));
            ensure!(is_same, "a link away from the edit goes somewhere else");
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
    selection_start: Option<usize>,
    /// What the cursor is in afterwards.
    cursor: Vec<ContainerKind>,
}

impl Place<'_> {
    /// Whether a block that the edit doesn't touch stays in its lists and quotes. What's below the
    /// edit in the same item can move out of that with the text, but not out of anything else. In a
    /// quote it leaves only the item, if the item's marker is in the selection.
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
        let is_marker_gone = || {
            let own = block.containers.get(levels..shared).unwrap_or(&[]);
            let is_in_quote = around_after.last() == Some(&ContainerKind::Quote);
            let is_gone = |own: &Container| {
                let is_item = matches!(own.kind, ContainerKind::Item { .. });
                let start = self.selection_start;
                is_item && start.is_some_and(|start| start <= own.source.start)
            };
            is_in_quote && !own.is_empty() && own.iter().all(is_gone)
        };
        is_within(around) && (levels == shared || is_marker_gone())
            || (self.is_joined || levels == shared.min(self.cursor.len()))
                && is_within(&self.cursor)
    }
}

/// The block at a place in the source, and its text on both sides of that.
fn text_beside(view: &View, offset: usize) -> Result<(&ViewBlock, (&str, &str))> {
    let (_, block) = block_at(view, offset)?;
    let place = view.screen_position(offset).offset;
    let beside = block.text.split_at_checked(place);
    Ok((block, beside.context("a place is inside a character")?))
}

/// Whether a place in the source touches some words that aren't symbols, code or raw source, or in
/// a table. A letter beside an edge of a table can add a cell.
fn is_beside_text(block: &ViewBlock, offset: usize) -> bool {
    let is_in_table = nesting(block).contains(&ContainerKind::Table);
    !is_in_table
        && block.runs.iter().any(|run| {
            let text = block.text.get(run.screen.clone()).unwrap_or("");
            let is_beside = (run.source.start..=run.source.end).contains(&offset);
            run.kind == RunKind::Prose && is_beside && !text.trim().is_empty()
        })
}

fn is_paragraph_or_heading(block: &ViewBlock) -> bool {
    matches!(block.kind, BlockKind::Paragraph | BlockKind::Heading(_))
}

fn is_blank(block: &ViewBlock) -> bool {
    block.kind == BlockKind::Blank
}

fn is_code(block: &ViewBlock) -> bool {
    matches!(block.kind, BlockKind::Code { .. })
}

fn is_same_place(block: &ViewBlock, after: &ViewBlock) -> bool {
    block.kind == after.kind && nesting(block) == nesting(after)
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

/// What a block is, and what it's in.
type Shape = (BlockKind, Vec<ContainerKind>);

/// The blocks that aren't blank lines.
fn shapes<'a>(blocks: impl IntoIterator<Item = &'a ViewBlock>) -> Vec<Shape> {
    let blocks = blocks.into_iter();
    let filled = blocks.filter(|block| block.kind != BlockKind::Blank);
    let shapes = filled.map(|block| (block.kind.clone(), nesting(block)));
    shapes.collect()
}

/// Looks for all of the paste, in order and in one place, with the cursor right after it. Its blocks
/// have to be the ones that markdown makes of it alone, apart from the ones that join what's beside
/// them, and the other blocks have to stay. The line breaks at its ends keep it apart from the text
/// beside it. Over a selection, it does what deleting that first does.
///
/// `asked` is the draft that the paste was asked for in, with the selection.
fn check_paste(
    pasted: &str,
    mode: ViewMode,
    asked: &Draft<'_>,
    before: &Draft<'_>,
    after: &Draft<'_>,
) -> Result<()> {
    let own_view = |text: &str| {
        let view = View::new(&Document::new([text]), 0, ViewMode::Hidden);
        view.context("the paste has no view")
    };
    let mut alone = own_view(&without_shared_indentation(pasted))?;
    let is_empty = |block: &ViewBlock| {
        let is_text = is_paragraph_or_heading(block) || is_blank(block);
        is_text && block.text.trim().is_empty()
    };
    if pasted.is_empty() {
        let is_same = has_same_text(before.document, after.document);
        ensure!(is_same, "an empty paste changed the text");
        return Ok(());
    }
    // A dash on its own is text, and spaces are too.
    if !pasted.contains(['\r', '\n']) && alone.blocks().iter().all(is_empty) {
        return check_edit(&Command::Type(pasted.into()), mode, before, after);
    }
    let (start, end) = (before.selection.start(), before.selection.end());
    let old = view(before, start.section, ViewMode::Hidden)?;
    let is_text = |block: &ViewBlock| is_paragraph_or_heading(block) || is_blank(block);
    let own = view(before, start.section, mode)?;
    let (first, block) = block_at(&own, start.offset)?;
    let is_in_source = start.section == end.section
        && !is_text(block)
        && !matches!(block.kind, BlockKind::TableRule | BlockKind::SceneBreak)
        && first == block_at(&own, end.offset)?.0;
    if !before.selection.is_cursor() && !is_in_source {
        let mut result = Ok(());
        // A letter can stay above some code or a table where the cursor would end up in that.
        let delete = [Command::Backspace];
        let type_first = [Command::Type("x".into()), Command::Backspace];
        let whole = [
            (before.selection, &delete[..]),
            (before.selection, &type_first),
        ];
        // The marker of the first of some whole items stays for pasted ones.
        let items = without_marker(before, mode)?.map(|items| (items, &delete[..]));
        for (selection, commands) in whole.into_iter().chain(items) {
            let mut document = before.document.clone();
            let mut viewpoint = Viewpoint::new(&document, selection, mode);
            for command in commands {
                let is_gone = viewpoint.selection().is_cursor() && commands.len() == 1;
                if !is_gone
                    && script::run_limited(command, &mut document, &mut viewpoint)? != Outcome::Done
                {
                    return Ok(());
                }
            }
            let deleted = Draft::new(&document, &viewpoint);
            result = check_paste(pasted, mode, asked, &deleted, after).context("over a selection");
            if result.is_ok() {
                break;
            }
        }
        return result;
    }
    ensure!(
        after.selection.is_cursor() && after.selection.head.section == start.section,
        "the cursor isn't after the paste"
    );
    for section in 0..before.document.section_count() {
        ensure!(
            section == start.section || text(before, section)? == text(after, section)?,
            "a section away from the paste changed"
        );
    }
    // Markdown reads frontmatter only at the start of a section.
    let first_block = alone.blocks().first();
    let is_at_start = first == 0 && text_beside(&own, start.offset)?.1.0.trim().is_empty();
    if first_block.is_some_and(|first| first.kind == BlockKind::Properties) && !is_at_start {
        alone = own_view(&["\n", &without_shared_indentation(pasted)].concat())?;
    }
    let paste = Paste {
        pasted,
        mode,
        asked,
        before,
        after,
        old: &old,
        new: &view(after, start.section, ViewMode::Hidden)?,
        alone: &alone,
    };
    paste.check()
}

/// The same selection in faded mode without the marker of the list item that it starts with.
fn without_marker(draft: &Draft<'_>, mode: ViewMode) -> Result<Option<Selection>> {
    let (start, end) = (draft.selection.start(), draft.selection.end());
    let source = text(draft, start.section)?;
    let rest = source.get(start.offset..).unwrap_or("");
    let marker = rest.trim_start_matches([' ', '\t']);
    let marker = marker.trim_start_matches(|character: char| character.is_ascii_digit());
    let is_item = mode == ViewMode::Faded && marker.starts_with(['-', '*', '+', '.', ')']);
    let content = marker.get(1..).filter(|_| is_item);
    let content = content.map(|content| content.strip_prefix(' ').unwrap_or(content));
    let start = content.map(|content| Position {
        offset: source.len() - content.len(),
        ..start
    });
    Ok(start.filter(|start| *start <= end).map(|start| Selection {
        anchor: start,
        head: end,
    }))
}

fn without_shared_indentation(text: &str) -> String {
    let lines = || text.lines().filter(|line| !line.trim().is_empty());
    let width = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let shared = lines().map(width).min().unwrap_or(0);
    let lines = text.lines();
    let lines = lines.map(|line| line.get(shared..).unwrap_or(""));
    lines.collect::<Vec<_>>().join("\n")
}

/// A paste with what a draft defines for the links and footnotes in it, and the paste's letters.
fn with_definitions(pasted: &str, draft: &View) -> Result<(View, Vec<Letter>)> {
    let blocks = draft.blocks().iter();
    let definitions = blocks.filter(|block| block.kind == BlockKind::Source);
    let definitions = definitions.map(|block| block.text.clone());
    let containers = draft.blocks().iter().flat_map(|block| &block.containers);
    let notes = containers.filter_map(|container| match &container.kind {
        ContainerKind::Footnote { label } => Some(format!("[^{label}]: x")),
        _ => None,
    });
    let definitions: Vec<String> = definitions.chain(notes).collect();
    let defined = format!("{pasted}\n\n{}", definitions.join("\n\n"));
    let defined = View::new(&Document::new([defined.as_str()]), 0, ViewMode::Hidden);
    let defined = defined.context("the paste has no view")?;
    let mut letters = screen_letters(&defined);
    letters.retain(|letter| letter.source < pasted.len());
    Ok((defined, letters))
}

/// A pasted paragraph has the formatting that a typed letter would get, and its own.
fn check_pasted_formats(pasted: &str, around: Formats, after: &Draft<'_>) -> Result<()> {
    let alone = Document::new([without_shared_indentation(pasted).as_str()]);
    let alone = View::new(&alone, 0, ViewMode::Hidden).context("the paste has no view")?;
    let is_paragraph = matches!(
        shapes(alone.blocks()).as_slice(),
        [(BlockKind::Paragraph, containers)] if containers.is_empty()
    );
    if !is_paragraph || around.contains(Format::Code) {
        return Ok(());
    }
    // Below a blank line, it can be a paragraph of its own.
    let is_apart = pasted.starts_with("\n\n");
    let section = after.selection.head.section;
    let new = view(after, section, ViewMode::Hidden)?;
    let mut new_letters = screen_letters(&new);
    new_letters.retain(|letter| letter.source < after.selection.head.offset);
    let formats =
        |view: &View, offset| Ok::<_, Error>(formats_at(block_at(view, offset)?.1, offset));
    let (alone, pasted) = with_definitions(&without_shared_indentation(pasted), &new)?;
    for (own, letter) in iter::zip(pasted.iter().rev(), new_letters.iter().rev()) {
        let own = formats(&alone, own.source)?;
        let new = formats(&new, letter.source)?;
        let is_right = own.zip(new).is_none_or(|(own, new)| {
            let mut all = Format::ALL.into_iter();
            all.all(|format| {
                let is_around = around.contains(format);
                new.contains(format) == (own.contains(format) || is_around) || is_apart && is_around
            })
        });
        ensure!(
            is_right,
            "pasted text with {own:?} in {around:?} became {new:?}"
        );
    }
    Ok(())
}

/// What's typed after a paste is formatted as it would be without the paste, or is plain in a pasted
/// block that doesn't join the text there. In faded mode it goes in as it is if that's enough.
fn check_next_letters(
    pasted: &str,
    around: Option<Formats>,
    before: &Draft<'_>,
    after: &Draft<'_>,
    viewpoint: &Viewpoint,
) -> Result<()> {
    let (start, end) = (before.selection.start(), before.selection.end());
    let head = after.selection.head;
    let next = typed_formats(after.document, viewpoint)?;
    let is_in_code = around.is_some_and(|around| around.contains(Format::Code));
    let around = if ends_in_own_block(pasted, viewpoint.mode(), before, after)? {
        around.map(|_| Formats::default())
    } else {
        around
    };
    let is_same = around.zip(next).is_none_or(|(around, next)| around == next);
    let had_symbols = has_loose_symbols(before, start)? || has_loose_symbols(before, end)?;
    let has_symbols = had_symbols || has_loose_symbols(after, head)?;
    ensure!(
        is_same || is_in_code || viewpoint.mode() == ViewMode::Faded && has_symbols,
        "what's typed after the paste is {next:?}, and without it {around:?}"
    );
    if viewpoint.mode() == ViewMode::Hidden || had_symbols {
        return Ok(());
    }
    let source = text(after, head.section)?;
    let (above, below) = source
        .split_at_checked(head.offset)
        .context("no such place")?;
    let exact = [above, LETTERS, below].concat();
    let count = |text: &str| text.matches(['*', '_', '~', '`']).count();
    let shown = View::new(&Document::new([exact.as_str()]), 0, ViewMode::Hidden);
    let shown = shown.context("the section has no view")?;
    let end = head.offset + LETTERS.len();
    let put_there = formats_of_letters(&shown, end)?;
    check_own_symbols(pasted, around, below, &shown, end)?;
    let is_enough = around.is_some() && put_there == around;
    if let Some((typed, viewpoint)) = with_letters(after.document, viewpoint)?.filter(|_| is_enough)
    {
        let typed = text(&Draft::new(&typed, &viewpoint), head.section)?;
        ensure!(
            count(&typed) == count(&exact),
            "what's typed after the paste brings symbols that it doesn't need"
        );
    }
    Ok(())
}

/// In faded mode, the cursor goes after the symbols that end the paste's own formatting and link.
/// Letters right before those have what the end of the paste has, and wouldn't without it.
///
/// `shown` is the draft with some letters put in at the cursor, up to `end`, and nothing else.
fn check_own_symbols(
    pasted: &str,
    around: Option<Formats>,
    below: &str,
    shown: &View,
    end: usize,
) -> Result<()> {
    if !below.starts_with(['*', '_', '~', '`', ']', '>']) {
        return Ok(());
    }
    let last_run = |block: &ViewBlock, offset: usize| {
        let mut runs = block.runs.iter();
        let run = runs.rfind(|run| run.source.start < offset && !run.screen.is_empty())?;
        let link = run.link.and_then(|link| block.links.get(link));
        Some((run.formats, link.map(|link| link.address.clone())))
    };
    let alone = Document::new([without_shared_indentation(pasted).as_str()]);
    let alone = View::new(&alone, 0, ViewMode::Hidden).context("the paste has no view")?;
    let own = alone
        .blocks()
        .last()
        .and_then(|block| last_run(block, block.source.end));
    let put_there = last_run(block_at(shown, end)?.1, end);
    let Some(((own, own_link), (formats, link))) = own.zip(put_there) else {
        return Ok(());
    };
    let around = around.unwrap_or_default();
    let mut all = Format::ALL.into_iter();
    let is_inside = all
        .any(|format| own.contains(format) && formats.contains(format) && !around.contains(format));
    // Between `<` and `>`, letters are part of the address.
    let is_in_link = own_link
        .zip(link)
        .is_some_and(|(own, link)| own == link || below.starts_with('>') && link.starts_with(&own));
    ensure!(
        !is_inside && !is_in_link,
        "the cursor is before symbols that end the paste's own formatting or link"
    );
    Ok(())
}

/// Whether a paste ends in a block that doesn't join the draft's text at the cursor.
fn ends_in_own_block(
    pasted: &str,
    mode: ViewMode,
    before: &Draft<'_>,
    after: &Draft<'_>,
) -> Result<bool> {
    let alone = alone(&without_shared_indentation(pasted))?;
    let shapes = shapes(&alone);
    let old = view(before, before.selection.start().section, ViewMode::Hidden)?;
    let (block, (above, _)) = text_beside(&old, before.selection.start().offset)?;
    let is_in_table = matches!(block.kind, BlockKind::TableCell { .. });
    let Some((kind, containers)) = shapes.last().filter(|_| !is_in_table) else {
        return Ok(false);
    };
    if *kind != BlockKind::Paragraph || !containers.is_empty() {
        return Ok(*kind == BlockKind::SceneBreak || alone.iter().any(has_text));
    }
    let head = after.selection.head;
    // In faded mode, symbols after the cursor are some of the text there.
    let new = view(after, head.section, mode)?;
    let (_, (_, tail)) = text_beside(&new, head.offset)?;
    let is_empty = |text: &str| text.trim_matches([' ', '\t', '\n']).is_empty();
    let line_breaks = pasted.replace("\r\n", "\n");
    // Without a selection there's an empty line at the end of the paragraph.
    let is_on_line = above.trim_end_matches([' ', '\t']).ends_with('\n');
    let starts_apart = line_breaks.starts_with("\n\n") && !is_empty(above) && !is_on_line;
    Ok((shapes.len() > 1 || starts_apart) && is_empty(tail))
}

/// The draft with some letters typed at the cursor.
fn with_letters(
    document: &Document,
    viewpoint: &Viewpoint,
) -> Result<Option<(Document, Viewpoint)>> {
    let (mut typed, mut viewpoint) = (document.clone(), viewpoint.clone());
    let outcome = script::run_limited(&Command::Type(LETTERS.into()), &mut typed, &mut viewpoint)?;
    Ok((outcome == Outcome::Done).then_some((typed, viewpoint)))
}

/// The formatting of what's typed, unless it isn't in some text. Beside some letters and symbols,
/// markdown can't end formatting where it should end.
fn typed_formats(document: &Document, viewpoint: &Viewpoint) -> Result<Option<Formats>> {
    let Some((typed, viewpoint)) = with_letters(document, viewpoint)? else {
        return Ok(None);
    };
    let Position { section, offset } = viewpoint.selection().head;
    let typed = view(&Draft::new(&typed, &viewpoint), section, ViewMode::Hidden)?;
    formats_of_letters(&typed, offset)
}

/// The formatting of the letters before a place, if all of them have the same.
fn formats_of_letters(view: &View, offset: usize) -> Result<Option<Formats>> {
    let (_, block) = block_at(view, offset)?;
    let [first, last] = [LETTERS.len(), 1].map(|length| {
        let letter = offset.checked_sub(length)?;
        formats_at(block, letter)
    });
    Ok(last.filter(|_| first == last && is_paragraph_or_heading(block)))
}

/// A paste at a cursor, or over a part of one block that can't hold formatting.
struct Paste<'a> {
    pasted: &'a str,
    mode: ViewMode,
    /// The draft before the paste.
    asked: &'a Draft<'a>,
    /// The same without what was selected.
    before: &'a Draft<'a>,
    after: &'a Draft<'a>,
    old: &'a View,
    new: &'a View,
    /// What markdown makes of the pasted text alone.
    alone: &'a View,
}

impl Paste<'_> {
    fn check(&self) -> Result<()> {
        if self.alone.blocks().iter().all(is_blank) && self.line_breaks()? == [0, 0] {
            if has_same_text(self.before.document, self.after.document) {
                return Ok(());
            }
            let (_, block) = block_at(self.old, self.before.selection.head.offset)?;
            let is_text = is_paragraph_or_heading(block) || is_blank(block);
            ensure!(!is_text, "only line breaks changed the text");
        }
        if self.mode == ViewMode::Faded {
            return self.check_in_source();
        }
        self.check_letters()?;
        let offset = self.before.selection.head.offset;
        let (index, block) = block_at(self.old, offset)?;
        let is_text = is_paragraph_or_heading(block) || is_blank(block);
        let formats = formats_at(block, offset);
        let is_in_code = formats.is_some_and(|formats| formats.contains(Format::Code));
        let pasted = shapes(self.alone.blocks());
        let actual = shapes(self.new.blocks());
        let [blocks_above, blocks_below] = around(self.old, offset)?;
        let (above, below) = (shapes(blocks_above), shapes(blocks_below.clone()));
        // A tag that starts a line is raw HTML.
        let source = text(self.before, self.before.selection.head.section)?;
        let rest = first_line(source.get(offset..).unwrap_or(""));
        let is_tag = matches!(alone(rest)?.as_slice(), [tag] if tag.kind == BlockKind::Source);
        if block.kind == BlockKind::Source || is_tag {
            return Ok(());
        }
        let mut wanted = Vec::new();
        if self.before.is_on_line {
            let beside = [index.checked_sub(1), Some(index + 1)].map(|beside| {
                let beside = beside.and_then(|beside| self.old.blocks().get(beside));
                beside.filter(|beside| !is_blank(beside))
            });
            let is_split = matches!(
                beside,
                [Some(above), Some(below)] if above.containers == below.containers
            );
            let below = below.get(usize::from(is_split)..).unwrap_or_default();
            wanted.push([&above, below].concat());
        }
        let is_in_code = is_in_code || self.is_put_in_code()?;
        if !is_text || is_in_code || self.is_paragraph()? {
            wanted.push(self.shapes_after_typing(self.asked, block)?);
        }
        let own = shapes(slice::from_ref(block));
        let middles = if is_text {
            self.joined(&pasted, &own)?
        } else {
            let nest = nesting(block);
            let within = pasted
                .iter()
                .map(|(kind, containers)| (kind.clone(), [nest.as_slice(), containers].concat()));
            let pasted: Vec<Shape> = within.collect();
            let beside = [[pasted.clone(), own.clone()], [own, pasted]];
            beside.map(|shapes| shapes.concat()).to_vec()
        };
        // What's nested in a task goes along with the text to a new one, which isn't done. An empty
        // task has no box once it holds another block.
        let item = block.containers.last();
        let filled = blocks_below.filter(|block| !is_blank(block));
        let is_nested =
            |block: &&ViewBlock| item.is_some_and(|item| block.containers.contains(item));
        let nested = filled.take_while(is_nested).count();
        let with_box = |new: Option<bool>| {
            let mut shapes = below.clone();
            for (_, containers) in shapes.iter_mut().take(nested) {
                let last = block.containers.len().checked_sub(1);
                if let Some(ContainerKind::Item { done, .. }) =
                    last.and_then(|last| containers.get_mut(last))
                {
                    *done = done.and(new);
                }
            }
            shapes
        };
        for below in [below.clone(), with_box(None), with_box(Some(false))] {
            let middles = middles.iter();
            wanted.extend(middles.map(|middle| [above.as_slice(), middle, &below].concat()));
        }
        ensure!(
            wanted.contains(&actual),
            "the blocks should be {wanted:?}, but they are {actual:?}"
        );
        Ok(())
    }

    /// Both modes give the same blocks where hidden mode has the place too, unless what's left of a
    /// line on one side of the cursor starts a block of its own.
    fn check_in_source(&self) -> Result<()> {
        if is_only_in_source(self.before)? {
            return Ok(());
        }
        if self.is_paragraph()? {
            let mut typed = self.asked.document.clone();
            let mut viewpoint = Viewpoint::new(&typed, self.asked.selection, self.mode);
            let is_line_break = self.alone.blocks().iter().all(is_blank);
            let command = if is_line_break {
                Command::LineBreak
            } else {
                Command::Type(self.pasted.into())
            };
            let outcome = script::run_limited(&command, &mut typed, &mut viewpoint)?;
            if outcome == Outcome::Done
                && has_same_text(&typed, self.after.document)
                && viewpoint.selection() == self.after.selection
            {
                return Ok(());
            }
        }
        let Position { section, offset } = self.before.selection.head;
        let source = text(self.before, section)?;
        let (above, below) = source.split_at_checked(offset).context("no such place")?;
        let (_, block) = block_at(self.old, offset)?;
        // An empty link shows its address until it has text.
        if above.ends_with('[') && below.starts_with(']') {
            return Ok(());
        }
        let start = block.runs.first().map_or(offset, |run| run.source.start);
        let start = start.min(offset);
        let is_filled = |line: &&str| !line.trim().is_empty();
        let first = first_line(below);
        let is_line_end = first.trim().is_empty();
        let lines = below.lines().skip(usize::from(is_line_end));
        let below = lines.take_while(is_filled).collect::<Vec<_>>().join("\n");
        let above = above.get(start..).unwrap_or("");
        // The symbols that end some formatting go along with that.
        let after_symbols = |count| {
            let is_symbols = below
                .bytes()
                .take(count)
                .all(|own| matches!(own, b'*' | b'_'));
            let after = below.get(count..).filter(|_| is_symbols);
            (after.unwrap_or("").to_string(), true)
        };
        let parts = [
            after_symbols(1),
            after_symbols(2),
            (above.to_string(), true),
            (above.strip_suffix(['*', '_']).unwrap_or("").into(), true),
            (format!("{above}x"), true),
            (format!("x{below}"), false),
            (below, is_line_end),
        ];
        let without_marks = |part: &str, is_from_start: bool| {
            let lines = part.lines().enumerate();
            let lines = lines.map(|(index, line)| {
                let is_whole = index > 0 || is_from_start;
                line.trim_start_matches(|own| matches!(own, ' ' | '\t') || is_whole && own == '>')
            });
            lines.collect::<Vec<_>>().join("\n")
        };
        let is_text = |block: &ViewBlock| {
            let is_paragraph = matches!(block.kind, BlockKind::Paragraph | BlockKind::Blank);
            is_paragraph && block.containers.is_empty()
        };
        for (part, is_from_start) in parts {
            if !alone(&without_marks(&part, is_from_start))?
                .iter()
                .all(is_text)
            {
                return Ok(());
            }
        }
        self.check_letters()?;
        let has_line_below = matches!(block.kind, BlockKind::Heading(_))
            && !source.get(block.source.clone()).unwrap_or("").contains('#');
        // A pipe can make a row of its line.
        let has_pipe = [above, first].iter().any(|line| line.contains('|'));
        if self.before.is_on_line || has_line_below || has_pipe {
            return Ok(());
        }
        let actual = shapes(self.new.blocks());
        let own = view(self.before, section, ViewMode::Faded)?;
        let (_, own) = block_at(&own, offset)?;
        if matches!(own.kind, BlockKind::TableCell { .. } | BlockKind::TableRule) {
            let others = |shapes: &[Shape]| {
                let is_other = |shape: &&Shape| !shape.1.contains(&ContainerKind::Table);
                shapes.iter().filter(is_other).cloned().collect::<Vec<_>>()
            };
            ensure!(
                others(&actual) == others(&shapes(self.old.blocks())),
                "the blocks around a table changed: {actual:?}"
            );
            return Ok(());
        }
        if (is_code(block) || self.is_put_in_code()?) && actual == shapes(self.old.blocks()) {
            return Ok(());
        }
        // Indented code without text is blank lines.
        let others = self.old.blocks().iter();
        let others = others.filter(|other| other.source != block.source);
        let others: Vec<ViewBlock> = others.cloned().collect();
        let is_only_spaces = is_code(block) && self.alone.blocks().iter().all(is_blank);
        if is_only_spaces && actual == shapes(&others) {
            return Ok(());
        }
        if self.is_paragraph()? {
            let wanted = self.shapes_after_typing(self.asked, block)?;
            if wanted == actual {
                return Ok(());
            }
            // Line breaks can keep it apart from what's left of a selection.
            ensure!(
                self.pasted.contains(['\r', '\n']) && !self.asked.selection.is_cursor(),
                "the blocks should be {wanted:?} as after typing, but they are {actual:?}"
            );
            if self.shapes_after_typing(self.before, block)? == actual {
                return Ok(());
            }
        }
        let mut hidden = self.before.document.clone();
        let mut viewpoint = Viewpoint::new(&hidden, self.before.selection, ViewMode::Hidden);
        let outcome = script::run_limited(
            &Command::Paste(self.pasted.into()),
            &mut hidden,
            &mut viewpoint,
        )?;
        ensure!(outcome == Outcome::Done, "hidden mode can't paste it there");
        let hidden = view(&Draft::new(&hidden, &viewpoint), section, ViewMode::Hidden)?;
        let wanted = shapes(hidden.blocks());
        ensure!(
            wanted == actual,
            "the blocks should be {wanted:?} as in hidden mode, but they are {actual:?}"
        );
        Ok(())
    }

    /// Whether all of the paste goes in the block with the cursor.
    fn is_paragraph(&self) -> Result<bool> {
        let shapes = shapes(self.alone.blocks());
        let is_paragraph = match shapes.as_slice() {
            [] => true,
            [(kind, containers)] => *kind == BlockKind::Paragraph && containers.is_empty(),
            _ => false,
        };
        Ok(is_paragraph && self.line_breaks()?.iter().all(|count| *count < 2))
    }

    /// How many line breaks are at each end of the paste that has text beside it in the block with
    /// the cursor. Only line breaks are all at one end.
    fn line_breaks(&self) -> Result<[usize; 2]> {
        let (block, (head, tail)) = text_beside(self.old, self.before.selection.head.offset)?;
        if is_code(block) || matches!(block.kind, BlockKind::Properties | BlockKind::Source) {
            return Ok([0, 0]);
        }
        let is_space = |character| matches!(character, ' ' | '\t');
        let (head, tail) = (
            head.trim_end_matches(is_space),
            tail.trim_start_matches(is_space),
        );
        let pasted = self.pasted.replace("\r\n", "\n").replace('\r', "\n");
        let text = pasted.trim_matches([' ', '\t', '\n']);
        // One line break beside another adds nothing.
        let count = |space: &str, beside: &str, has_break: bool| {
            let is_empty = beside.trim_matches([' ', '\t', '\n']).is_empty();
            let count = if is_empty {
                0
            } else {
                space.matches('\n').count()
            };
            if has_break && count == 1 { 0 } else { count }
        };
        let above = |space| count(space, head, head.ends_with('\n'));
        let below = |space| count(space, tail, tail.starts_with('\n'));
        if text.is_empty() {
            return Ok([above(&pasted).min(below(&pasted)), 0]);
        }
        let (before, after) = pasted.split_once(text).unwrap_or_default();
        Ok([above(before), below(after)])
    }

    /// The blocks with a letter in place of the paste. A line without text has nothing for faded
    /// mode to leave alone, so both modes do the same there.
    fn shapes_after_typing(&self, draft: &Draft<'_>, block: &ViewBlock) -> Result<Vec<Shape>> {
        let mode = if has_text(block) || !draft.selection.is_cursor() {
            self.mode
        } else {
            ViewMode::Hidden
        };
        let mut typed = draft.document.clone();
        let mut viewpoint = Viewpoint::new(&typed, draft.selection, mode);
        let outcome = script::run_limited(&Command::Type("x".into()), &mut typed, &mut viewpoint)?;
        ensure!(outcome == Outcome::Done, "nothing can be typed there");
        let section = draft.selection.start().section;
        let typed = view(&Draft::new(&typed, &viewpoint), section, ViewMode::Hidden)?;
        Ok(shapes(typed.blocks()))
    }

    /// Whether the paste is in inline code, which can only have one line.
    fn is_put_in_code(&self) -> Result<bool> {
        let offset = self.after.selection.head.offset;
        let (_, block) = block_at(self.new, offset)?;
        let formats = offset
            .checked_sub(1)
            .and_then(|last| formats_at(block, last));
        Ok(formats.is_some_and(|formats| formats.contains(Format::Code)))
    }

    /// Whether a block is a blank line of a list item, with more of that below.
    fn is_inside_item(&self, block: &ViewBlock) -> bool {
        let blocks = self.old.blocks();
        let index = blocks.partition_point(|other| other.source.start < block.source.start);
        let mut above = blocks.iter().take(index);
        let mut below = blocks.iter().skip(index + 1);
        let has_item = |other: Option<&ViewBlock>| {
            let item = block.containers.last();
            other.is_some_and(|other| item.is_some_and(|item| other.containers.contains(item)))
        };
        let is_filled = |other: &&ViewBlock| !is_blank(other);
        !has_text(block) && has_item(above.rfind(is_filled)) && has_item(below.find(is_filled))
    }

    /// Whether all items of a list were selected, so that only the first is left, without text.
    fn is_whole_list(&self, block: &ViewBlock) -> Result<bool> {
        let depth = block.containers.len().saturating_sub(1);
        let item = block.containers.get(depth).filter(|item| is_item(item));
        let Some(item) = item.filter(|item| block.source.start <= item.source.start) else {
            return Ok(false);
        };
        let start = self.asked.selection.start();
        let asked = view(self.asked, start.section, ViewMode::Hidden)?;
        let end = self.asked.selection.end();
        let is_text = |letter: &Letter| {
            let is_before_end = start.section < end.section || letter.source < end.offset;
            start.offset <= letter.source && is_before_end
        };
        let is_in_list = |other: &ViewBlock| {
            let own = other.containers.get(depth).filter(|own| is_item(own));
            let is_beside = other.containers.get(..depth) == block.containers.get(..depth);
            let same_kind = nesting(other)
                .get(depth)
                .zip(nesting(block).get(depth))
                .is_some_and(|pair| match pair {
                    (
                        ContainerKind::Item { number, .. },
                        ContainerKind::Item { number: other, .. },
                    ) => number == other,
                    _ => false,
                });
            own.is_some() && is_beside && same_kind
        };
        let blocks = self.old.blocks().iter().filter(|other| !is_blank(other));
        let is_own = |other: &&ViewBlock| other.source.start != block.source.start;
        let blocks: Vec<&ViewBlock> = blocks.filter(is_own).collect();
        let index = blocks.partition_point(|other| other.source.start < block.source.start);
        let (above, below) = blocks.split_at_checked(index).unwrap_or_default();
        let is_alone = !above.last().is_some_and(|above| is_in_list(above))
            && !below.first().is_some_and(|below| is_in_list(below));
        Ok(is_alone
            && !has_text(block)
            && !blocks.iter().any(|other| other.containers.contains(item))
            && screen_letters(&asked).iter().any(is_text))
    }

    /// What can come of the block with the cursor and the pasted ones.
    fn joined(&self, pasted: &[Shape], own: &[Shape]) -> Result<Vec<Vec<Shape>>> {
        let (block, (head, tail)) = text_beside(self.old, self.before.selection.head.offset)?;
        let is_empty = |text: &str| text.trim_matches([' ', '\t', '\n']).is_empty();
        let (has_head, has_tail) = (!is_empty(head), !is_empty(tail));
        let [starts_apart, ends_apart] = self.line_breaks()?.map(|count| count > 1);
        let nest = nesting(block);
        let within = |containers: &[ContainerKind], shape: &Shape| {
            (shape.0.clone(), [containers, &shape.1].concat())
        };
        let is_item = |kind: &ContainerKind| matches!(kind, ContainerKind::Item { .. });
        let is_quote = |kind: &ContainerKind| *kind == ContainerKind::Quote;
        let mut wanted = Vec::new();

        let paragraph = (BlockKind::Paragraph, nest.clone());
        if pasted.is_empty() {
            let mut shapes = own.to_vec();
            shapes.extend(starts_apart.then_some(paragraph));
            return Ok(vec![shapes]);
        }
        let mut outer = nest.clone();
        let innermost = outer.pop();
        let starts_list = pasted
            .first()
            .is_some_and(|(_, own)| own.first().is_some_and(is_item));
        if let Some(ContainerKind::Item { number, done }) = innermost.clone()
            && starts_list
            && !self.is_inside_item(block)
        {
            let is_new_list = self.is_whole_list(block)?;
            let is_in_list = |shape: &&Shape| shape.1.first().is_some_and(is_item);
            let count = pasted.iter().take_while(is_in_list).count();
            let mut shapes = if has_head { own.to_vec() } else { Vec::new() };
            shapes.extend(pasted.iter().enumerate().map(|(index, (kind, own))| {
                let mut own = own.clone();
                if let Some(ContainerKind::Item { number: other, .. }) =
                    own.first_mut().filter(|_| index < count && !is_new_list)
                {
                    *other = number;
                }
                within(&outer, &(kind.clone(), own))
            }));
            if has_tail && has_head {
                let next = ContainerKind::Item {
                    number,
                    done: done.map(|_| false),
                };
                shapes.push((BlockKind::Paragraph, [outer.as_slice(), &[next]].concat()));
            } else if has_tail {
                shapes.extend(own.iter().cloned());
            }
            if matches!(block.kind, BlockKind::Heading(_)) && !has_head {
                wanted.push([own, &shapes].concat());
            }
            wanted.push(shapes);
            return Ok(wanted);
        }

        // Items after some text go below the item that the text joins, in the same list.
        if let Some(ContainerKind::Item { number, done }) = innermost.clone()
            && let Some((first, items)) = pasted.split_first()
            && has_head
            && !items.is_empty()
            && *first == (BlockKind::Paragraph, Vec::new())
            && items
                .iter()
                .all(|(_, own)| own.first().is_some_and(is_item))
        {
            let mut shapes = own.to_vec();
            shapes.extend(starts_apart.then(|| paragraph.clone()));
            shapes.extend(items.iter().map(|(kind, own)| {
                let mut own = own.clone();
                if let Some(ContainerKind::Item { number: other, .. }) = own.first_mut() {
                    *other = number;
                }
                within(&outer, &(kind.clone(), own))
            }));
            if has_tail {
                let done = done.map(|_| false);
                let next = ContainerKind::Item { number, done };
                shapes.push((BlockKind::Paragraph, [outer.as_slice(), &[next]].concat()));
            }
            return Ok(vec![shapes]);
        }

        let is_in_quote = innermost.as_ref().is_some_and(is_quote);
        let mut shapes = pasted.to_vec();
        let mut can_join = vec![true; shapes.len()];
        for (shape, can_join) in iter::zip(&mut shapes, &mut can_join) {
            if is_in_quote && shape.1.first().is_some_and(is_quote) {
                shape.1.remove(0);
                *can_join = false;
            }
            *can_join &= shape.0 == BlockKind::Paragraph && shape.1.is_empty();
            *shape = within(&nest, shape);
        }
        let (first, last) = (
            can_join.first() == Some(&true) && !starts_apart,
            can_join.last() == Some(&true) && !ends_apart,
        );
        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        if is_heading && !has_head && ends_apart {
            return Ok(vec![[&shapes, own].concat()]);
        }
        let mut joined = shapes.clone();
        let own = own.first().unwrap_or(&paragraph);
        if let Some(shape) = joined.first_mut().filter(|_| first) {
            shape.clone_from(own);
        } else if has_head {
            joined.insert(0, own.clone());
        }
        let starts_with_own = has_head || first;
        if has_tail && !(last && (shapes.len() > 1 || !first)) {
            joined.push(if starts_with_own {
                paragraph.clone()
            } else {
                own.clone()
            });
        } else if has_tail && !starts_with_own && is_heading {
            joined.push(own.clone());
        }
        wanted.push(joined);
        // A dash and a scene break on one line are a scene break, so that takes the place of the item.
        if innermost.as_ref().is_some_and(is_item)
            && pasted
                .first()
                .is_some_and(|shape| shape.0 == BlockKind::SceneBreak)
            && !has_head
            && !has_tail
        {
            let shapes = pasted.iter().map(|shape| within(&outer, shape));
            wanted.push(shapes.collect());
        }
        // An empty task has no box once it holds another block than text, and a task with text stays
        // whole below that.
        if let Some(ContainerKind::Item { done: Some(_), .. }) = &innermost
            && !starts_with_own
        {
            let mut plain = nest.clone();
            if let Some(ContainerKind::Item { done, .. }) = plain.last_mut() {
                *done = None;
            }
            let containers = if has_tail { &outer } else { &plain };
            let mut shapes: Vec<Shape> = pasted
                .iter()
                .map(|shape| within(containers, shape))
                .collect();
            if has_tail {
                if last {
                    shapes.pop();
                }
                shapes.push(own.clone());
            }
            wanted.push(shapes);
        }
        Ok(wanted)
    }

    fn looks_after_typing(&self) -> Result<Vec<Look>> {
        let mut typed = self.before.document.clone();
        let mut viewpoint = Viewpoint::new(&typed, self.before.selection, self.mode);
        let outcome = script::run_limited(&Command::Type("x".into()), &mut typed, &mut viewpoint)?;
        ensure!(outcome == Outcome::Done, "nothing can be typed there");
        let section = self.before.selection.head.section;
        let typed = view(&Draft::new(&typed, &viewpoint), section, ViewMode::Hidden)?;
        Ok(looks(&typed))
    }

    /// The draft's own text keeps its formatting and links, and the paste brings its own.
    fn check_looks(
        &self,
        [head, tail]: [usize; 2],
        pasted: Option<&View>,
        is_exact: bool,
    ) -> Result<()> {
        let (old, new) = (looks(self.old), looks(self.new));
        let own = |looks: &[Look]| {
            let below = looks.len().saturating_sub(tail);
            let [above, below] = [looks.get(..head), looks.get(below..)];
            [above.unwrap_or_default(), below.unwrap_or_default()].concat()
        };
        // In faded mode, symbols in the paste can go with ones in the draft that are text.
        let is_shown = |view: &View| {
            let mut blocks = view.blocks().iter();
            blocks
                .any(|block| !is_code(block) && block.text.contains(['*', '_', '~', '`', '[', ']']))
        };
        let has_symbols =
            is_shown(self.alone) || has_loose_symbols(self.before, self.before.selection.head)?;
        if is_exact || !has_symbols {
            let (old, new) = (own(&old), own(&new));
            // The symbols beside the cursor can have another meaning once they're beside a letter, or
            // apart from the text on the other side.
            let gains = |(old, new): (&Look, &Look)| {
                old == new || old.formats == Formats::default() && old.address.is_none()
            };
            let is_right = old == new
                || !is_exact
                    && (iter::zip(&old, &new).all(gains)
                        || own(&self.looks_after_typing()?) == new);
            let change = iter::zip(&old, &new).find(|(old, new)| old != new);
            ensure!(
                is_right,
                "the formatting or links of the draft changed: {change:?}"
            );
        }
        let Some(pasted) = pasted.filter(|_| is_exact || !has_symbols) else {
            return Ok(());
        };
        for (own, new) in iter::zip(looks(pasted), new.iter().skip(head)) {
            let mut formats = Format::ALL.into_iter();
            ensure!(
                formats.all(|format| new.formats.contains(format) || !own.formats.contains(format))
                    && (own.address.is_none() || own.address == new.address),
                "a pasted {own:?} became {new:?}"
            );
        }
        Ok(())
    }

    /// New items in a numbered list are written with the numbers that they show, and so is the item
    /// that the text after the cursor ends up in. In place of an item, or before its text, they go
    /// on from the number that was written there.
    fn check_numbers(&self) -> Result<()> {
        let cursor = self.before.selection.head;
        let (block, (head, tail)) = text_beside(self.old, cursor.offset)?;
        let Some(depth) = block.containers.len().checked_sub(1) else {
            return Ok(());
        };
        let own = block.containers.get(depth);
        let is_numbered = own.is_some_and(
            |own| matches!(own.kind, ContainerKind::Item { number, .. } if number.is_some()),
        );
        let pasted = items_at(self.alone, 0);
        let brings_only_items = self
            .alone
            .blocks()
            .iter()
            .all(|block| is_blank(block) || block.containers.first().is_some_and(is_item));
        let is_apart = self.is_inside_item(block) || self.is_whole_list(block)?;
        let is_exact = is_code(block) || block.kind == BlockKind::Source;
        if !is_numbered || pasted.is_empty() || !brings_only_items || is_apart || is_exact {
            return Ok(());
        }
        let is_above = |start: &&usize| own.is_some_and(|own| **start < own.source.start);
        let above = items_at(self.old, depth).keys().filter(is_above).count();
        let has_head = !head.trim().is_empty();
        let is_split = has_head && !tail.trim().is_empty() && !tail.starts_with('\n');
        let count = pasted.len() + usize::from(is_split);
        let source = text(self.after, cursor.section)?;
        let items = items_at(self.new, depth).into_iter();
        let items = items.skip(above + usize::from(has_head)).take(count);
        let numbers = items.map(|(start, shown)| {
            let marker = source.get(start..).unwrap_or("");
            let end = marker.find(|character: char| !character.is_ascii_digit());
            let written: Option<u64> = marker.get(..end.unwrap_or(0))?.parse().ok();
            shown.zip(written)
        });
        let numbers: Vec<Option<(u64, u64)>> = numbers.collect();
        let first = numbers.first().copied().flatten();
        let first = first.filter(|(shown, written)| !has_head || shown == written);
        let is_right = first.is_some_and(|(first_shown, first_written)| {
            let mut numbers = numbers.iter().flatten();
            numbers.all(|(shown, written)| shown + first_written == written + first_shown)
        });
        ensure!(
            is_right && numbers.iter().all(Option::is_some),
            "new items show and are written with the numbers {numbers:?}"
        );
        Ok(())
    }

    fn check_letters(&self) -> Result<()> {
        let (start, end) = (self.before.selection.start(), self.before.selection.end());
        let cursor = self.after.selection.head.offset;
        // Symbols in a paste can get another meaning beside the ones in the draft in faded mode, and
        // so can the ones that start blocks in a table's cell.
        let (_, block) = block_at(self.old, start.offset)?;
        let is_exact = self.mode == ViewMode::Hidden
            && (is_paragraph_or_heading(block) || is_blank(block) || is_code(block));
        let own = |letters| if is_exact { letters } else { words(letters) };
        // Hidden mode's cursor can be before the symbols that end a link, which show in raw source.
        let is_source = block.kind == BlockKind::Source;
        let [old, new] = if is_source {
            let source = |draft| Ok::<_, Error>(source_letters(&text(draft, start.section)?));
            [source(self.before)?, source(self.after)?]
        } else {
            [screen_letters(self.old), screen_letters(self.new)]
        };
        let (old, new) = (own(old), own(new));
        let place =
            |letters: &[Letter], offset| letters.partition_point(|letter| letter.source < offset);
        let head = old.get(..place(&old, start.offset)).unwrap_or_default();
        let tail = old.get(place(&old, end.offset)..).unwrap_or_default();
        let (defined, defined_letters) = with_definitions(self.pasted, self.old)?;
        let ways = [
            (Some(self.alone), own(screen_letters(self.alone))),
            (Some(&defined), own(defined_letters)),
            (None, own(source_letters(self.pasted))),
        ];
        let found = ways.iter().find(|(_, pasted)| {
            let pasted = pasted.as_slice();
            let wanted = [head, pasted, tail].concat();
            let edges = [head.len(), head.len() + pasted.len()];
            let is_same = |(index, (wanted, new)): (usize, (&Letter, &Letter))| {
                wanted.character == new.character
                    && (wanted.is_apart == new.is_apart || edges.contains(&index))
            };
            wanted.len() == new.len()
                && iter::zip(&wanted, &new).enumerate().all(is_same)
                && (is_source || place(&new, cursor) == head.len() + pasted.len())
        });
        let Some((view, pasted)) = found else {
            bail!(
                "{:?} and {:?} with the paste in between became {:?}, or the cursor isn't after it",
                shown(head),
                shown(tail),
                shown(&new)
            );
        };
        let is_space = [' ', '\t', '\r', '\n'];
        for (is_apart, index) in [
            (self.pasted.starts_with(is_space), head.len()),
            (self.pasted.ends_with(is_space), head.len() + pasted.len()),
        ] {
            let letter = new.get(index);
            ensure!(
                !is_apart || letter.is_none_or(|letter| letter.is_apart),
                "the paste joins a word that it has a space or line break beside"
            );
        }
        if is_source {
            return Ok(());
        }
        let count = |letters: &[Letter]| words(letters.to_vec()).len();
        // Text in code and frontmatter has no formatting.
        let is_formatted = !is_code(block) && block.kind != BlockKind::Properties;
        let view = view.filter(|_| is_formatted);
        self.check_looks([count(head), count(tail)], view, is_exact)?;
        self.check_numbers()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Action;

    /// Checks a script of one command as if the editor had given what the script says.
    fn check_script(script: &str, mode: ViewMode, outcome: Outcome) -> Result<()> {
        with_script(script, |command, before, after| {
            check(command, mode, outcome, before, after)
        })
    }

    fn with_script<T>(
        script: &str,
        run: impl FnOnce(&Command, &Draft<'_>, &Draft<'_>) -> Result<T>,
    ) -> Result<T> {
        let script = script::parse(&format!("title\n\n{script}\n"))?.remove(0);
        let step = &script.steps[0];
        let Action::Run(command) = &step.action else {
            panic!("the script has to run a command");
        };
        let (before, from) = script.before.open()?;
        let (after, to) = step.after.open()?;
        run(
            command,
            &Draft::new(&before, &from),
            &Draft::new(&after, &to),
        )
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
    fn it_accepts_tab_and_shift_tab_that_do_what_they_should() {
        let scripts = [
            "- one\n- two⟦⟧\n> edit.indent\n- one\n  - two⟦⟧",
            "- one\n- ⟦⟧\n> edit.indent\n- one\n\n  - ⟦⟧",
            "- one⟦⟧\n- two\n> edit.indent\n- one⟦⟧\n- two",
            "- one\n  - two⟦⟧\n  - three\n> edit.outdent\n- one\n- two⟦⟧\n  - three",
            "- [ ] one\n  - two⟦⟧\n\n  three\n> edit.outdent\n- [ ] one\n- two⟦⟧\n\n  three",
            "⟦⟧one\n> edit.indent\n⟨U+2003⟩⟦⟧one",
            "⟨U+2003⟩⟦⟧one\n> edit.outdent\n⟦⟧one",
            "on⟦⟧e\n> edit.indent\non⟦⟧e",
            "one\n⟦⟧\ntwo\n> edit.indent\none\n\n⟨U+2003⟩⟦⟧\n\ntwo",
            "⟦⟧one\n> edit.type \"⟨U+0009⟩\"\n⟨U+2003⟩⟦⟧one",
            "```\n⟦⟧one\n```\n> edit.indent\n```\n⟨U+0009⟩⟦⟧one\n```",
            "# one⟦⟧\n> edit.indent\n# one⟦⟧",
        ];
        check_all(ViewMode::Hidden, &scripts, None);
        check_all(ViewMode::Faded, &scripts[..9], None);
    }

    #[test]
    fn it_notices_tab_and_shift_tab_that_do_something_else() {
        for (script, error) in [
            (
                "- one\n- two⟦⟧\n> edit.indent\n- one\n- two⟦⟧",
                "list items instead of 2",
            ),
            (
                "- one\n  - two\n- three⟦⟧\n> edit.indent\n- one\n  - two\n    - three⟦⟧",
                "list items instead of 2",
            ),
            (
                "- one\n  - two⟦⟧\n- three\n> edit.outdent\n- one\n- two⟦⟧\n  - three",
                "list items instead of 1",
            ),
            (
                "- one\n  - two⟦⟧\n  -\n> edit.outdent\n- one\n- two⟦⟧\n- -",
                "an item without text was added",
            ),
            (
                "- one\n- two⟦⟧\n> edit.indent\n- one\n  - tw⟦⟧",
                "the words are different",
            ),
            (
                "- one\n- two⟦⟧\n> edit.indent\n- one\n  - t⟦⟧wo",
                "the selection isn't at the same letters",
            ),
            (
                "- one\n- [ ] two⟦⟧\n> edit.indent\n- one\n  - two⟦⟧",
                "a check box changed",
            ),
            (
                "1. one\n   1. two⟦⟧\n   2. three\n> edit.outdent\n1. one\n2. two⟦⟧\n\n   2. three",
                "a nested list starts at 2",
            ),
            (
                "> - one\n>   - two⟦⟧\n> edit.outdent\n> - one\n\n- two⟦⟧",
                "a block left a quote",
            ),
            (
                "⟦⟧one\n> edit.indent\n⟦⟧one",
                "a paragraph has 0 indents instead of 1",
            ),
            (
                "⟦⟧one\n\ntwo\n> edit.indent\n⟨U+2003⟩⟦⟧one\n\n⟨U+2003⟩two",
                "a paragraph has 1 indents instead of 0",
            ),
            (
                "⟦⟧one\n> edit.indent\n⟨U+0009⟩⟦⟧one",
                "a block became another",
            ),
            (
                "one\n⟦⟧\ntwo\n> edit.indent\none\n⟨U+2003⟩⟦⟧\ntwo",
                "isn't a paragraph of its own",
            ),
        ] {
            check_all(ViewMode::Hidden, &[script], Some(error));
        }
    }

    #[test]
    fn it_notices_a_typed_space_that_makes_code() {
        let script = "   ⟦⟧one\n> edit.type \" \"\n    ⟦⟧one";
        check_all(ViewMode::Hidden, &[script], Some("a typed space made code"));
    }

    fn check_enter(script: &str) -> Result<()> {
        with_script(script, |_, before, after| {
            let viewpoint = Viewpoint::new(before.document, before.selection, ViewMode::Faded);
            check_faded_enter(before.document.clone(), viewpoint, after)
        })
    }

    #[test]
    fn it_accepts_enter_in_faded_mode_that_does_the_same_as_in_hidden_mode() {
        for script in [
            "- one⟦⟧\n> edit.new_line\n- one\n- ⟦⟧",
            "2. ⟦⟧\n> edit.new_line\n⟦⟧",
            "**on⟦⟧e**\n> edit.new_line\n**on**\n\n⟦⟧**e**",
            "on⟦e\n\ntw⟧o\n> edit.new_line\non\n\n⟦⟧o",
            "*⟦⟧*one**\n> edit.new_line\n*\n⟦⟧*one**",
            "> | a |⟦⟧\n> edit.new_line\n> | a |\n> ⟦⟧",
            "---\ntitle: One⟦⟧\n> edit.new_line\n---\ntitle: One\n⟦⟧",
            "one⟦⟧## two\n> edit.new_line\none\n\n⟦⟧## two",
            "one⟦⟧\n1986. two\n> edit.new_line\none\n\n⟦⟧\n\n1986. two",
            "- one\n- two⟦⟧- three\n> edit.new_line\n- one\n- two\n⟦⟧- three",
            "one _tw⟦⟧o_\n> edit.new_line\none _tw_\n\n⟦⟧_o_",
        ] {
            let result = check_enter(script).map_err(|error| error.to_string());
            assert_eq!(result, Ok(()), "{script}");
        }
    }

    #[test]
    fn it_notices_enter_in_faded_mode_that_does_something_else_than_in_hidden_mode() {
        for script in [
            "on⟦⟧e\n> edit.new_line\non\n⟦⟧e",
            "- one\n- ⟦⟧\n> edit.new_line\n- one\n⟦⟧",
            "> one⟦⟧\n> edit.new_line\n> one\n> ⟦⟧",
            "> one\n>\n> ⟦⟧\n> edit.new_line\n> one\n>\n⟦⟧",
            "one\n\n⟦⟧two\n> edit.new_line\none\n\n⟦⟧\n\ntwo",
            "on⟦e tw⟧o\n> edit.new_line\non\n⟦⟧o",
            "one\n\n---⟦⟧\n> edit.new_line\none\n\n---\n⟦⟧",
            "---\n\none⟦⟧\n> edit.new_line\n---\n\none\n⟦⟧",
            "| a ⟦⟧|\n> edit.new_line\n| a \n⟦⟧|",
        ] {
            let error = check_enter(script).expect_err(script).to_string();
            assert!(error.contains("than in hidden mode"), "{script}\n{error}");
        }
    }

    #[test]
    fn it_notices_enter_in_faded_mode_that_changes_the_source_or_starts_no_line() {
        for (script, expected) in [
            ("one⟦⟧## two\n> edit.new_line\none\n\n⟦⟧\\## two", "adds \\"),
            (
                "one⟦⟧~~~\ntwo\n> edit.new_line\none\n\n⟦⟧~~~~\ntwo",
                "adds ~~~~",
            ),
            (
                "one _tw⟦⟧o_\n> edit.new_line\none *tw*\n\n⟦⟧*o*",
                "changes more",
            ),
            (
                "one\n\ntwo⟦⟧## three\n> edit.new_line\none\n\n\ntwo\n\n⟦⟧## three",
                "changes more",
            ),
            (
                "one⟦⟧## two\n> edit.new_line\none⟦⟧## two",
                "starts no line",
            ),
        ] {
            let error = check_enter(script).expect_err(script).to_string();
            assert!(error.contains(expected), "{script}\n{error}");
        }
    }

    #[test]
    fn it_notices_enter_in_faded_mode_that_takes_a_block_out_of_what_it_is_in() {
        for script in [
            "- pack⟦⟧ bags\n  - socks\n> edit.new_line\n- pack\n- ⟦⟧ bags\n  - socks",
            "- one\n  ⟦⟧- two\n> edit.new_line\n- one\n  \n⟦⟧- two",
            "> one\n>\n> ⟦⟧## two\n> edit.new_line\n> one\n>\n> \n⟦⟧## two",
            "- one\n\n  ⟦⟧```\n> edit.new_line\n- one\n\n  \n⟦⟧```",
        ] {
            let error = check_enter(script).expect_err(script).to_string();
            let expected = "changes a block away from the cursor";
            assert!(error.contains(expected), "{script}\n{error}");
        }
    }

    #[test]
    fn it_notices_enter_in_faded_mode_that_adds_a_second_marker() {
        for script in [
            "- [ ] a⟦⟧- [ ] b\n> edit.new_line\n- [ ] a\n- [ ] ⟦⟧- [ ] b",
            "- a\n    - b⟦⟧    - c\n> edit.new_line\n- a\n    - b\n    - ⟦⟧    - c",
        ] {
            let error = check_enter(script).expect_err(script).to_string();
            assert!(error.contains("adds a marker before"), "{script}\n{error}");
        }
    }

    #[test]
    fn it_notices_a_quote_mark_beside_the_line_that_leaves_the_quote() {
        let script = "> one\n>\n> ⟦⟧\n> edit.new_line\n> one\n>\n⟦⟧";
        let result = with_script(script, |_, before, after| check_left_quote(before, after));
        let error = result.expect_err(script).to_string();
        assert!(error.contains("a quote mark beside"), "{error}");
    }

    #[test]
    fn it_notices_enter_in_a_table_or_frontmatter_in_faded_mode_that_starts_a_paragraph() {
        for script in [
            "1. | a |⟦⟧\n> edit.new_line\n1. | a |\n⟦⟧",
            "> | a |⟦⟧\n> | - |\n> edit.new_line\n> | a |\n⟦⟧\n> | - |",
            "- | a |\n  | - |\n  | b |⟦⟧\n> edit.new_line\n- | a |\n  | - |\n  | b |\n⟦⟧",
            "| a |⟦⟧\n> edit.new_line\n| a |\n\n⟦⟧",
            "| a |⟦⟧\n| - |\n> edit.new_line\n| a⟦⟧ |\n| - |",
            "- | a |⟦⟧\n> edit.new_line\n- | a |\n- ⟦⟧",
            "---⟦⟧\n> edit.new_line\n---\n\n⟦⟧",
        ] {
            let error = check_enter(script).expect_err(script).to_string();
            assert!(
                error.contains("does more than add a line"),
                "{script}\n{error}"
            );
        }
    }

    #[test]
    fn it_notices_a_letter_after_enter_that_joins_the_text_below_in_faded_mode() {
        for script in [
            "one⟦⟧\ntwo\n> edit.new_line\none\n\n⟦⟧\ntwo",
            "[^1]: one⟦⟧\n\n    two\n> edit.new_line\n[^1]: one\n\n⟦⟧\n\n    two",
        ] {
            let result = with_script(script, |_, _, after| {
                let viewpoint = Viewpoint::new(after.document, after.selection, ViewMode::Hidden);
                check_letter_after_enter(after.document, &viewpoint)
            });
            let error = result.expect_err(script).to_string();
            assert!(error.contains("other blocks"), "{script}\n{error}");
        }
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
        for script in [
            "one ⟦⟧\n> edit.backspace\none ⟦⟧",
            "one ⟦two⟧ three\n> edit.backspace\none ⟦⟧ three",
        ] {
            let result = with_script(script, |backspace, start, after| {
                let mut document = start.document.clone();
                let mut viewpoint = Viewpoint::new(&document, start.selection, ViewMode::Hidden);
                for key in ["f", "o", "u", "r"] {
                    let command = Command::Type(key.into());
                    let outcome = run(&command, &mut document, &mut viewpoint)?;
                    assert_eq!(outcome, Outcome::Done);
                }
                let typed = Draft::new(&document, &viewpoint);
                Ok(check(
                    backspace,
                    ViewMode::Hidden,
                    Outcome::Done,
                    &typed,
                    after,
                ))
            });
            assert!(result?.is_err(), "{script}");
        }
        Ok(())
    }

    #[test]
    fn it_notices_a_letter_that_changes_more_than_its_text() {
        let own = [
            "- one\n  - two⟦⟧\n> edit.type \"x\"\n- one\n- twox⟦⟧",
            "> one⟦⟧\n> edit.type \"x\"\nonex⟦⟧",
            "# one⟦⟧\n> edit.type \"x\"\nonex⟦⟧",
        ];
        check_all(
            ViewMode::Hidden,
            &own,
            Some("typing a letter changed its block"),
        );
        let split = "one⟦⟧\n\ntwo\n> edit.type \"x\"\none\n\nx⟦⟧two";
        check_all(
            ViewMode::Hidden,
            &[split],
            Some("away from the edit changed"),
        );
        let spaces = [
            "one ⟦⟧two\n> edit.type \"x\"\nonex⟦⟧two",
            "one ⟦⟧two\n> edit.type \"x\"\none x⟦⟧ two",
            "one⟦⟧ two\n> edit.type \"x\"\nonex⟦⟧two",
        ];
        check_all(ViewMode::Hidden, &spaces, Some("isn't where it was typed"));
        let scripts = [
            "one⟦⟧\n\n- two\n  - three\n> edit.type \"x\"\nonex⟦⟧\n\n- two\n- three",
            "one⟦⟧\n\n# two\n> edit.type \"x\"\nonex⟦⟧\n\ntwo",
            "one⟦⟧\n\n**two**\n> edit.type \"x\"\nonex⟦⟧\n\ntwo",
            "> two\n\none⟦⟧\n> edit.backspace\ntwo\n\non⟦⟧",
        ];
        check_all(
            ViewMode::Faded,
            &scripts,
            Some("away from the edit changed"),
        );
    }

    #[test]
    fn it_notices_a_letter_on_a_blank_line_that_joins_the_text_beside_it() -> Result<()> {
        let above = "one\n⟦⟧\n\ntwo\n> edit.type \"x\"\none\nx⟦⟧\n\ntwo";
        let scripts = [
            above,
            "one\n⟦⟧\ntwo\n> edit.type \"x\"\none\nx⟦⟧\ntwo",
            "one\n⟦⟧\ntwo\n> edit.type \"x\"\none\n\nx⟦⟧\ntwo",
            "- one\n⟦⟧\n- two\n> edit.type \"x\"\n- one\nx⟦⟧\n- two",
            "> one\n> ⟦⟧\n> two\n> edit.type \"x\"\n> one\n> x⟦⟧\n> two",
        ];
        check_all(ViewMode::Hidden, &scripts, Some("joined the text beside"));
        let moved = [
            "- one\n⟦⟧\ntwo\n> edit.type \"x\"\n- one\n\n  x⟦⟧\n\ntwo",
            "> one\n> ⟦⟧\n> edit.type \"x\"\n> one\n\nx⟦⟧",
            "one\n⟦⟧\ntwo\n> edit.type \"x\"\none\n\n# x⟦⟧\n\ntwo",
        ];
        check_all(ViewMode::Hidden, &moved, Some("isn't in a paragraph there"));

        let own = "one\n⟦⟧\ntwo\n> edit.type \"x\"\none\n\nx⟦⟧\n\ntwo";
        check_all(ViewMode::Hidden, &[own], None);
        check_all(ViewMode::Faded, &scripts, None);
        with_script(above, |letter, before, after| {
            let on_line = Draft {
                document: before.document,
                selection: before.selection,
                is_on_line: true,
            };
            check(letter, ViewMode::Hidden, Outcome::Done, &on_line, after)
        })
    }

    #[test]
    fn it_notices_text_that_becomes_code_and_links_that_change() {
        let code = [
            "one ⟦⟧two\n> edit.type \"x\"\n    one x⟦⟧two",
            "- one⟦⟧two\n> edit.new_line\n- one\n\n      ⟦⟧two",
        ];
        check_all(ViewMode::Hidden, &code, Some("some text became code"));
        let links = [
            "one⟦⟧\n\n[two](a.md)\n> edit.new_line\none\n\n⟦⟧\n\n[two](b.md)",
            "one⟦⟧\n\n![two](a.png)\n> edit.type \" \"\none ⟦⟧\n\n![two](b.png)",
        ];
        check_all(ViewMode::Hidden, &links, Some("a link away from the edit"));
    }

    #[test]
    fn it_notices_code_that_loses_or_gains_indentation() {
        let edited = [
            "- ```\n\n  ⟦⟧  one\n  ```\n> edit.backspace\n- ```\n  ⟦⟧one\n  ```",
            "- ```\n⟦⟧\n    one\n  ```\n> edit.delete\n- ```\n  ⟦⟧ one\n  ```",
            "- ```\n⟦\n  o⟧ne\n  ```\n> edit.type \"x\"\n- ```\n   x⟦⟧ne\n  ```",
            "- ```\n  one⟦⟧\n    two\n  ```\n> edit.type \"x\"\n- ```\n  onex⟦⟧\n   two\n  ```",
            "```\none⟦⟧\n```\n> edit.new_line\n```\none\n\n⟦⟧\n```",
        ];
        let error = Some("the code around the edit changed");
        check_all(ViewMode::Hidden, &edited, error);
        let away = "one⟦⟧\n\n```\n  two\n```\n> edit.type \"x\"\nonex⟦⟧\n\n```\n two\n```";
        let error = Some("some code away from the edit changed");
        check_all(ViewMode::Hidden, &[away], error);
    }

    #[test]
    fn it_notices_code_that_loses_the_cursor() {
        let scripts = [
            "- ```\n  one\n⟦⟧\n  two\n  ```\n> edit.delete\n- ```\n  one\n⟦⟧two\n\n  ```\n  ```",
            "- ```\n⟦⟧\n  ```\n> edit.type \"x\"\n- ```\n\nx⟦⟧",
        ];
        let error = Some("an edit in some code took the cursor out of it");
        check_all(ViewMode::Hidden, &scripts, error);
        let scripts = [
            "one ⟦two\n\n```\nthree⟧\n```\n> edit.type \"x\"\none x⟦⟧",
            "```\n⟦one⟧\n```\n> edit.backspace\n⟦⟧",
            "- ```\n  one\n    ⟦⟧\n> edit.type \"x\"\n- ```\n  one\n    x⟦⟧",
            "- ```\n  one\n    x⟦⟧\n> edit.backspace\n- ```\n  one\n  ⟨U+0020⟩ ⟦⟧",
        ];
        check_all(ViewMode::Hidden, &scripts, None);
    }

    #[test]
    fn it_notices_finished_formatting_that_changes_other_blocks() {
        let is_right = |script: &str, mode| {
            let check = |_: &Command, typed: &Draft<'_>, after: &Draft<'_>| {
                check_substitution(mode, typed, after)
            };
            with_script(script, check).is_ok()
        };
        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            let typed = "\\*one\\*⟦⟧\n\n- two\n> edit.type \"*\"\n";
            assert!(is_right(&format!("{typed}*one*⟦⟧\n\n- two"), mode));
            assert!(!is_right(&format!("{typed}*one*⟦⟧\n\ntwo"), mode));
            assert!(!is_right(&format!("{typed}*one*⟦⟧\n\n- # two"), mode));
        }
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
            Some("away from the edit changed"),
        );
        let out_of_item = [
            "⟦⟧\n> -\n>   - three\n> edit.delete\n⟦⟧\n> - three",
            "o⟦ne\n\n> two⟧\n>\n> - three\n> edit.delete\no⟦⟧\n\n> three",
        ];
        check_all(
            ViewMode::Hidden,
            &out_of_item,
            Some("away from the edit changed"),
        );
        let split = "one⟦⟧\n\ntwo\nthree\n> edit.type \"x\"\nonex⟦⟧\n\ntwo\n\nthree";
        check_all(ViewMode::Hidden, &[split], Some("joined another or was"));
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
    fn it_accepts_block_commands_that_change_only_blocks() {
        let scripts = [
            "one\ntw⟦⟧o\n\nthree\n> block.heading_1\n# one tw⟦⟧o\n\nthree",
            "- one\n- t⟦⟧wo\n  - three\n> block.paragraph\n- one\n\nt⟦⟧wo\n\n- three",
            "- one\n- t⟦⟧wo\n> block.numbered_list\n1. one\n2. t⟦⟧wo",
            "- [x] o⟦⟧ne\n- [ ] two\n> block.numbered_list\n1. [x] o⟦⟧ne\n2. [ ] two",
            "- [x] o⟦⟧ne\n  - [ ] two\n> block.bulleted_list\n- o⟦⟧ne\n  - [ ] two",
            "- o⟦⟧ne\n  - [ ] two\n> block.bulleted_list\no⟦⟧ne\n\n- [ ] two",
            "⟦one\n\n**⟧two**\n> block.heading_1\n# ⟦one\n\n**⟧two**",
            "# o⟦ne\n\n#\n\n# tw⟧o\n> block.heading_1\no⟦ne\n\n\n\ntw⟧o",
            "o⟦ne\n\ntw⟧o\n> block.quote\n> o⟦ne\n>\n> tw⟧o",
        ];
        check_all(ViewMode::Hidden, &scripts, None);
        check_all(ViewMode::Faded, &scripts, None);
    }

    #[test]
    fn it_notices_block_commands_that_change_more() {
        let scripts = [
            (
                "⟦⟧one two\n> block.quote\n> ⟦⟧one",
                "the words are different",
            ),
            ("⟦⟧one\n> block.quote\n\\> ⟦⟧one", "the words are different"),
            ("⟦⟧one\n> block.quote\n> one⟦⟧", "isn't at the same letters"),
            (
                "⟦⟧one\n\ntwo\n> block.heading_1\n# ⟦⟧one two",
                "joined another",
            ),
            (
                "⟦⟧one\n\n# two\n> block.quote\n> ⟦⟧one\n\ntwo",
                "that can't change",
            ),
            (
                "⟦⟧one\n\ntwo\n> block.quote\n> ⟦⟧one\n>\n> two",
                "isn't selected moved",
            ),
            (
                "- o⟦⟧ne\n  - two\n> block.paragraph\no⟦⟧ne\n\n- - two",
                "didn't move out with it",
            ),
            (
                "⟦⟧one\n\n- two\n> block.quote\n> ⟦⟧one\n\ntwo",
                "isn't selected moved",
            ),
            (
                "⟦⟧[one](a.md)\n> block.quote\n> ⟦⟧[one](b.md)",
                "a link goes",
            ),
            ("⟦⟧one\n\n---\n> block.quote\n> ⟦⟧one", "a scene break"),
            (
                "⟦⟧one **two**\n> block.quote\n> ⟦⟧one two",
                "the formatting of 't' changed",
            ),
            (
                "⟦⟧one\n> block.bulleted_list\n1. ⟦⟧one",
                "isn't what was asked",
            ),
            (
                "⟦one\n\ntwo⟧\n> block.heading_1\n# ⟦one\n\ntwo⟧",
                "isn't what was asked",
            ),
            (
                "# ⟦⟧one\n> block.heading_1\n# ⟦⟧one",
                "isn't what was asked",
            ),
            (
                "> o⟦ne\n\ntw⟧o\n> block.quote\no⟦ne\n\ntw⟧o",
                "isn't what was asked",
            ),
            (
                "⟦one\n\n**⟧two**\n> block.heading_1\n# ⟦one\n\n# **⟧two**",
                "that can't change",
            ),
            (
                "- [x] o⟦⟧ne\n> block.numbered_list\n1. [ ] o⟦⟧ne",
                "a check box changed",
            ),
            (
                "- o⟦⟧ne\n- [ ] two\n> block.numbered_list\n1. o⟦⟧ne\n2. two",
                "a check box changed",
            ),
        ];
        for (script, error) in scripts {
            check_all(ViewMode::Hidden, &[script], Some(error));
            check_all(ViewMode::Faded, &[script], Some(error));
        }
    }

    #[test]
    fn it_notices_a_cut_that_changes_other_formatting() {
        let result = |script| {
            with_script(script, |_, before, after| {
                let from = Viewpoint::new(before.document, before.selection, ViewMode::Hidden);
                let viewpoint = Viewpoint::new(after.document, after.selection, ViewMode::Hidden);
                check_cut_and_paste(before.document, &from, after, &viewpoint)
            })
        };
        let cut = "**one⟦***two⟧-*\n> edit.cut\n**one⟦⟧**-";
        result(cut).unwrap();
        let without_symbols = "**one t⟦w⟧o**\n> edit.cut\none t⟦⟧o";
        assert!(result(without_symbols).is_err());
        let with_other_text = "**one⟦***two⟧-*\n> edit.cut\n# **one⟦⟧**-";
        assert!(result(with_other_text).is_err());
    }

    #[test]
    fn it_notices_a_copy_over_sections_that_changes_blocks() {
        let is_right = |sections: [&str; 2], copied: &str| {
            let document = Document::new(sections);
            let [_, below] = sections;
            let selection = Selection {
                anchor: Position {
                    section: 0,
                    offset: 1,
                },
                head: Position {
                    section: 1,
                    offset: below.len(),
                },
            };
            let viewpoint = Viewpoint::new(&document, selection, ViewMode::Hidden);
            check_copied_blocks(&document, &viewpoint, copied).is_ok()
        };
        let heading = ["xy", "# Title"];
        assert!(is_right(heading, "y\n\n# Title"));
        assert!(!is_right(heading, "y\n\nTitle"));
        assert!(!is_right(heading, "# y\n\n# Title"));

        let items = ["xy", "- [x] one\n- two"];
        assert!(is_right(items, "y\n\n- [x] one\n- two"));
        assert!(!is_right(items, "y\n\n- one\n- two"));
        assert!(!is_right(items, "y\n\none\n\ntwo"));

        let code = ["xy", "```\n![a](b)\n```"];
        assert!(is_right(code, "y\n\n```\n![a](b)\n```"));
        assert!(!is_right(code, "y\n\n![a](b)"));
        assert!(!is_right(code, "y\n\n```\n```"));
    }

    #[test]
    fn it_notices_typed_symbols_that_change_more_than_their_block() {
        let is_right = |script: &str| {
            let check = |_: &Command, typed: &Draft<'_>, after: &Draft<'_>| {
                check_started_block(typed, after)
            };
            with_script(script, check).is_ok()
        };
        let typed = "1\\. ⟦⟧one\n\n- two\n> edit.type \" \"\n";

        assert!(is_right(&format!("{typed}1. ⟦⟧one\n\n- two")));
        assert!(!is_right(&format!("{typed}1. ⟦⟧ne\n\n- two")));
        assert!(!is_right(&format!("{typed}1. 1⟦⟧one\n\n- two")));
        assert!(!is_right(&format!("{typed}1. ⟦⟧one\n\ntwo")));
        assert!(!is_right(&format!("{typed}- ⟦⟧one\n\n- two")));

        let alone = "\\# ⟦⟧\none\n> edit.type \" \"\n";
        assert!(is_right(&format!("{alone}# ⟦⟧\n\none")));
        assert!(!is_right(&format!("{alone}# ⟦⟧one")));
        assert!(!is_right(&format!("{alone}⟦⟧\n\none")));
    }

    #[test]
    fn it_accepts_pastes_that_keep_every_word_and_block() {
        let scripts = [
            "one⟦⟧ two\n> edit.paste \" *x*\"\none *x⟦⟧* two",
            "one⟦⟧ two\n> edit.paste \"x⟨U+000A⟩⟨U+000A⟩y\"\nonex\n\ny⟦⟧ two",
            "one⟦⟧ two\n> edit.paste \"# x\"\none\n\n# x⟦⟧\n\n two",
            "- one⟦⟧two\n> edit.paste \"* x\"\n- one\n- x⟦⟧\n- two",
            "- one⟦⟧two\n> edit.paste \"> x\"\n- one\n\n  > x⟦⟧\n\n  two",
            "one⟦two⟧\n> edit.paste \"x\"\nonex⟦⟧",
            "```\n⟦⟧\n```\n> edit.paste \"- x\"\n```\n- x⟦⟧\n```",
            "one⟦⟧\n> edit.paste \"---\"\none\n\n---⟦⟧",
            "one⟦⟧two\n> edit.paste \"⟨U+000A⟩⟨U+000A⟩x⟨U+000A⟩\"\none\n\nx\n⟦⟧two",
            "one⟦⟧two\n> edit.paste \"⟨U+000A⟩⟨U+000A⟩\"\none\n\n⟦⟧two",
            "one⟦⟧\n> edit.paste \"⟨U+000A⟩⟨U+000A⟩\"\none⟦⟧",
            "2. one⟦⟧two\n> edit.paste \"- x\"\n2. one\n3. x⟦⟧\n4. two",
        ];
        check_all(ViewMode::Hidden, &scripts, None);
        check_all(ViewMode::Faded, &scripts[1..], None);
    }

    #[test]
    fn it_notices_pastes_that_do_something_else() {
        let words = "with the paste in between";
        let blocks = "the blocks should be";
        let looks = "the formatting or links of the draft changed";
        for (script, error) in [
            ("one⟦⟧ two\n> edit.paste \"x\"\none⟦⟧ two", words),
            ("one⟦⟧ two\n> edit.paste \"x\"\nonex⟦⟧", words),
            ("one⟦⟧ two\n> edit.paste \"x y\"\noney x⟦⟧ two", words),
            ("one⟦⟧ two\n> edit.paste \"x\"\none⟦⟧x two", words),
            ("one⟦⟧ two\n> edit.paste \"x\"\nonexx⟦⟧ two", words),
            ("⟦⟧one\n> edit.paste \"x\"\n# x⟦⟧one", blocks),
            (
                "one⟦⟧ two\n> edit.paste \"# x\"\none\n\nx⟦⟧\n\n two",
                blocks,
            ),
            (
                "one⟦⟧\n\n- two\n> edit.paste \"# x\"\none\n\n# x⟦⟧\n\ntwo",
                blocks,
            ),
            (
                "- one⟦⟧two\n> edit.paste \"* x\"\n- one\n  - x⟦⟧\n- two",
                blocks,
            ),
            ("- one⟦⟧\n> edit.paste \"> x\"\n- one\n\n> x⟦⟧", blocks),
            (
                "one⟦⟧ two\n> edit.paste \"x⟨U+000A⟩⟨U+000A⟩y\"\nonex\ny⟦⟧ two",
                blocks,
            ),
            (
                "one⟦⟧two\n> edit.paste \"⟨U+000A⟩⟨U+000A⟩x\"\nonex⟦⟧two",
                "joins a word",
            ),
            (
                "one⟦⟧two\n> edit.paste \"⟨U+000A⟩⟨U+000A⟩x\"\none\nx⟦⟧two",
                blocks,
            ),
            (
                "**one⟦⟧two**\n> edit.paste \"# x\"\none\n\n# x⟦⟧\n\n**two**",
                looks,
            ),
            (
                "[one⟦⟧](a.md) two\n> edit.paste \"x\"\n[onex⟦⟧](b.md) two",
                looks,
            ),
            (
                "2. one⟦⟧two\n> edit.paste \"- x\"\n2. one\n3. x⟦⟧\n3. two",
                "new items show",
            ),
        ] {
            check_all(ViewMode::Hidden, &[script], Some(error));
            check_all(ViewMode::Faded, &[script], Some(error));
        }
        // Hidden mode would show the symbols.
        check_all(
            ViewMode::Faded,
            &["**one ⟦⟧two**\n> edit.paste \"# x\"\n**one **\n\n# x⟦⟧\n\n**two**"],
            Some(looks),
        );
    }

    #[test]
    fn it_notices_pasted_links_that_lose_their_address() {
        check_all(
            ViewMode::Hidden,
            &["one⟦⟧\n> edit.paste \"x⟨U+000A⟩⟨U+000A⟩[y](a.md)\"\nonex\n\ny⟦⟧"],
            Some("a pasted"),
        );
    }

    #[test]
    fn it_notices_a_letter_after_a_paste_with_the_wrong_formatting() -> Result<()> {
        // `turned_on` is what the paste leaves on for the letter.
        let result = |script, mode, turned_on: Option<Format>| {
            with_script(script, |command, before, after| {
                let Command::Paste(pasted) = command else {
                    panic!("the script has to paste");
                };
                let viewpoint = Viewpoint::new(before.document, before.selection, mode);
                let around = typed_formats(before.document, &viewpoint)?;
                let mut document = after.document.clone();
                let mut viewpoint = Viewpoint::new(&document, after.selection, mode);
                if let Some(format) = turned_on {
                    let outcome = Command::Format(format).run(&mut document, &mut viewpoint)?;
                    assert_eq!(outcome, Outcome::Done);
                }
                check_next_letters(pasted, around, before, after, &viewpoint)
            })
        };
        let text = "one ⟦⟧\n> edit.paste \"**x**\"\n";
        let bold = format!("{text}one **x⟦⟧**");
        let plain = format!("{text}one **x**⟦⟧");
        let list = "**one⟦⟧**\n> edit.paste \"- x\"\n**one**\n\n- x⟦⟧";
        let space = "**one⟦⟧** two\n> edit.paste \"x \"\n**onex ⟦⟧** two";

        assert!(result(&bold, ViewMode::Hidden, None).is_err());
        assert!(result(&bold, ViewMode::Faded, None).is_err());
        result(&plain, ViewMode::Faded, None)?;
        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            result(list, mode, None)?;
            assert!(result(list, mode, Some(Format::Bold)).is_err());
        }
        assert!(result(space, ViewMode::Faded, Some(Format::Bold)).is_err());
        result(space, ViewMode::Faded, None)?;
        let own_symbols = [
            ("**b⟦⟧**", "**b**⟦⟧"),
            ("`c⟦⟧`", "`c`⟦⟧"),
            ("[l⟦⟧](a.md)", "[l](a.md)⟦⟧"),
            ("<http://a.md⟦⟧>", "<http://a.md>⟦⟧"),
        ];
        let own_symbols = own_symbols.map(|(inside, outside)| {
            let pasted = outside.replace("⟦⟧", "");
            let start = format!("one\n\n⟦⟧\n> edit.paste \"{pasted}\"\none\n\n");
            [inside, outside].map(|after| [start.as_str(), after].concat())
        });
        for [inside, outside] in &own_symbols {
            assert!(result(inside, ViewMode::Faded, None).is_err());
            result(outside, ViewMode::Faded, None)?;
        }
        Ok(())
    }

    #[test]
    fn it_notices_pastes_without_the_formatting_they_should_have() {
        let is_right = |script: &str| {
            let result = with_script(script, |command, before, after| {
                let Command::Paste(pasted) = command else {
                    panic!("the script has to paste");
                };
                let (document, selection) = (before.document, before.selection);
                let viewpoint = Viewpoint::new(document, selection, ViewMode::Hidden);
                let around = typed_formats(document, &viewpoint)?;
                check_pasted_formats(pasted, around.context("nothing is typed")?, after)
            });
            result.is_ok()
        };

        assert!(is_right(
            "**one⟦⟧two**\n> edit.paste \"*x*\"\n**one*x⟦⟧*two**"
        ));
        assert!(!is_right(
            "**one⟦⟧two**\n> edit.paste \"x\"\n**one**x⟦⟧**two**"
        ));
        assert!(!is_right("one⟦⟧two\n> edit.paste \"*x*\"\nonex⟦⟧two"));
    }

    #[test]
    fn a_command_that_says_no_has_to_change_nothing() {
        let result = |script| check_script(script, ViewMode::Hidden, Outcome::CannotFormat);

        assert!(result("⟦one⟧ two\n> format.bold\n⟦one⟧ two").is_ok());
        assert!(result("⟦one⟧ two\n> format.bold\n**⟦one⟧** two").is_err());
        assert!(result("⟦one⟧ two\n> format.bold\none⟦⟧ two").is_err());
    }
}
