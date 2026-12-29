use std::{fs, path::Path};

use fastrand::Rng;

use crate::{
    BlockKind, Command, Container, ContainerKind, Count, DraftError, DraftText, Format, Outcome,
    Page, RunKind, StyledBlock, TextRange, TextSelection, Update, ViewMode,
};

const MODES: [ViewMode; 2] = [ViewMode::Hidden, ViewMode::Faded];

/// What a text view would hold after following every update.
struct TextView {
    draft: DraftText,
    mode: ViewMode,
    text: Vec<u16>,
    blocks: Vec<StyledBlock>,
    selection: TextSelection,
}

impl TextView {
    fn new(file_text: &str, mode: ViewMode) -> Self {
        let draft = DraftText::new(file_text, mode).unwrap();
        let Page {
            text,
            blocks,
            selection,
        } = draft.page().unwrap();
        Self {
            draft,
            mode,
            text: text.encode_utf16().collect(),
            blocks,
            selection,
        }
    }

    fn text(&self) -> String {
        String::from_utf16(&self.text).unwrap()
    }

    fn source(&self) -> String {
        self.draft.file_text().unwrap()
    }

    fn run(&mut self, command: Command) -> Update {
        let update = self.draft.run(command).unwrap();
        self.follow(&update);
        update
    }

    fn type_text(&mut self, text: &str) -> Update {
        self.run(typed(text))
    }

    fn correct(&mut self, word: &str, text: &str) -> Outcome {
        let range = self.range_of(word);
        let update = self.draft.correct(range, text).unwrap();
        self.follow(&update);
        update.outcome
    }

    fn set_mode(&mut self, mode: ViewMode) {
        let page = self.draft.set_mode(mode).unwrap();
        self.mode = mode;
        self.text = page.text.encode_utf16().collect();
        self.blocks = page.blocks;
        self.selection = page.selection;
        self.check_page();
    }

    fn select(&mut self, anchor: usize, head: usize) -> (usize, usize) {
        self.selection = self.draft.select(selection(anchor, head)).unwrap();
        self.selected()
    }

    fn selected(&self) -> (usize, usize) {
        (count(self.selection.anchor), count(self.selection.head))
    }

    fn range_of(&self, word: &str) -> TextRange {
        let text = self.text();
        let start = text.find(word).unwrap();
        range(units(&text[..start]), units(word))
    }

    /// Changes only what an update names, and checks that this leaves what a new text view would
    /// load.
    fn follow(&mut self, update: &Update) {
        if let Some(change) = &update.text {
            let start = count(change.range.location);
            let end = start + count(change.range.length);
            assert!(start < end || !change.text.is_empty());
            self.text.splice(start..end, change.text.encode_utf16());
        }
        if let Some(change) = &update.blocks {
            let first = count(change.first);
            let above: usize = self.blocks[..first].iter().map(length_with_break).sum();
            assert_eq!(count(change.start), above);
            let gone = first..first + count(change.removed);
            self.blocks.splice(gone, change.blocks.iter().cloned());
        }
        assert!(update.text.is_none() || update.blocks.is_some());
        self.selection = update.selection;
        self.check_page();
    }

    fn check_page(&self) {
        let new = DraftText::new(&self.source(), self.mode).unwrap();
        let page = new.page().unwrap();
        assert_eq!(self.text(), page.text);
        assert_eq!(self.blocks, page.blocks);
        let (anchor, head) = self.selected();
        assert!(anchor.max(head) <= self.text.len());
        check_blocks(&page);
    }
}

fn check_blocks(page: &Page) {
    let mut rest = page.text.as_str();
    for (index, block) in page.blocks.iter().enumerate() {
        if index > 0 {
            rest = rest.strip_prefix('\n').unwrap();
        }
        let text = rest.split('\n').next().unwrap();
        assert!(!text.contains(['\r', '\u{2029}']));
        assert_eq!(units(text), count(block.length));
        let mut end = 0;
        for run in &block.runs {
            assert_eq!(count(run.range.location), end);
            assert!(count(run.range.length) > 0);
            end += count(run.range.length);
        }
        assert_eq!(end, count(block.length));
        rest = &rest[text.len()..];
    }
    assert_eq!(rest, "");
}

fn length_with_break(block: &StyledBlock) -> usize {
    count(block.length) + 1
}

fn count(count: Count) -> usize {
    count.try_into().unwrap()
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn range(location: usize, length: usize) -> TextRange {
    TextRange {
        location: location.into(),
        length: length.into(),
    }
}

fn selection(anchor: usize, head: usize) -> TextSelection {
    TextSelection {
        anchor: anchor.into(),
        head: head.into(),
    }
}

fn typed(text: &str) -> Command {
    Command::Type { text: text.into() }
}

fn drafts() -> Vec<String> {
    fn read(folder: &Path, drafts: &mut Vec<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read(&path, drafts);
            } else {
                drafts.push(fs::read_to_string(path).unwrap());
            }
        }
    }
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pliny-cli/tests");
    let mut drafts = Vec::new();
    read(&tests.join("drafts"), &mut drafts);
    read(&tests.join("markdown"), &mut drafts);
    drafts.sort();
    assert!(!drafts.is_empty());
    drafts
}

fn random_command(rng: &mut Rng, length: usize) -> Command {
    const TYPED: &[&str] = &[
        "a", "a", "word", " ", "é", "日本", "👍🏽", "\n", "\t", "**", "`", "# ", "- ", "|", "**b** ",
    ];
    const PASTED: &[&str] = &[
        "one\n\n- two\n  - three\n",
        "| a | b |\n| - | - |\n| c | d |\n",
        "```\r\nlet a;\r\n```\r\n",
        "[a](b.md) \u{2029}\u{2028}",
        "[two]: a.md",
        "\r",
    ];
    let formats = [
        Format::Bold,
        Format::Italic,
        Format::Strikethrough,
        Format::Code,
    ];
    match rng.u8(0..30) {
        0..8 => typed(rng.choice(TYPED).unwrap()),
        8 | 9 => Command::Paste {
            text: rng.choice(PASTED).copied().unwrap().into(),
        },
        10 | 11 => Command::NewLine,
        12 => Command::LineBreak,
        13 | 14 => Command::Backspace,
        15 => Command::Delete,
        16 => Command::DeleteWordBefore,
        17 => Command::DeleteWordAfter,
        18 => Command::DeleteTo {
            offset: rng.usize(0..=length).into(),
        },
        19 => Command::Cut,
        20 => Command::Indent,
        21 => Command::Outdent,
        22 => Command::Undo,
        23 => Command::Redo,
        24 => Command::Format {
            format: *rng.choice(formats.iter()).unwrap(),
        },
        25 => Command::Heading {
            level: rng.u8(1..=6),
        },
        26 => Command::BulletedList,
        27 => Command::NumberedList,
        28 => Command::Paragraph,
        _ => Command::Quote,
    }
}

#[test]
fn updates_make_the_same_page_as_loading_the_draft() {
    let mut rng = Rng::with_seed(47);
    for draft in drafts() {
        for draft in [draft.replace('\n', "\r\n"), draft] {
            for mode in MODES {
                let mut view = TextView::new(&draft, mode);
                for _ in 0..30 {
                    let length = view.text.len();
                    if rng.bool() {
                        let anchor = rng.usize(0..=length);
                        let near = anchor.saturating_sub(12)..=(anchor + 12).min(length);
                        let head = if rng.bool() { anchor } else { rng.usize(near) };
                        view.select(anchor, head);
                    }
                    if rng.u8(0..8) == 0 {
                        view.set_mode(*rng.choice(MODES.iter()).unwrap());
                        continue;
                    }
                    if rng.u8(0..8) == 0 {
                        let start = rng.usize(0..=length);
                        let range = range(start, rng.usize(0..=(length - start).min(6)));
                        let update = view.draft.correct(range, "it\u{2019}s").unwrap();
                        view.follow(&update);
                    } else {
                        view.run(random_command(&mut rng, length));
                    }
                }
                while view.draft.can_undo().unwrap() {
                    view.run(Command::Undo);
                }
                assert_eq!(view.source(), draft);
                while view.draft.can_redo().unwrap() {
                    view.run(Command::Redo);
                }
            }
        }
    }
}

#[test]
fn every_place_on_the_page_is_a_place_in_the_source() {
    for draft in drafts() {
        for mode in MODES {
            let view = TextView::new(&draft, mode);
            check_blocks(&view.draft.page().unwrap());
            let text = view.text();
            let mut offset = 0;
            for character in text.chars() {
                let selected = view.draft.select(selection(offset, offset)).unwrap();
                assert_eq!(selected, selection(offset, offset), "{draft:?} {mode:?}");
                offset += character.len_utf16();
            }
        }
    }
}

#[test]
fn joins_blocks_and_counts_in_utf_16() {
    let draft = "é 👍🏽 **日本**\r\nか\u{3099}\rz\r\n\r\n- a\r\n  - b\r\n\r\n|x|y|\r\n|-|-|\r\n";
    let mut view = TextView::new(draft, ViewMode::Hidden);
    let first = "é 👍🏽 日本\u{2028}か\u{3099}\u{2028}z";
    assert_eq!(view.text(), format!("{first}\n\na\nb\n\nx\ny\n"));

    for (word, after) in [("z", "👍🏽 **日本**\r\nか\u{3099}\r!z"), ("b", "  - !b")] {
        let place = count(view.range_of(word).location);
        view.select(place, place);
        view.type_text("!");
        assert!(view.source().contains(after), "{:?}", view.source());
    }

    let mut view = TextView::new(draft, ViewMode::Faded);
    let first = "é 👍🏽 **日本**\u{2028}か\u{3099}\u{2028}z";
    let list = "- a\n  - b";
    assert_eq!(
        view.text(),
        format!("{first}\n\n{list}\n\n|x\n|y|\n|-|-|\n")
    );
    let place = count(view.range_of("か").location);
    view.select(place, place);
    view.type_text("!");
    assert!(view.source().contains("**日本**\r\n!か"));
    view.run(Command::Backspace);
    view.run(Command::Backspace);
    assert!(view.source().contains("**日本**か"));
}

#[test]
fn runs_cover_a_line_break_that_two_of_them_share() {
    let view = TextView::new("```\na\r\r\nb\n```", ViewMode::Hidden);
    let page = view.draft.page().unwrap();
    assert_eq!(page.text, "a\u{2028}b");
    check_blocks(&page);
}

#[test]
fn a_position_inside_an_emoji_is_its_start() {
    let mut view = TextView::new("a👍b", ViewMode::Hidden);
    view.select(2, 2);
    view.type_text("!");
    assert_eq!(view.source(), "a!👍b");
}

#[test]
fn styling_says_what_blocks_are_in() {
    let item = |number, done, continues| Container {
        kind: ContainerKind::Item { number, done },
        continues,
    };
    let draft = "3. a\n\n   b\n   - [x] c\n4. d\n\n> e\n\n|x|y|\n|-|:-:|\n|z|w|\n";
    let blocks = TextView::new(draft, ViewMode::Hidden).blocks;
    let filled: Vec<_> = blocks
        .iter()
        .filter(|block| block.kind != BlockKind::Blank)
        .collect();
    let containers: Vec<_> = filled
        .iter()
        .map(|block| block.containers.clone())
        .collect();
    assert_eq!(containers[0], [item(Some(3), None, false)]);
    assert_eq!(containers[1], [item(Some(3), None, true)]);
    assert_eq!(
        containers[2],
        [item(Some(3), None, true), item(None, Some(true), false)]
    );
    assert_eq!(containers[3], [item(Some(4), None, false)]);
    assert_eq!(containers[4][0].kind, ContainerKind::Quote);
    let table: Vec<_> = containers[5..]
        .iter()
        .map(|containers| containers[0].continues)
        .collect();
    assert_eq!(table, [false, true, true, true]);
    assert!(matches!(
        filled[8].kind,
        BlockKind::TableCell {
            row: Count(1),
            column: Count(1),
            alignment: crate::Alignment::Center
        }
    ));
}

#[test]
fn an_update_covers_only_what_changed() {
    let mut view = TextView::new("one\n\ntwo\n\nthree\n", ViewMode::Hidden);
    view.select(6, 6);
    let update = view.type_text("x");
    let change = update.text.unwrap();
    assert_eq!((change.range, change.text.as_str()), (range(6, 0), "x"));
    let blocks = update.blocks.unwrap();
    assert_eq!((count(blocks.first), blocks.blocks.len()), (2, 1));
}

#[test]
fn an_update_reports_blocks_that_only_look_different() {
    let mut view = TextView::new("one\n\ntwo\n", ViewMode::Hidden);
    let update = view.run(Command::Heading { level: 2 });
    assert_eq!(update.text, None);
    let blocks = update.blocks.unwrap().blocks;
    assert_eq!(blocks[0].kind, BlockKind::Heading { level: 2 });

    let mut view = TextView::new("[a]\n\nb\n\n[a]: u", ViewMode::Faded);
    let end = view.text.len();
    view.select(end, end);
    let update = view.type_text("v");
    assert_eq!(update.text.unwrap().range, range(end, 0));
    let first = &update.blocks.unwrap().blocks[0];
    assert!(first.runs.iter().any(|run| {
        let link = run.link.as_ref();
        link.is_some_and(|link| link.address == "uv")
    }));
}

#[test]
fn a_command_that_cannot_be_done_changes_nothing() {
    let mut view = TextView::new("---\na: b\n---\n", ViewMode::Hidden);
    view.select(0, 1);
    let update = view.run(Command::Format {
        format: Format::Bold,
    });
    assert_eq!(update.outcome, Outcome::CannotFormat);
    assert_eq!((update.text, update.blocks), (None, None));
    assert_eq!(update.selection, selection(0, 1));
}

#[test]
fn selecting_the_same_place_keeps_the_real_selection() {
    let mut view = TextView::new("a **b** c", ViewMode::Faded);
    for (place, real) in [(5, "a **bx** c"), (7, "a **b**x c")] {
        view.select(place, place);
        view.draft.set_mode(ViewMode::Hidden).unwrap();
        assert_eq!(view.draft.select(selection(3, 3)).unwrap(), selection(3, 3));
        view.draft.set_mode(ViewMode::Faded).unwrap();
        view.type_text("x");
        assert_eq!(view.source(), real);
        view.run(Command::Undo);
    }
}

#[test]
fn an_end_that_stays_keeps_its_real_place() {
    let mut view = TextView::new("a **b** c", ViewMode::Faded);
    view.select(7, 7);
    view.draft.set_mode(ViewMode::Hidden).unwrap();
    view.draft.select(selection(3, 5)).unwrap();
    let page = view.draft.set_mode(ViewMode::Faded).unwrap();
    assert_eq!(page.selection, selection(7, 9));
}

#[test]
fn selecting_the_same_place_keeps_waiting_formats_and_the_undo_step() {
    let mut view = TextView::new("", ViewMode::Hidden);
    view.type_text("a");
    view.select(1, 1);
    view.type_text("b");
    view.run(Command::Undo);
    assert_eq!(view.source(), "");

    view.run(Command::Format {
        format: Format::Bold,
    });
    view.select(0, 0);
    view.type_text("c");
    assert_eq!(view.source(), "**c**");
}

#[test]
fn moving_the_cursor_away_and_back_starts_an_undo_step() {
    let mut view = TextView::new("", ViewMode::Hidden);
    view.type_text("a");
    view.select(0, 0);
    view.select(1, 1);
    view.type_text("b");
    view.draft.end_run().unwrap();
    view.type_text("c");
    for source in ["ab", "a", ""] {
        view.run(Command::Undo);
        assert_eq!(view.source(), source);
    }
}

#[test]
fn a_selection_grows_to_a_whole_code_block() {
    let mut view = TextView::new("one\n\n```\ntwo\nthree\n```\n", ViewMode::Hidden);
    assert_eq!(view.text(), "one\n\ntwo\u{2028}three\n");
    assert_eq!(view.select(1, 7), (1, 14));
    assert_eq!(view.select(7, 1), (14, 1));
}

#[test]
fn the_cursor_can_go_on_to_the_next_cell() {
    let mut view = TextView::new("|a|b|\n|-|-|\n", ViewMode::Faded);
    assert_eq!(view.text(), "|a\n|b|\n|-|-|\n");
    assert_eq!(view.select(2, 2), (2, 2));
    assert_eq!(view.select(3, 3), (3, 3));
    assert_eq!(view.select(4, 4), (4, 4));
}

#[test]
fn selecting_all_takes_the_symbols_at_the_edges() {
    for select_all in [true, false] {
        let mut view = TextView::new("# One\n\ntwo", ViewMode::Hidden);
        view.selection = if select_all {
            view.draft.select_all().unwrap()
        } else {
            view.draft.select(selection(3, 3)).unwrap();
            view.draft.select(selection(0, 8)).unwrap()
        };
        assert_eq!(view.selected(), (0, 8));
        view.run(Command::Backspace);
        assert_eq!(view.source(), if select_all { "" } else { "# " });
    }
}

#[test]
fn a_correction_is_its_own_undo_step() {
    for mode in MODES {
        let mut view = TextView::new("", mode);
        view.type_text("say teh");
        view.type_text(" ");
        assert_eq!(view.correct("teh", "the"), Outcome::Done);
        assert_eq!(view.selected(), (8, 8));
        view.type_text("end");
        for source in ["say the ", "say teh ", ""] {
            view.run(Command::Undo);
            assert_eq!(view.source(), source);
        }
        for source in ["say teh ", "say the ", "say the end"] {
            view.run(Command::Redo);
            assert_eq!(view.source(), source);
        }
    }
}

#[test]
fn the_cursor_stays_on_its_side_of_a_correction() {
    for (word, text) in [("cafe", "cafes"), ("cafe", "a cafe"), ("cafe", "bar")] {
        for (before, after) in [(0, 0), (4, units(text)), (6, units(text) + 2)] {
            let mut view = TextView::new("cafe ok", ViewMode::Hidden);
            view.select(before, before);
            assert_eq!(view.correct(word, text), Outcome::Done);
            assert_eq!(view.selected(), (after, after), "{text} {before}");
        }
    }
}

#[test]
fn a_correction_keeps_the_formatting_and_the_link() {
    for (before, after) in [
        ("a **teh** b", "a **the** b"),
        ("a [teh](u.md) b", "a [the](u.md) b"),
        ("a teh**b**", "a the**b**"),
        ("# teh", "# the"),
        ("- teh\r\n- b", "- the\r\n- b"),
    ] {
        for mode in MODES {
            let mut view = TextView::new(before, mode);
            assert_eq!(view.correct("teh", "the"), Outcome::Done, "{before}");
            assert_eq!(view.source(), after);
        }
    }
}

#[test]
fn a_correction_shows_as_it_is_in_hidden_mode() {
    let mut view = TextView::new("a shrug b", ViewMode::Hidden);
    assert_eq!(view.correct("shrug", "¯\\_(ツ)_/¯ *so*"), Outcome::Done);
    assert_eq!(view.text(), "a ¯\\_(ツ)_/¯ *so* b");
}

#[test]
fn a_correction_keeps_formats_that_wait_for_the_next_letter() {
    let mut view = TextView::new("", ViewMode::Hidden);
    view.run(Command::Format {
        format: Format::Bold,
    });
    view.type_text("teh");
    view.type_text(" ");
    assert_eq!(view.correct("teh", "the"), Outcome::Done);
    view.type_text("end");
    assert_eq!(view.source(), "**the end**");
}

#[test]
fn a_correction_leaves_an_empty_line_of_a_paragraph_alone() {
    let mut view = TextView::new("teh", ViewMode::Hidden);
    view.select(3, 3);
    view.run(Command::LineBreak);
    assert_eq!(view.correct("teh", "the"), Outcome::CannotCorrect);
    view.type_text("b");
    assert_eq!(view.source(), "teh\nb");
}

#[test]
fn corrections_stay_out_of_what_is_not_prose() {
    let places = [
        ("---\nteh: b\n---\n", "teh"),
        ("```\nteh\n```", "teh"),
        ("    teh", "teh"),
        ("a `teh` b", "teh"),
        ("<div>teh</div>", "teh"),
        ("<https://teh.com>", "teh"),
        ("![teh](a.png) \u{fffc}", "\u{fffc}"),
        ("one\n\ntwo", "e\n\nt"),
    ];
    for (draft, word) in places {
        for mode in MODES {
            let mut view = TextView::new(draft, mode);
            let is_image_source = mode == ViewMode::Faded && word == "\u{fffc}";
            let word = if is_image_source { "teh" } else { word };
            let allowed = view.draft.allows_correction(view.range_of(word)).unwrap();
            assert!(!allowed, "{draft:?} {mode:?}");
            assert_eq!(view.correct(word, "the"), Outcome::CannotCorrect);
            assert_eq!(view.source(), draft);
        }
    }

    let link = "a [b](teh.md \"teh\") c";
    let mut view = TextView::new(link, ViewMode::Faded);
    assert_eq!(view.correct("teh", "the"), Outcome::CannotCorrect);
    assert_eq!(view.correct("](", "the"), Outcome::CannotCorrect);
    let definition = "[b]\n\n[b]: teh.md";
    for mode in MODES {
        let mut view = TextView::new(definition, mode);
        assert_eq!(view.correct("teh", "the"), Outcome::CannotCorrect);
        assert_eq!(view.source(), definition);
    }
}

#[test]
fn an_empty_range_allows_a_correction_beside_prose() {
    for (draft, place, allowed) in [
        ("", 0, true),
        ("a", 1, true),
        ("a `b c`", 4, false),
        ("a `b c`", 5, false),
        ("```\n```", 0, false),
    ] {
        let view = TextView::new(draft, ViewMode::Hidden);
        let range = range(place, 0);
        assert_eq!(
            view.draft.allows_correction(range),
            Ok(allowed),
            "{draft:?}"
        );
    }
}

#[test]
fn copies_markdown_and_plain_text() {
    let mut view = TextView::new("a **b**\r\nc\n\n- d", ViewMode::Hidden);
    assert_eq!(view.draft.copy_markdown(), Ok(None));
    view.select(2, 5);
    assert_eq!(view.draft.copy_markdown(), Ok(Some("**b**\nc".into())));
    let plain = view.draft.plain_text(range(2, 6)).unwrap();
    assert_eq!(plain, "b\nc\n\nd");
}

#[test]
fn the_file_text_keeps_its_byte_order_mark() {
    let mut view = TextView::new("\u{feff}a\r\n", ViewMode::Hidden);
    assert_eq!(view.text(), "a\n");
    view.type_text("b");
    assert_eq!(view.source(), "\u{feff}ba\r\n");
}

#[test]
fn the_format_state_follows_the_selection() {
    let mut view = TextView::new("a **b**", ViewMode::Hidden);
    assert!(!view.draft.format_state().unwrap().formats.bold);
    view.select(2, 3);
    assert!(view.draft.format_state().unwrap().formats.bold);
}

#[test]
fn a_position_outside_the_text_is_an_error() {
    let view = TextView::new("abc", ViewMode::Hidden);
    let draft = &view.draft;
    let error = Err(DraftError::NoSuchPosition);
    assert_eq!(draft.select(selection(0, 4)), error);
    let before = TextSelection {
        anchor: Count(-1),
        head: Count(0),
    };
    assert_eq!(draft.select(before), error);
    let past_the_end = TextRange {
        location: Count(1),
        length: Count(i64::MAX),
    };
    let error = Some(DraftError::NoSuchPosition);
    assert_eq!(draft.plain_text(past_the_end).err(), error);
    assert_eq!(draft.correct(range(3, 1), "a").err(), error);
    let command = Command::DeleteTo { offset: Count(9) };
    assert_eq!(draft.run(command).err(), error);
    let command = Command::Heading { level: 7 };
    assert_eq!(draft.run(command).err(), Some(DraftError::NoSuchHeading));
    assert_eq!(view.source(), "abc");
}

#[test]
fn links_and_images_come_with_their_addresses() {
    let page = TextView::new("[a](b.md \"c\") ![d](e.png)", ViewMode::Hidden);
    let runs = &page.blocks[0].runs;
    let link = runs[0].link.as_ref().unwrap();
    assert_eq!((link.address.as_str(), link.title.as_str()), ("b.md", "c"));
    let image = RunKind::Image {
        address: "e.png".into(),
        description: "d".into(),
    };
    assert_eq!(runs[2].kind, image);
}

#[test]
fn a_cursor_on_hidden_symbols_that_are_selected_is_only_a_cursor() {
    for (selected, after) in [((2, 4), "a**b** c"), ((4, 2), "a**b** c")] {
        let mut view = TextView::new("a **b** c", ViewMode::Faded);
        view.select(selected.0, selected.1);
        view.set_mode(ViewMode::Hidden);
        assert_eq!(view.selected(), (2, 2));
        assert_eq!(view.select(2, 2), (2, 2));
        view.run(Command::Backspace);
        assert_eq!(view.source(), after);
    }
}

#[test]
fn a_change_further_down_leaves_the_cursor_in_its_cell() {
    let mut view = TextView::new("|a|b|\n|-|-|\n\nteh `teh`", ViewMode::Faded);
    assert_eq!(view.select(3, 3), (3, 3));
    assert_eq!(view.correct("`teh`", "the"), Outcome::CannotCorrect);
    assert_eq!(view.selected(), (3, 3));
    assert_eq!(view.correct("teh", "the"), Outcome::Done);
    assert_eq!(view.selected(), (3, 3));
}

#[test]
fn a_deletion_leaves_the_cursor_in_its_cell() {
    let mut view = TextView::new("|ab|c|\n|-|-|\n", ViewMode::Faded);
    view.select(3, 3);
    view.run(Command::Backspace);
    assert_eq!(view.selected(), (2, 2));
}

#[test]
fn selecting_returns_where_the_cursor_is() {
    let mut view = TextView::new("a👍b", ViewMode::Hidden);
    assert_eq!(view.select(2, 2), (1, 1));

    let mut view = TextView::new("a[^12] b\n\n[^12]: c", ViewMode::Hidden);
    assert_eq!(view.select(1, 1), (1, 1));
    assert_eq!(view.select(2, 2), (3, 3));
    assert_eq!(view.select(2, 2), (1, 1));
    view.select(3, 3);
    assert_eq!(view.select(3, 2), (3, 1));
}

#[test]
fn a_line_break_from_the_page_goes_back_as_one() {
    for (draft, ending) in [("one", "\n"), ("one\r\n\r\ntwo", "\r\n")] {
        let rest = draft.strip_prefix("one").unwrap();
        for mode in MODES {
            for command in [
                typed("a\u{2028}b"),
                Command::Paste {
                    text: "a\u{2028}b".into(),
                },
            ] {
                let mut view = TextView::new(draft, mode);
                view.select(3, 3);
                view.run(command.clone());
                let after = format!("onea{ending}b{rest}");
                assert_eq!(view.source(), after, "{mode:?} {command:?}");
            }
            let mut view = TextView::new(draft, mode);
            view.select(3, 3);
            view.type_text("\u{2028}");
            view.type_text("b");
            assert_eq!(view.source(), format!("one{ending}b{rest}"), "{mode:?}");
        }
    }
}

#[test]
fn a_correction_keeps_a_line_break_in_its_range() {
    for mode in MODES {
        for ending in ["\n", "\r\n"] {
            let mut view = TextView::new(&format!("teh{ending}cat"), mode);
            let outcome = view.correct("teh\u{2028}cat", "the\u{2028}cat");
            assert_eq!(outcome, Outcome::Done, "{mode:?} {ending:?}");
            assert_eq!(view.source(), format!("the{ending}cat"));
        }
    }
}
