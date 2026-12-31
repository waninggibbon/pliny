#![cfg(target_os = "macos")]

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, LazyLock},
};

use gpui::{
    AppContext as _, Bounds, ClipboardItem, Entity, EntityInputHandler as _, Focusable as _, Font,
    FontStyle, FontWeight, HeadlessAppContext, Hsla, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, ParentElement as _, Pixels, PlatformTextSystem, Render, ScaledPixels,
    ScrollDelta, ScrollEvent, Size, Styled as _, TestAppContext, TestDispatcher, VisualTestContext,
    Window,
    accesskit::{ActionData, TextPosition, TextSelection},
    div, font, point, px, size,
};
use pliny_doc::{Command, Document, Format, Position, Selection, ViewMode};
use pliny_theme::{
    Column, Face, LineSpacing, Planet, Reading, Shade, TextSize, Theme, tokens::fonts,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    Editor, EditorEvent, EditorPlace, Passage, PassageLook, Problem, Reach, Tokens,
    accessibility::TextRuns,
    bind_keys,
    editor::{changes, follow},
    layout::Row,
    piece::PieceKind,
};

#[path = "../sample/sample.rs"]
mod sample;

const WINDOW: Size<Pixels> = size(px(760.), px(1600.));
const MODES: [ViewMode; 2] = [ViewMode::Hidden, ViewMode::Faded];

fn tokens() -> Tokens {
    Tokens::new(Theme::default().colors(Shade::Light), Reading::default())
}

/// The Mac's real fonts, and Pliny's own. All the tests share it, because CoreText can crash when
/// two threads look for a fallback font at once. Its lock lets one of them lay out text at a time.
#[expect(clippy::disallowed_types)]
fn text_system() -> Arc<dyn PlatformTextSystem> {
    static TEXT_SYSTEM: LazyLock<Arc<dyn PlatformTextSystem>> = LazyLock::new(|| {
        sample::register_fonts().unwrap();
        Arc::new(gpui_platform_apple::AppleTextSystem::new())
    });
    TEXT_SYSTEM.clone()
}

/// An editor in a window that's never on screen, with real fonts.
struct Page {
    editor: Entity<Editor>,
    mode: ViewMode,
    cx: VisualTestContext,
}

fn new_editor(draft: &str, mode: ViewMode, cx: &mut gpui::Context<Editor>) -> Editor {
    let pictures = sample::pictures(cx).unwrap();
    let document = Document::new([draft]);
    let mut editor = Editor::new(document, mode, tokens(), pictures, cx);
    if draft == sample::DRAFT {
        editor.set_passages(sample::passages(), cx);
    }
    editor
}

impl Page {
    fn open(draft: &str, mode: ViewMode, window: Size<Pixels>) -> Self {
        let text_system = text_system();
        let mut cx =
            TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system);
        cx.update(bind_keys);
        let window = cx.open_window(window, |window, cx| {
            let editor = new_editor(draft, mode, cx);
            window.focus(&editor.focus_handle(cx), cx);
            editor
        });
        let editor = window.root(&mut cx).unwrap();
        let cx = VisualTestContext::from_window(window.into(), &cx);
        cx.run_until_parked();
        Self { editor, mode, cx }
    }

    /// Runs a check on the sample draft in both modes.
    fn each(check: impl Fn(&mut Self)) {
        for mode in MODES {
            eprintln!("{mode:?}");
            check(&mut Self::open(sample::DRAFT, mode, WINDOW));
        }
    }

    fn update<R>(
        &mut self,
        update: impl FnOnce(&mut Editor, &mut gpui::Context<Editor>) -> R,
    ) -> R {
        let result = self.cx.update(|_, cx| self.editor.update(cx, update));
        self.cx.run_until_parked();
        result
    }

    fn with_input<R>(
        &mut self,
        update: impl FnOnce(&mut Editor, &mut gpui::Window, &mut gpui::Context<Editor>) -> R,
    ) -> R {
        let editor = self.editor.clone();
        let result = self
            .cx
            .update(|window, cx| editor.update(cx, |editor, cx| update(editor, window, cx)));
        self.cx.run_until_parked();
        result
    }

    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    fn text(&mut self) -> String {
        self.update(|editor, _| editor.document().section_text(0).unwrap())
    }

    fn selection(&mut self) -> Selection {
        self.update(|editor, _| editor.viewpoint().selection())
    }

    fn selected_text(&mut self) -> String {
        let selection = self.selection();
        self.text()[selection.start().offset..selection.end().offset].to_owned()
    }

    fn select(&mut self, range: Range<usize>) {
        let position = |offset| Position { section: 0, offset };
        let selection = Selection {
            anchor: position(range.start),
            head: position(range.end),
        };
        self.update(|editor, cx| editor.select(selection, cx));
    }

    /// Puts the cursor before the first time some words are in the draft.
    fn go_to(&mut self, words: &str) {
        let start = self.text().find(words).unwrap();
        self.select(start..start);
    }

    /// Sets the unfinished text, as an input method does.
    fn compose(&mut self, text: &str) {
        self.with_input(|editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, text, None, window, cx);
        });
    }

    fn cursor(&mut self) -> Bounds<Pixels> {
        self.update(|editor, _| {
            let frame = editor.frame.take().unwrap();
            let head = editor.viewpoint.selection().head;
            let place = editor.cursor_place(head, &frame).unwrap();
            let tokens = editor.tokens.clone();
            let bounds = frame.cursor_bounds(&editor.layout, place, &tokens);
            editor.frame = Some(frame);
            bounds.unwrap()
        })
    }

    /// Every row on the page as its text and where it is, in reading order.
    fn rows(&mut self) -> Vec<(String, Bounds<Pixels>)> {
        self.update(|editor, _| {
            let frame = editor.frame.as_ref().unwrap();
            let mut rows = Vec::new();
            for placed in &frame.pieces {
                let geometry = placed.geometry(&editor.layout).unwrap();
                for row in geometry.rows() {
                    let text = &placed.piece.leaves[row.leaf].text[row.range.clone()];
                    rows.push((text.to_owned(), row.bounds + placed.origin));
                }
            }
            rows
        })
    }

    /// Where every letter was painted, from the top down.
    fn letters(&mut self) -> Vec<Bounds<ScaledPixels>> {
        self.cx.update(|window, _| {
            let sprites = &window.rendered_scene().monochrome_sprites;
            let mut letters: Vec<_> = sprites.iter().map(|sprite| sprite.bounds).collect();
            letters.sort_by_key(|letter| (letter.top(), letter.left(), letter.right()));
            letters
        })
    }

    /// The boxes painted in one color, in the window's units.
    fn painted(&mut self, color: Hsla) -> Vec<Bounds<Pixels>> {
        self.cx.update(|window, _| {
            let scale = window.scale_factor();
            let quads = window.painted_quads().into_iter();
            quads
                .filter(|quad| quad.background == color.into())
                .map(|quad| quad.bounds.map(|side| px(side.0 / scale)))
                .collect()
        })
    }

    /// The straight lines painted in one color, in the window's units.
    fn lines(&mut self, color: Hsla) -> Vec<Bounds<Pixels>> {
        self.cx.update(|window, _| {
            let scale = window.scale_factor();
            let lines = window.painted_underlines().into_iter();
            lines
                .filter(|line| line.color == color)
                .map(|line| line.bounds.map(|side| px(side.0 / scale)))
                .collect()
        })
    }

    /// What the editor reports from now on.
    fn problems(&mut self) -> Rc<RefCell<Vec<String>>> {
        let problems = Rc::new(RefCell::new(Vec::new()));
        self.cx.update(|_, cx| {
            let problems = problems.clone();
            let subscription = cx.subscribe(&self.editor, move |_, problem: &Problem, _| {
                problems.borrow_mut().push(format!("{problem:?}"));
            });
            subscription.detach();
        });
        problems
    }

    fn scroll(&mut self, distance: Pixels) {
        self.cx.simulate_event(ScrollEvent {
            position: point(px(300.), px(300.)),
            delta: ScrollDelta::Pixels(point(px(0.), distance)),
            ..ScrollEvent::default()
        });
        self.cx.run_until_parked();
    }
}

fn close(one: Pixels, other: Pixels) -> bool {
    (one - other).abs() < px(1.)
}

#[test]
fn rows_cover_all_of_the_text_in_order() {
    Page::each(|page| {
        page.update(|editor, _| {
            let frame = editor.frame.as_ref().unwrap();
            for placed in &frame.pieces {
                let geometry = placed.geometry(&editor.layout).unwrap();
                for (index, leaf) in placed.piece.leaves.iter().enumerate() {
                    let rows = geometry.rows().iter().filter(|row| row.leaf == index);
                    let mut end = 0;
                    for row in rows {
                        let between = &leaf.text[end..row.range.start];
                        assert!(matches!(between, "" | "\n"), "{between:?} is in no row");
                        end = row.range.end;
                    }
                    assert_eq!(end, leaf.text.len());
                }
            }
        });
    });
}

#[test]
fn up_and_down_visit_every_row_and_come_back() {
    Page::each(|page| {
        page.go_to("workshop at");
        let mut before = vec![page.cursor()];
        loop {
            page.press("down");
            let cursor = page.cursor();
            if cursor == before[before.len() - 1] {
                break;
            }
            before.push(cursor);
        }
        let levels = |rows: Vec<(String, Bounds<Pixels>)>| {
            let mut bottoms: Vec<Pixels> = rows.iter().map(|(_, row)| row.bottom()).collect();
            bottoms.dedup_by(|one, other| close(*one, *other));
            bottoms.len()
        };
        let rows = page.rows();
        // The last press goes from the last row's middle to its end if it has text.
        let visited = before
            .windows(2)
            .filter(|pair| pair[0].top() < pair[1].top())
            .count()
            + 1;
        assert_eq!(visited, levels(rows));

        page.press("up");
        for cursor in before.iter().rev().skip(1) {
            let now = page.cursor();
            if cursor.top() != now.top() {
                page.press("up");
            }
        }
        page.go_to("workshop at");
        page.press("down down down down down down up up up up up up");
        assert_eq!(page.cursor(), before[0], "it came back to the same letter");
    });
}

#[test]
fn up_and_down_keep_their_column_past_short_rows() {
    Page::each(|page| {
        page.go_to("anyone");
        let start = page.cursor();
        page.press("up");
        assert_eq!(
            page.cursor().left(),
            page.rows()[1].1.left(),
            "the row is empty"
        );
        page.press("up");
        let heading = page.cursor();
        assert!((heading.left() - start.left()).abs() < px(20.));
        assert!(heading.size.height > start.size.height);
        page.press("down down");
        assert_eq!(page.cursor(), start);
    });
}

#[test]
fn up_and_down_go_through_a_table_by_its_rows() {
    Page::each(|page| {
        page.go_to("Holds");
        page.press("right");
        page.press("down");
        if page.update(|editor, _| editor.viewpoint().mode()) == ViewMode::Faded {
            page.press("down");
        }
        page.press("shift-right");
        assert!(
            "hinges".contains(&page.selected_text()),
            "{:?}",
            page.selected_text()
        );
        page.press("left down shift-right");
        assert!("the **good** screws".contains(&page.selected_text()));
    });
}

#[test]
fn every_weight_and_slant_is_a_face_of_its_own() {
    let text_system = text_system();
    let cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || Ok(None));
    let text_system = cx.text_system();
    let look = |family: &'static str, weight, style| {
        let font = Font {
            weight: FontWeight(weight),
            style,
            ..font(family)
        };
        let id = text_system.resolve_font(&font);
        text_system.typographic_bounds(id, px(100.), 'a').unwrap()
    };
    let interface = (fonts::INTERFACE, &[400., 500., 600., 700.][..]);
    let reading = Face::ALL.map(|face| (face.font().family, &[400., 700.][..]));
    let heading = (Face::Clear.font().family, &[600., 700.][..]);
    for (family, weights) in reading.into_iter().chain([heading, interface]) {
        assert!(text_system.all_font_names().iter().any(|it| it == family));
        let mut looks = Vec::new();
        for weight in [&[400.], weights].concat() {
            for style in [FontStyle::Normal, FontStyle::Italic] {
                looks.push((weight, style, look(family, weight, style)));
            }
        }
        for (index, (weight, style, look)) in looks.iter().enumerate() {
            for (other_weight, other_style, other) in &looks[..index] {
                let is_same = weight == other_weight && style == other_style;
                assert_eq!(look == other, is_same, "{family} {weight} {style:?}");
            }
        }
    }

    let book = |weight, style| look(Face::Book.font().family, weight, style);
    let heading = book(600., FontStyle::Normal);
    assert_ne!(heading, book(400., FontStyle::Normal));
    assert_ne!(heading, book(700., FontStyle::Normal));
    assert_eq!(
        book(600., FontStyle::Italic),
        book(700., FontStyle::Italic),
        "the book face has no semibold italic, so bold italic stands in"
    );
}

/// Fonts that join letters, such as "fi", would leave the cursor no place inside a pair.
#[test]
fn the_cursor_has_a_place_after_every_letter_in_every_font() {
    let words = "The first official waffle fjord";
    let draft = format!("{words}\n\n*{words}*\n\n**{words}**\n\n***{words}***\n\n# {words}\n");
    for face in Face::ALL {
        let mut page = Page::open(&draft, ViewMode::Hidden, WINDOW);
        let reading = Reading {
            face,
            ..Reading::default()
        };
        let tokens = Tokens::new(Theme::default().colors(Shade::Light), reading);
        page.update(|editor, cx| editor.set_tokens(tokens, cx));
        page.cx.run_until_parked();
        for (start, _) in draft.match_indices(words) {
            page.select(start..start);
            let mut last = page.cursor().left();
            for letter in words.chars() {
                page.press("right");
                let next = page.cursor().left();
                assert!(next > last + px(1.), "{face:?}: {letter} in {words:?}");
                last = next;
            }
        }
    }
}

#[test]
fn right_visits_every_place_and_left_comes_back() {
    Page::each(|page| {
        page.select(0..0);
        let mut places = vec![page.selection().head];
        let mut cursors = vec![page.cursor()];
        loop {
            page.press("right");
            let head = page.selection().head;
            if head == places[places.len() - 1] {
                break;
            }
            let cursor = page.cursor();
            assert_ne!(
                cursor,
                cursors[cursors.len() - 1],
                "it looked stuck at {head:?}"
            );
            places.push(head);
            cursors.push(cursor);
        }
        assert_eq!(places[places.len() - 1].offset, page.text().len());
        for cursor in cursors.iter().rev().skip(1) {
            page.press("left");
            assert_eq!(page.cursor(), *cursor);
        }
    });
}

#[test]
fn a_cursor_at_a_wrap_can_be_on_either_row() {
    Page::each(|page| {
        page.go_to("looked up");
        page.press("cmd-right");
        let end = page.cursor();
        page.go_to("looked up");
        assert_eq!(end.top(), page.cursor().top(), "it stays on the row");
        page.press("cmd-right right left");
        let start = page.cursor();
        assert!(start.top() > end.top());
        assert!(start.left() < end.left());
        page.press("cmd-left");
        assert_eq!(page.cursor(), start);
    });
}

#[test]
fn a_click_puts_the_cursor_where_it_looks_closest() {
    Page::each(|page| {
        page.select(0..0);
        let mut cursors = Vec::new();
        loop {
            cursors.push((page.selection().head, page.cursor()));
            page.press("right");
            if page.selection().head == cursors[cursors.len() - 1].0 {
                break;
            }
        }
        for (_, cursor) in &cursors {
            page.cx
                .simulate_click(cursor.center() + point(px(0.4), px(0.)), Modifiers::none());
            assert_eq!(page.cursor(), *cursor);
        }
    });
}

#[test]
fn a_click_beside_a_row_goes_to_its_end() {
    Page::each(|page| {
        for (text, row) in page.rows() {
            if row.right() > px(400.) || row.left() > px(200.) || text.starts_with('|') {
                continue;
            }
            let beside = point(row.right() + px(3.), row.bottom() - px(8.));
            page.cx.simulate_click(beside, Modifiers::none());
            assert!(close(page.cursor().left(), row.right()), "{text:?}");
        }
    });
}

#[test]
fn a_selection_covers_what_is_between_its_ends() {
    Page::each(|page| {
        let color = tokens().selection;
        page.go_to("looked up");
        let start = page.cursor();
        let text = page.text();
        let from = text.find("looked up").unwrap();
        let to = text.find("one of them").unwrap();
        page.select(to..to);
        let end = page.cursor();
        page.select(from..to);

        let boxes = page.painted(color);
        let rows = page.rows();
        let is_between = |row: &&(String, Bounds<Pixels>)| {
            row.1.bottom() > start.center().y && row.1.top() < end.center().y
        };
        assert_eq!(boxes.len(), rows.iter().filter(is_between).count());
        assert!(close(boxes[0].left(), start.left()));
        assert!(close(boxes[boxes.len() - 1].right(), end.left()));
        for pair in boxes.windows(2) {
            assert!(close(pair[0].bottom(), pair[1].top()), "there's a gap");
        }

        page.press("backspace");
        let mut expected = text.clone();
        expected.replace_range(from..to, "");
        let words = |text: &str| text.replace(['*', '#', '-', '\n'], "").replace("  ", " ");
        assert_eq!(words(&page.text()), words(&expected));
        page.press("cmd-z");
        assert_eq!(page.text(), text);
    });
}

#[test]
fn dragging_selects_across_blocks_and_back() {
    Page::each(|page| {
        page.go_to("low");
        let start = page.cursor().center();
        page.go_to("a tin of");
        let end = page.cursor().center();
        let none = Modifiers::none();
        page.cx.simulate_mouse_down(start, MouseButton::Left, none);
        page.cx.simulate_mouse_move(end, MouseButton::Left, none);
        let forward = page.selected_text();
        assert!(forward.trim_matches('*').starts_with("low"), "{forward:?}");
        assert!(forward.contains("What was on the bench"));
        assert!(forward.contains("*borrowed*"));
        page.cx.simulate_mouse_up(end, MouseButton::Left, none);

        page.cx.simulate_click(end, none);
        page.cx.simulate_click(start, Modifiers::shift());
        let selection = page.selection();
        assert!(selection.head < selection.anchor);
        assert!(page.selected_text().contains("What was on the bench"));
    });
}

/// Drafts with a block that a selection takes in whole, and all the text of that block.
const WHOLE_BLOCKS: [(&str, &str); 4] = [
    (
        "above\n\n```\nfirst\nsecond\nthird\n```\n\nbelow\n",
        "first\nsecond\nthird",
    ),
    (
        "above\n\n    first\n    second\n\nbelow\n",
        "first\n    second",
    ),
    (
        "- above\n\n  > ```\n  > first\n  > second\n  > ```\n\nbelow\n",
        "first\n  > second",
    ),
    (
        "above\n\n| first | b |\n|---|---|\n| second | d |\n\nbelow\n",
        "first | b |\n|---|---|\n| second | d",
    ),
];

#[test]
fn a_selection_that_grew_shrinks_when_the_mouse_goes_back() {
    let none = Modifiers::none();
    for (draft, whole) in WHOLE_BLOCKS {
        eprintln!("{draft:?}");
        let mut page = Page::open(draft, ViewMode::Hidden, WINDOW);
        let mut place = |words: &str| {
            page.go_to(words);
            page.cursor().center()
        };
        let (above, below) = (place("bove"), place("elow"));
        let (inside, later) = (place("irst"), place("econd"));
        let start = draft.find(whole).unwrap();
        let end = start + whole.len();
        let above_at = draft.find("bove").unwrap();
        let below_at = draft.find("elow").unwrap();
        let inside_at = draft.find("irst").unwrap();
        let later_at = draft.find("econd").unwrap();
        for (from, to) in [
            (
                above,
                vec![(inside, above_at..end), (above, above_at..above_at)],
            ),
            (
                below,
                vec![(later, below_at..start), (below, below_at..below_at)],
            ),
            (
                inside,
                vec![
                    (below, start..below_at),
                    (later, inside_at..later_at),
                    (above, end..above_at),
                    (inside, inside_at..inside_at),
                ],
            ),
        ] {
            page.cx.simulate_mouse_down(from, MouseButton::Left, none);
            for (to, expected) in to {
                page.cx.simulate_mouse_move(to, MouseButton::Left, none);
                let selection = page.selection();
                let offsets = selection.anchor.offset..selection.head.offset;
                assert_eq!(offsets, expected);
            }
            page.cx.simulate_mouse_up(from, MouseButton::Left, none);
        }
    }
}

#[test]
fn every_press_with_shift_changes_the_selection() {
    for (draft, _) in WHOLE_BLOCKS {
        for (forward, backward) in [("shift-down", "shift-up"), ("shift-right", "shift-left")] {
            eprintln!("{draft:?}, {forward}");
            let mut page = Page::open(draft, ViewMode::Hidden, WINDOW);
            for (start, end, there, back) in [
                ("bove", "elow", forward, backward),
                ("elow", "bove", backward, forward),
                ("irst", "elow", forward, backward),
                ("econd", "bove", backward, forward),
            ] {
                page.go_to(start);
                let from = page.selection().head;
                let is_there = |page: &mut Page| {
                    let end = draft.find(end).unwrap();
                    let head = page.selection().head.offset;
                    if there == forward {
                        head >= end
                    } else {
                        head <= end
                    }
                };
                let mut presses = 0;
                while !is_there(&mut page) {
                    let before = page.selection();
                    page.press(there);
                    assert_ne!(page.selection(), before, "{there} did nothing");
                    presses += 1;
                    assert!(presses < 40);
                }
                let is_back = |page: &mut Page| {
                    let head = page.selection().head;
                    if there == forward {
                        head <= from
                    } else {
                        head >= from
                    }
                };
                while !is_back(&mut page) {
                    let before = page.selection();
                    page.press(back);
                    assert_ne!(page.selection(), before, "{back} did nothing");
                    presses += 1;
                    assert!(presses < 80);
                }
            }
        }
    }
}

#[test]
fn giving_up_unfinished_text_keeps_where_a_selection_started() {
    let draft = "above\n\n```\nfirst\nsecond\n```\n\nbelow\n";
    let mut page = Page::open(draft, ViewMode::Hidden, WINDOW);
    page.go_to("second");
    page.press("shift-down shift-down");
    assert!(page.selected_text().starts_with("first"));
    page.compose("に");
    page.compose("");
    assert!(page.selected_text().starts_with("first"));
    page.press("shift-up shift-up");
    assert_eq!(page.selected_text(), "");
}

#[test]
fn dragging_into_tall_code_does_not_scroll() {
    let code = "a line of code\n".repeat(60);
    let draft = format!("above\n\n```\n{code}```\n\nbelow\n");
    let window = size(px(600.), px(400.));
    let mut page = Page::open(&draft, ViewMode::Hidden, window);
    let letters = page.letters();
    let start = page.cursor().center();
    let code = page.rows()[4].1.center();
    let none = Modifiers::none();
    page.cx.simulate_mouse_down(start, MouseButton::Left, none);
    page.cx.simulate_mouse_move(code, MouseButton::Left, none);
    assert!(page.selected_text().ends_with("a line of code"));
    assert!(page.selected_text().len() > 800);
    assert_eq!(page.letters(), letters, "dragging moved the text");
}

fn above(top: Pixels, letters: Vec<Bounds<ScaledPixels>>) -> Vec<Bounds<ScaledPixels>> {
    let is_above = |letter: &Bounds<ScaledPixels>| letter.bottom().0 < top.as_f32() * 2.;
    letters.into_iter().filter(is_above).collect()
}

#[test]
fn text_moves_only_when_it_is_edited() {
    Page::each(|page| {
        let letters = page.letters();
        assert!(letters.len() > 300);
        for keys in [
            "down",
            "right right",
            "shift-down shift-down",
            "cmd-right",
            "up",
        ] {
            page.press(keys);
            assert_eq!(page.letters(), letters, "{keys} moved the text");
        }
        page.cx
            .simulate_click(point(px(300.), px(170.)), Modifiers::none());
        assert_eq!(page.letters(), letters, "a click moved the text");
        page.update(|editor, cx| editor.set_passages(Vec::new(), cx));
        assert_eq!(page.letters(), letters, "taking tints away moved the text");

        page.go_to("lamp with");
        let top = page.cursor().top() - px(10.);
        page.press("x");
        assert_ne!(page.letters(), letters);
        assert_eq!(
            above(top, page.letters()),
            above(top, letters),
            "typing moved the text above"
        );
    });
}

#[test]
fn a_scrolled_page_stays_still() {
    for mode in MODES {
        let mut page = Page::open(&sample::DRAFT.repeat(3), mode, WINDOW);
        page.scroll(px(-1500.));
        let letters = page.letters();
        let rows = page.rows().into_iter();
        let mut middle = rows.filter(|(_, row)| row.top() > px(400.) && row.top() < px(1500.));
        let (_, row) = middle
            .find(|(text, _)| text.contains("the drawers"))
            .unwrap();
        page.cx.simulate_click(row.center(), Modifiers::none());
        assert_eq!(page.letters(), letters, "a click moved the text");
        for keys in ["down", "up", "shift-right"] {
            page.press(keys);
            assert_eq!(page.letters(), letters, "{keys} moved the text");
        }

        page.press("left x");
        let top = page.cursor().top() - px(10.);
        assert_ne!(page.letters(), letters);
        let still = above(top, letters);
        assert!(still.len() > 50);
        assert_eq!(above(top, page.letters()), still);
    }
}

/// An editor with bars above and below it.
struct Framed(Entity<Editor>);

const BARS: Reach = Reach {
    above: px(90.),
    below: px(40.),
};

impl Render for Framed {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let editor = self.0.clone();
        div()
            .size_full()
            .pt(BARS.above)
            .pb(BARS.below)
            .child(editor)
    }
}

#[test]
fn text_reaches_past_the_edges_without_moving() {
    for mode in MODES {
        let mut page = Page::open(&sample::DRAFT.repeat(3), mode, WINDOW);
        let framed = page.editor.clone();
        page.cx.update(|window, cx| {
            window.replace_root(cx, |_, _| Framed(framed));
        });
        page.scroll(px(-1500.));
        let scale = page.cx.update(|window, _| window.scale_factor());
        let top = BARS.above.scale(scale);
        let bottom = (WINDOW.height - BARS.below).scale(scale);
        let is_inside =
            |letter: &Bounds<ScaledPixels>| letter.bottom() > top && letter.top() < bottom;
        let letters = page.letters();
        assert!(letters.iter().all(is_inside));

        page.update(|editor, cx| {
            editor.set_reach(BARS);
            cx.notify();
        });
        let (inside, outside): (Vec<_>, Vec<_>) = page.letters().into_iter().partition(is_inside);
        assert_eq!(inside, letters);
        assert!(outside.iter().any(|letter| letter.top() < top));
        assert!(outside.iter().any(|letter| letter.top() >= bottom));

        page.press_mouse(point(WINDOW.width / 2., BARS.above / 2.), 1);
        assert!(page.cursor().top() < BARS.above, "a click there works");
        page.drag_mouse(point(WINDOW.width / 2., BARS.above / 4.));
        page.release_mouse(point(WINDOW.width / 2., BARS.above / 4.));
        let (inside, _): (Vec<_>, Vec<_>) = page.letters().into_iter().partition(is_inside);
        assert_eq!(inside, letters, "the mouse moved the text");

        page.update(|editor, cx| {
            editor.set_reach(Reach::default());
            cx.notify();
        });
        assert_eq!(page.letters(), letters);
    }
}

#[test]
fn an_edited_page_looks_like_a_newly_opened_one() {
    for mode in MODES {
        let mut page = Page::open(sample::DRAFT, mode, WINDOW);
        page.go_to("looked up");
        page.cx.simulate_input("slowly ");
        page.go_to("bottom");
        page.cx.simulate_input("the very ");
        page.go_to("lamp with");
        page.press("enter cmd-z backspace");
        page.go_to("two planes");
        page.press("shift-right shift-right shift-right cmd-b");
        page.select(0..0);
        let text = page.text();
        let mut new = Page::open(&text, mode, WINDOW);
        assert_eq!(page.rows(), new.rows());
        assert_eq!(page.letters(), new.letters(), "{mode:?}");
    }
}

#[test]
fn passages_wrap_and_follow_edits() {
    Page::each(|page| {
        let tint = tokens().passage_tint;
        let words = |page: &mut Page| {
            let text = page.text();
            page.update(|editor, _| {
                let passages = editor.passages().iter();
                let words = passages.map(|passage| text[passage.range.clone()].to_owned());
                words.collect::<Vec<String>>()
            })
        };
        let before = words(page);
        assert_eq!(page.painted(tint).len(), 2, "the tint wraps");

        page.go_to("The kettle");
        page.cx.simulate_input("Slowly, ");
        assert_eq!(words(page), before, "typing before them");
        assert!(page.painted(tint).len() >= 2);

        let start = page.text().find("kettle").unwrap();
        let end = page.text().find("brass").unwrap();
        page.select(start..end);
        page.press("cmd-i");
        let formatted = words(page);
        assert_eq!(formatted[0].replace('*', ""), before[0].replace('*', ""));
        assert_eq!(formatted[1], before[1]);
        page.press("cmd-z");
        assert_eq!(words(page), before);

        page.go_to("looked up");
        page.press("x");
        assert_eq!(words(page)[0], before[0].replace("looked", "xlooked"));

        let start = page.text().find("the workshop looked").unwrap_or(0);
        let start = start.max(page.text().find("the workshop xlooked").unwrap_or(0));
        let end = page.text().find(", but the").unwrap();
        page.select(start..end);
        page.press("backspace");
        assert_eq!(
            words(page),
            before[1..],
            "deleting all of a passage removes it"
        );
        assert!(page.painted(tint).is_empty());
    });
}

#[test]
fn underlines_wrap_with_their_passage() {
    Page::each(|page| {
        let color = tokens().passage_line;
        let underlines = page.cx.update(|window, _| window.painted_underlines());
        let mine = underlines.iter().filter(|line| line.color == color).count();
        assert_eq!(mine, 2);
    });
}

#[test]
fn a_wavy_line_shows_under_its_passage_and_is_found_under_the_mouse() {
    Page::each(|page| {
        let words = "kettle clicked";
        let start = page.text().find(words).unwrap();
        let wavy = Passage {
            section: 0,
            range: start..start + words.len(),
            look: PassageLook::Wavy,
        };
        let mut passages = sample::passages();
        passages.push(wavy.clone());
        passages.push(Passage {
            look: PassageLook::Tint,
            ..wavy.clone()
        });
        page.update(|editor, cx| editor.set_passages(passages, cx));

        let color = tokens().wavy_line;
        let (lines, scale) = page.cx.update(|window, _| {
            let lines = window.painted_underlines().into_iter();
            let lines: Vec<_> = lines.filter(|line| line.color == color).collect();
            (lines, window.scale_factor())
        });
        assert_eq!(lines.len(), 1);
        assert!(lines[0].wavy.as_bool());
        let line = lines[0].bounds.map(|side| px(side.0 / scale));
        let on_it = point(line.center().x, line.top());
        let found = page.update(|editor, _| editor.passage_at(on_it, PassageLook::Wavy));
        assert_eq!(found, Some(wavy), "a tint drawn over it doesn't hide it");
        let beside = point(line.right() + px(40.), line.top());
        let found = page.update(|editor, _| editor.passage_at(beside, PassageLook::Wavy));
        assert_eq!(found, None);
    });
}

#[test]
fn unfinished_text_shows_but_is_not_in_the_draft() {
    Page::each(|page| {
        for place in ["tide", "looked up", "ask next", "hinges |", "Rain moved"] {
            let before = page.text();
            page.go_to(place);
            let start = page.cursor();
            page.with_input(|editor, window, cx| {
                editor.replace_and_mark_text_in_range(None, "にほん", Some(3..3), window, cx);
            });
            assert_eq!(page.text(), before);
            assert!(
                page.rows().iter().any(|(text, _)| text.contains("にほん")),
                "{place}"
            );
            assert!(page.cursor().left() > start.left() || page.cursor().top() > start.top());

            let marked = page.with_input(|editor, window, cx| {
                let marked = editor.marked_text_range(window, cx).unwrap();
                let mut adjusted = None;
                let text = editor.text_for_range(marked.clone(), &mut adjusted, window, cx);
                assert_eq!(text.as_deref(), Some("にほん"));
                let selected = editor.selected_text_range(false, window, cx).unwrap();
                assert_eq!(selected.range, marked.end..marked.end);
                let bounds = editor.bounds_for_range(marked, Bounds::default(), window, cx);
                bounds.unwrap()
            });
            assert!(close(marked.top(), start.top()) || marked.top() > start.top());

            page.with_input(|editor, window, cx| {
                editor.replace_and_mark_text_in_range(None, "日本", Some(0..2), window, cx);
                editor.replace_text_in_range(None, "日本", window, cx);
            });
            let at = before.find(place).unwrap();
            let expected = [&before[..at], "日本", &before[at..]].concat();
            assert_eq!(page.text(), expected, "{place}");
            let has_mark = page
                .with_input(|editor, window, cx| editor.marked_text_range(window, cx).is_some());
            assert!(!has_mark);
            page.press("cmd-z");
            assert_eq!(page.text(), before, "one undo takes it back");
        }
    });
}

#[test]
fn an_input_method_can_give_up_or_be_interrupted() {
    Page::each(|page| {
        let before = page.text();
        page.go_to("looked up");
        page.with_input(|editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "に", None, window, cx);
            editor.replace_and_mark_text_in_range(None, "", None, window, cx);
        });
        assert_eq!(page.text(), before);

        page.with_input(|editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "に", None, window, cx);
        });
        page.cx
            .simulate_click(point(px(300.), px(60.)), Modifiers::none());
        assert_eq!(page.text(), before.replace("looked up", "にlooked up"));
    });
}

#[test]
fn an_input_method_can_replace_text_near_the_cursor() {
    Page::each(|page| {
        let before = page.text();
        page.go_to("gutter");
        page.with_input(|editor, window, cx| {
            let cursor = editor
                .selected_text_range(false, window, cx)
                .unwrap()
                .range
                .start;
            let mut adjusted = None;
            let word = editor.text_for_range(cursor..cursor + 6, &mut adjusted, window, cx);
            assert_eq!(word.as_deref(), Some("gutter"));
            editor.replace_text_in_range(Some(cursor..cursor + 6), "drain", window, cx);
        });
        assert_eq!(page.text(), before.replace("gutter", "drain"));
    });
}

#[test]
fn the_cursor_stays_in_sight_and_scrolling_is_exact() {
    let draft = "The kettle clicked off and nobody in the workshop looked up from the bench.\n\n";
    let window = size(px(600.), px(400.));
    let mut page = Page::open(&draft.repeat(60), ViewMode::Hidden, window);
    for _ in 0..40 {
        page.press("down");
        let cursor = page.cursor();
        assert!(cursor.top() >= px(0.) && cursor.bottom() <= window.height);
    }
    let before = page.cursor();
    page.scroll(px(-37.));
    assert!(close(page.cursor().top(), before.top() - px(37.)));

    let end = page.text().len();
    page.select(end..end);
    page.cx.simulate_input(
        "It was still raining when the lamp went out. "
            .repeat(6)
            .as_str(),
    );
    let cursor = page.cursor();
    assert!(cursor.top() >= px(0.) && cursor.bottom() <= window.height);

    page.scroll(px(100_000.));
    assert!(close(page.rows()[0].1.top(), tokens().page_margin));
    page.press("down");
    let cursor = page.cursor();
    assert!(cursor.top() >= px(0.) && cursor.bottom() <= window.height);
}

#[test]
fn moves_between_sections() {
    let mut page = Page::open("One\n", ViewMode::Hidden, WINDOW);
    page.update(|editor, cx| {
        let pictures = editor.pictures.clone();
        let document = Document::new(["One\n", "Two\n"]);
        let mode = ViewMode::Hidden;
        *editor = Editor::new(document, mode, tokens(), pictures, cx);
    });
    page.cx.update(|window, cx| {
        let focus = page.editor.focus_handle(cx);
        window.focus(&focus, cx);
    });
    page.press("down down");
    assert_eq!(page.selection().head.section, 1);
    page.press("x");
    let texts = page
        .update(|editor, _| [0, 1].map(|section| editor.document().section_text(section).unwrap()));
    assert_eq!(texts, ["One\n", "xTwo\n"]);
    page.press("left left");
    assert_eq!(page.selection().head.section, 0);
}

#[test]
fn a_space_at_the_end_of_a_cell_does_not_wrap_it() {
    let draft = "| one two | b |\n|---|---|\n| three | four |\n";
    let mut page = Page::open(draft, ViewMode::Faded, WINDOW);
    let cells = page.rows().into_iter().map(|(text, _)| text);
    let cells: Vec<String> = cells.take(6).collect();
    assert_eq!(
        cells,
        [
            "| one two ",
            "| b |",
            "|---",
            "|---|",
            "| three ",
            "| four |"
        ]
    );
    assert_eq!(page.text(), draft);
}

#[test]
fn a_command_that_cannot_run_says_so() {
    let mut page = Page::open("```\ncode\n```\n", ViewMode::Hidden, WINDOW);
    let problems = page.problems();
    page.select(4..8);
    page.update(|editor, cx| editor.run(&Command::Format(Format::Bold), cx));
    assert_eq!(*problems.borrow(), ["CannotFormat"]);
}

#[test]
fn a_deletion_that_markdown_cannot_write_says_so() {
    let draft = "One[^1] two [three](a.md)\n\n[^1]: Four\n";
    let mut page = Page::open(draft, ViewMode::Hidden, WINDOW);
    let problems = page.problems();
    page.select(7..12);
    page.press("backspace");
    assert_eq!(*problems.borrow(), ["CannotDelete"]);
    assert_eq!(page.text(), draft);

    page.go_to("two");
    let place = page.cursor();
    page.select(7..12);
    page.compose("に");
    assert!(
        page.cursor().left() < place.left() + px(20.),
        "unfinished text isn't where the selection starts"
    );
    page.with_input(|editor, window, cx| {
        editor.replace_text_in_range(None, "日", window, cx);
    });
    assert_eq!(page.text(), draft.replace(" two ", "日"));
}

#[test]
fn keys_break_lines_and_format() {
    for (keys, expected) in [
        ("enter", "one\n\ntwo\n"),
        ("shift-enter", "one\ntwo\n"),
        ("cmd-shift-right cmd-b", "one**two**\n"),
        ("cmd-shift-right cmd-i", "one*two*\n"),
        ("cmd-shift-right cmd-shift-x", "one~~two~~\n"),
        ("cmd-shift-right cmd-e", "one`two`\n"),
    ] {
        let mut page = Page::open("onetwo\n", ViewMode::Hidden, WINDOW);
        page.go_to("two");
        page.press(keys);
        assert_eq!(page.text(), expected, "{keys}");
    }
}

/// Opens a draft with the selection or cursor between `⟦` and `⟧`.
fn open_at(marked: &str, mode: ViewMode, window: Size<Pixels>) -> Page {
    let start = marked.find('⟦').unwrap();
    let end = marked.find('⟧').unwrap() - '⟦'.len_utf8();
    let mut page = Page::open(&marked.replace(['⟦', '⟧'], ""), mode, window);
    page.select(start..end);
    page
}

/// The draft with `⟦` and `⟧` around the selection.
fn marked(page: &mut Page) -> String {
    let selection = page.selection();
    let mut text = page.text();
    text.insert(selection.end().offset, '⟧');
    text.insert(selection.start().offset, '⟦');
    text
}

fn check_keys(mode: ViewMode, cases: &[(&str, &str, &str)]) {
    for (before, keys, after) in cases {
        let mut page = open_at(before, mode, WINDOW);
        page.press(keys);
        assert_eq!(marked(&mut page), *after, "{mode:?}, {keys} in {before:?}");
    }
}

#[test]
fn keys_move_by_words_paragraphs_and_the_draft() {
    let cases = [
        ("one two, th⟦⟧ree\n", "alt-left", "one two, ⟦⟧three\n"),
        ("one two, ⟦⟧three\n", "alt-left", "one ⟦⟧two, three\n"),
        ("one⟦⟧ two, three\n", "alt-right", "one two⟦⟧, three\n"),
        ("one two⟦⟧, three\n", "alt-shift-left", "one ⟦two⟧, three\n"),
        ("one ⟦⟧two\n", "alt-shift-right", "one ⟦two⟧\n"),
        (
            "one ⟦two three⟧ four\n",
            "alt-left",
            "⟦⟧one two three four\n",
        ),
        ("one ⟦two⟧ three\n", "alt-right", "one two three⟦⟧\n"),
        ("one⟦⟧\n\ntwo three\n", "alt-right", "one\n\ntwo⟦⟧ three\n"),
        ("one\n\n⟦⟧two\n", "alt-left", "⟦⟧one\n\ntwo\n"),
        ("one two⟦⟧", "alt-right", "one two⟦⟧"),
        ("one\n\ntwo th⟦⟧ree\n", "alt-up", "one\n\n⟦⟧two three\n"),
        ("one\n\n⟦⟧two\n", "alt-up", "⟦⟧one\n\ntwo\n"),
        ("on⟦⟧e\n\ntwo\n", "alt-down", "one⟦⟧\n\ntwo\n"),
        ("one⟦⟧\n\ntwo\n", "alt-down", "one\n\ntwo⟦⟧\n"),
        (
            "one\n\ntwo th⟦⟧ree\n",
            "alt-shift-up",
            "one\n\n⟦two th⟧ree\n",
        ),
        ("on⟦⟧e two\n", "alt-shift-down", "on⟦e two⟧\n"),
        ("one two⟦⟧\n", "ctrl-a", "⟦⟧one two\n"),
        ("one\n\n⟦⟧two\n", "ctrl-a", "one\n\n⟦⟧two\n"),
        ("⟦⟧one two\n", "ctrl-e", "one two⟦⟧\n"),
        ("one\n\nt⟦⟧wo\n\nthree", "cmd-up", "⟦⟧one\n\ntwo\n\nthree"),
        ("one\n\nt⟦⟧wo\n\nthree", "cmd-down", "one\n\ntwo\n\nthree⟦⟧"),
        (
            "one\n\nt⟦⟧wo\n\nthree",
            "cmd-shift-up",
            "⟦one\n\nt⟧wo\n\nthree",
        ),
        (
            "one\n\nt⟦⟧wo\n\nthree",
            "cmd-shift-down",
            "one\n\nt⟦wo\n\nthree⟧",
        ),
        (
            "one\n\nt⟦⟧wo\n\nthree",
            "shift-home",
            "⟦one\n\nt⟧wo\n\nthree",
        ),
        (
            "one\n\nt⟦⟧wo\n\nthree",
            "shift-end",
            "one\n\nt⟦wo\n\nthree⟧",
        ),
        ("one\n\nt⟦⟧wo\n", "home end", "one\n\nt⟦⟧wo\n"),
        ("one\n\nt⟦⟧wo\n\nthree", "cmd-a", "⟦one\n\ntwo\n\nthree⟧"),
        ("on⟦⟧e\n\ntwo\n", "ctrl-f", "one⟦⟧\n\ntwo\n"),
        ("on⟦⟧e\n\ntwo\n", "ctrl-b", "o⟦⟧ne\n\ntwo\n"),
        ("⟦⟧one\n\ntwo\n", "ctrl-n ctrl-n", "one\n\n⟦⟧two\n"),
        ("one\n\n⟦⟧two\n", "ctrl-p ctrl-p", "⟦⟧one\n\ntwo\n"),
    ];
    for mode in MODES {
        check_keys(mode, &cases);
    }
    check_keys(
        ViewMode::Hidden,
        &[
            (
                "one **tw⟦⟧o** three\n",
                "alt-shift-left",
                "one ⟦**tw⟧o** three\n",
            ),
            ("- one\n- ⟦⟧two\n", "alt-up", "- ⟦⟧one\n- two\n"),
        ],
    );
    let code = "```\none two\nthr⟦⟧ee\n```\n";
    for mode in MODES {
        check_keys(mode, &[(code, "alt-up", "```\none two\n⟦⟧three\n```\n")]);
    }
}

#[test]
fn keys_delete_words_and_rows() {
    let cases = [
        ("one two⟦⟧ three\n", "alt-backspace", "one ⟦⟧ three\n"),
        ("one⟦⟧ two three\n", "alt-delete", "one⟦⟧ three\n"),
        ("one t⟦wo⟧ three\n", "alt-backspace", "one t⟦⟧ three\n"),
        ("one two⟦⟧ three\n", "cmd-backspace", "⟦⟧ three\n"),
        ("one t⟦wo⟧ three\n", "cmd-backspace", "one t⟦⟧ three\n"),
        ("# ⟦⟧one\n", "cmd-backspace", "⟦⟧one\n"),
        ("one⟦⟧ two\n", "ctrl-k", "one⟦⟧\n"),
        ("one⟦⟧ two\n", "ctrl-d", "one⟦⟧two\n"),
        ("one⟦⟧ two\n", "ctrl-h", "on⟦⟧ two\n"),
    ];
    let joined = [
        ("one\n\n⟦⟧two\n", "cmd-backspace", "one⟦⟧two\n"),
        ("one⟦⟧\n\ntwo\n", "ctrl-k", "one⟦⟧two\n"),
    ];
    check_keys(ViewMode::Hidden, &joined);
    for mode in MODES {
        check_keys(mode, &cases);
        for (before, keys, _) in &cases {
            let keys = [keys, " cmd-z"].concat();
            check_keys(mode, &[(before, &keys, before)]);
        }
    }
}

#[test]
fn shift_makes_no_difference_to_keys_that_delete() {
    let cases = [
        ("one two⟦⟧ three\n", "shift-backspace", "one tw⟦⟧ three\n"),
        ("one two⟦⟧ three\n", "shift-delete", "one two⟦⟧three\n"),
        ("one two⟦⟧ three\n", "alt-shift-backspace", "one ⟦⟧ three\n"),
        ("one two⟦⟧ three\n", "alt-shift-delete", "one two⟦⟧\n"),
        ("one two⟦⟧ three\n", "cmd-shift-backspace", "⟦⟧ three\n"),
        ("one two⟦⟧ three\n", "ctrl-shift-h", "one tw⟦⟧ three\n"),
        ("one two⟦⟧ three\n", "ctrl-shift-d", "one two⟦⟧three\n"),
        ("one two⟦⟧ three\n", "ctrl-shift-k", "one two⟦⟧\n"),
        ("one two⟦⟧ three\n", "ctrl-backspace", "one tw⟦⟧ three\n"),
        ("one t⟦wo⟧ three\n", "shift-backspace", "one t⟦⟧ three\n"),
    ];
    for mode in MODES {
        check_keys(mode, &cases);
    }
}

#[test]
fn enter_works_with_option_and_control() {
    let cases = [
        ("one⟦⟧two\n", "alt-enter", "one\n\n⟦⟧two\n"),
        ("one⟦⟧two\n", "alt-shift-enter", "one\n\n⟦⟧two\n"),
        ("one⟦⟧two\n", "ctrl-enter", "one\n⟦⟧two\n"),
        ("one⟦⟧two\n", "ctrl-shift-enter", "one\n⟦⟧two\n"),
    ];
    for mode in MODES {
        check_keys(mode, &cases);
    }
}

#[test]
fn control_and_shift_select() {
    let cases = [
        ("one two⟦⟧\n", "ctrl-shift-a", "⟦one two⟧\n"),
        ("⟦⟧one two\n", "ctrl-shift-e", "⟦one two⟧\n"),
        ("one ⟦⟧two\n", "ctrl-shift-f", "one ⟦t⟧wo\n"),
        ("one ⟦⟧two\n", "ctrl-shift-b", "one⟦ ⟧two\n"),
        ("- ⟦⟧one\n- two\n", "ctrl-shift-n", "- ⟦one\n- ⟧two\n"),
        ("- one\n- ⟦⟧two\n", "ctrl-shift-p", "- ⟦one\n- ⟧two\n"),
    ];
    check_keys(ViewMode::Hidden, &cases);
}

#[test]
fn deleting_to_the_start_of_a_row_stops_where_the_text_wraps() {
    let sentence = "The kettle clicked off and nobody in the workshop looked up from the bench. ";
    let draft = sentence.repeat(4);
    for mode in MODES {
        let mut page = Page::open(&draft, mode, size(px(600.), px(400.)));
        let first = page.rows()[0].0.clone();
        let second = page.rows()[1].0.clone();
        let place = first.len() + second.find(' ').unwrap();
        page.select(place..place);
        page.press("cmd-backspace");
        assert_eq!(
            page.text(),
            [&draft[..first.len()], &draft[place..]].concat()
        );
        assert_eq!(page.selection().head.offset, first.len());
        page.press("cmd-z");
        assert_eq!(page.text(), draft);

        page.press("cmd-right cmd-backspace");
        let after = [&draft[..first.len()], &draft[first.len() + second.len()..]].concat();
        assert_eq!(page.text(), after);
    }
}

#[test]
fn keys_change_blocks_and_the_view() {
    let cases = [
        ("cmd-alt-1", "# one\n"),
        ("cmd-alt-2", "## one\n"),
        ("cmd-alt-3", "### one\n"),
        ("cmd-alt-4", "#### one\n"),
        ("cmd-alt-5", "##### one\n"),
        ("cmd-alt-6", "###### one\n"),
        ("cmd-alt-2 cmd-alt-0", "one\n"),
        ("cmd-shift-7", "1. one\n"),
        ("cmd-&", "1. one\n"),
        ("cmd-shift-8", "- one\n"),
        ("cmd-*", "- one\n"),
        ("cmd-shift-9", "> one\n"),
        ("cmd-(", "> one\n"),
    ];
    for mode in MODES {
        for (keys, after) in cases {
            let mut page = Page::open("one\n", mode, WINDOW);
            page.press(keys);
            assert_eq!(page.text(), after, "{keys}");
        }
    }
    let mut page = Page::open("**one**\n", ViewMode::Hidden, WINDOW);
    let shown = page.rows()[0].0.clone();
    page.press("cmd-/");
    assert_eq!(page.rows()[0].0, "**one**");
    page.press("cmd-/");
    assert_eq!(page.rows()[0].0, shown);
}

#[test]
fn keys_make_tasks_and_code() {
    let cases = [
        ("⟦⟧one\n", "cmd-shift-l", "- [ ] ⟦⟧one\n"),
        ("- [ ] ⟦⟧one\n", "cmd-shift-u", "- [x] ⟦⟧one\n"),
        (
            "- [x] o⟦ne\n- [ ] tw⟧o\n",
            "cmd-shift-u",
            "- [x] o⟦ne\n- [x] tw⟧o\n",
        ),
        ("one\n\n⟦two⟧\n", "cmd-alt-c", "one\n\n```\ntwo⟦⟧\n```\n"),
    ];
    check_keys(ViewMode::Hidden, &cases);
}

#[test]
fn a_click_on_a_check_box_ticks_it_and_leaves_the_cursor() {
    let gap = tokens().marker_gap;
    for mode in MODES {
        let mut page = Page::open("- [ ] one\n- [x] two\n", mode, WINDOW);
        let row = page.rows()[0].1;
        let on_box = point(row.left() - gap * 2., row.center().y);
        page.go_to("wo");
        page.press_mouse(on_box, 1);
        page.release_mouse(on_box);
        if mode == ViewMode::Hidden {
            assert_eq!(marked(&mut page), "- [x] one\n- [x] t⟦⟧wo\n");
            let beside = point(row.left() - tokens().indent + px(1.), row.center().y);
            page.press_mouse(beside, 1);
            page.release_mouse(beside);
            assert_eq!(page.text(), "- [x] one\n- [x] two\n", "beside the box");
            page.press_mouse(on_box, 1);
            page.drag_mouse(row.center());
            page.release_mouse(row.center());
            assert_eq!(page.text(), "- [x] one\n- [x] two\n", "a drag from the box");
            page.press("cmd-z");
            assert_eq!(page.text(), "- [ ] one\n- [x] two\n");
        } else {
            assert_eq!(marked(&mut page), "⟦⟧- [ ] one\n- [x] two\n");
        }
    }
}

impl Page {
    fn copied(&self) -> Option<String> {
        self.cx.read_from_clipboard()?.text()
    }

    fn events(&mut self) -> Rc<RefCell<Vec<EditorEvent>>> {
        let events = Rc::new(RefCell::new(Vec::new()));
        self.cx.update(|_, cx| {
            let events = events.clone();
            let subscription = cx.subscribe(&self.editor, move |_, event: &EditorEvent, _| {
                events.borrow_mut().push(*event);
            });
            subscription.detach();
        });
        events
    }
}

#[test]
fn keys_copy_cut_and_paste() {
    for mode in MODES {
        let mut page = open_at("one **two ⟦three⟧ four**\n", mode, WINDOW);
        page.press("cmd-c");
        assert_eq!(page.copied().as_deref(), Some("**three**"));
        assert_eq!(marked(&mut page), "one **two ⟦three⟧ four**\n");

        page.press("cmd-x");
        assert_eq!(page.copied().as_deref(), Some("**three**"));
        assert_eq!(page.text(), "one **two  four**\n");
        page.press("cmd-z");
        assert_eq!(marked(&mut page), "one **two ⟦three⟧ four**\n");

        page.press("cmd-up cmd-c cmd-x");
        assert_eq!(
            page.copied().as_deref(),
            Some("**three**"),
            "nothing was selected"
        );
        assert_eq!(page.text(), "one **two three four**\n");

        page.press("cmd-v");
        assert_eq!(page.text(), "**three**one **two three four**\n");
        page.press("cmd-z");
        assert_eq!(
            page.text(),
            "one **two three four**\n",
            "a paste is one step"
        );
    }
}

#[test]
fn a_clipboard_without_text_pastes_nothing() {
    let mut page = open_at("one ⟦two⟧\n", ViewMode::Hidden, WINDOW);
    page.press("cmd-v");
    page.cx
        .write_to_clipboard(ClipboardItem::new_string(String::new()));
    page.press("cmd-v");
    assert_eq!(marked(&mut page), "one ⟦two⟧\n");
}

#[test]
fn a_cut_that_markdown_cannot_write_leaves_the_clipboard_alone() {
    let draft = "One[^1]⟦ two ⟧[three](a.md)\n\n[^1]: Four\n";
    let mut page = open_at(draft, ViewMode::Hidden, WINDOW);
    page.cx
        .write_to_clipboard(ClipboardItem::new_string("before".into()));
    let problems = page.problems();
    page.press("cmd-x");
    assert_eq!(*problems.borrow(), ["CannotDelete"]);
    assert_eq!(page.copied().as_deref(), Some("before"));
    assert_eq!(marked(&mut page), draft);
}

const LONG_PARAGRAPH: &str =
    "The kettle clicked off and nobody in the workshop looked up from the bench.\n\n";

#[test]
fn page_keys_move_by_what_fits_in_the_window() {
    let window = size(px(600.), px(400.));
    for mode in MODES {
        let mut page = Page::open(&LONG_PARAGRAPH.repeat(40), mode, window);
        page.press("right right right");
        let mut before = page.cursor();
        let start = page.selection().head;
        let mut offsets = vec![start.offset];
        loop {
            page.press("pagedown");
            let cursor = page.cursor();
            let offset = page.selection().head.offset;
            if offset == *offsets.last().unwrap() {
                break;
            }
            assert!(offset > *offsets.last().unwrap());
            assert!(px(0.) <= cursor.top() && cursor.bottom() <= window.height);
            offsets.push(offset);
            before = cursor;
        }
        assert!((8..40).contains(&offsets.len()), "{}", offsets.len());
        assert_eq!(*offsets.last().unwrap(), page.text().len());
        assert_eq!(page.cursor(), before);

        page.press("pageup shift-pageup");
        let selection = page.selection();
        assert!(selection.head < selection.anchor && selection.anchor.offset < page.text().len());
        for _ in 0..offsets.len() {
            page.press("pageup");
        }
        assert_eq!(page.selection().head.offset, 0);
    }
}

#[test]
fn home_and_end_scroll_and_leave_the_cursor() {
    let window = size(px(600.), px(400.));
    let draft = LONG_PARAGRAPH.repeat(20) + &"a line of code. ".repeat(200);
    let mut page = Page::open(&draft, ViewMode::Hidden, window);
    page.press("end");
    assert_eq!(page.selection().head.offset, 0);
    let margin = tokens().page_margin;
    let bottom = page.rows().last().unwrap().1.bottom();
    assert!(close(bottom, window.height - margin), "{bottom}");
    page.press("home");
    assert!(close(page.rows()[0].1.top(), margin));
}

impl Page {
    /// Where the middle of a letter is.
    fn letter(&mut self, words: &str) -> gpui::Point<Pixels> {
        let start = self.text().find(words).unwrap();
        self.select(start..start);
        let left = self.cursor();
        self.press("right");
        let right = self.cursor();
        point((left.left() + right.left()) / 2., left.center().y)
    }

    fn press_mouse(&mut self, position: gpui::Point<Pixels>, click_count: usize) {
        self.cx.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count,
            ..MouseDownEvent::default()
        });
        self.cx.run_until_parked();
    }

    fn drag_mouse(&mut self, position: gpui::Point<Pixels>) {
        let none = Modifiers::none();
        self.cx
            .simulate_mouse_move(position, MouseButton::Left, none);
    }

    fn release_mouse(&mut self, position: gpui::Point<Pixels>) {
        let none = Modifiers::none();
        self.cx.simulate_mouse_up(position, MouseButton::Left, none);
    }
}

#[test]
fn two_clicks_select_a_word_and_three_a_paragraph() {
    for mode in MODES {
        let mut page = Page::open("One two, three.\n\nFour five\n", mode, WINDOW);
        for letter in ["two", "wo,", "o, "] {
            let place = page.letter(letter);
            page.press_mouse(place, 2);
            assert_eq!(page.selected_text(), "two", "a click on {letter:?}");
            page.release_mouse(place);
        }
        let place = page.letter("wo,");
        page.press_mouse(place, 3);
        assert_eq!(page.selected_text(), "One two, three.");
        page.release_mouse(place);
        page.press("cmd-c");
        assert_eq!(page.copied().as_deref(), Some("One two, three."));
    }
}

#[test]
fn a_drag_after_two_clicks_selects_whole_words() {
    let mut page = Page::open("One two three four five\n", ViewMode::Hidden, WINDOW);
    let [first, middle, last] = ["ne two", "hree", "our"].map(|letter| page.letter(letter));
    page.press_mouse(middle, 2);
    page.drag_mouse(last);
    assert_eq!(page.selected_text(), "three four");
    page.drag_mouse(first);
    assert_eq!(page.selected_text(), "One two three");
    page.drag_mouse(middle);
    assert_eq!(page.selected_text(), "three");
    page.release_mouse(middle);
}

#[test]
fn dragging_past_the_edge_scrolls_until_the_button_is_up() {
    let window = size(px(600.), px(400.));
    let mut page = Page::open(&LONG_PARAGRAPH.repeat(40), ViewMode::Hidden, window);
    let start = page.letter("kettle");
    page.press_mouse(start, 1);
    page.drag_mouse(point(px(300.), window.height + px(60.)));
    let wait = |page: &mut Page, milliseconds| {
        let duration = std::time::Duration::from_millis(milliseconds);
        page.cx.executor().advance_clock(duration);
        page.cx.run_until_parked();
    };
    let mut selected = page.selected_text().len();
    for _ in 0..5 {
        for _ in 0..20 {
            wait(&mut page, 30);
        }
        let now = page.selected_text().len();
        assert!(now > selected, "it didn't scroll on");
        selected = now;
    }
    let inside = point(px(300.), px(200.));
    page.drag_mouse(inside);
    let still = page.rows();
    wait(&mut page, 300);
    assert_eq!(
        page.rows(),
        still,
        "it scrolled with the mouse in the window"
    );

    page.drag_mouse(point(px(300.), px(-500.)));
    for _ in 0..200 {
        wait(&mut page, 30);
    }
    assert!(close(page.rows()[0].1.top(), tokens().page_margin));
    page.release_mouse(inside);
    page.press("cmd-down");
    let still = page.rows();
    wait(&mut page, 300);
    assert_eq!(page.rows(), still, "it scrolled after the button was up");
}

#[test]
fn an_editor_says_when_the_draft_changes() {
    for mode in MODES {
        let mut page = open_at("one ⟦two⟧ three\n", mode, WINDOW);
        let events = page.events();
        let happened = || events.borrow_mut().split_off(0);

        page.compose("に");
        page.compose("にほ");
        assert_eq!(happened(), [], "unfinished text isn't in the draft");
        page.compose("");
        assert_eq!(happened(), []);
        page.compose("にほ");
        page.with_input(|editor, window, cx| {
            editor.replace_text_in_range(None, "日本", window, cx);
        });
        assert_eq!(happened(), [EditorEvent::TextChanged]);

        for keys in [
            "x",
            "enter",
            "backspace",
            "cmd-z",
            "cmd-shift-z",
            "cmd-alt-1",
        ] {
            page.press(keys);
            assert_eq!(happened(), [EditorEvent::TextChanged], "{keys}");
        }
        for keys in ["left", "cmd-a", "cmd-down", "up"] {
            page.press(keys);
            assert_eq!(happened(), [EditorEvent::CursorMoved], "{keys}");
        }
        for keys in ["cmd-/", "cmd-b"] {
            page.press(keys);
            assert_eq!(happened(), [EditorEvent::ViewpointChanged], "{keys}");
        }
        page.press("cmd-c");
        assert_eq!(happened(), []);
        page.update(|editor, cx| editor.reload(0, "four\n", cx).unwrap());
        assert_eq!(happened(), [], "the app knows what it put there");
    }
}

#[test]
fn a_reloaded_draft_keeps_the_page_the_cursor_and_the_passages() {
    let window = size(px(600.), px(400.));
    for mode in MODES {
        let draft = LONG_PARAGRAPH.repeat(20) + "Rain moved over the roof.\n";
        let mut page = Page::open(&draft, mode, window);
        page.go_to("moved");
        let range = draft.find("roof").unwrap()..draft.len() - 2;
        let passage = Passage {
            section: 0,
            range,
            look: PassageLook::Tint,
        };
        page.update(|editor, cx| editor.set_passages(vec![passage], cx));
        page.scroll(px(100.));
        let seen = page.cursor();

        let theirs = ["A line from another app.\n\n", &draft].concat();
        page.update(|editor, cx| editor.reload(0, &theirs, cx).unwrap());
        assert_eq!(page.text(), theirs);
        assert_eq!(page.selection().head.offset, theirs.find("moved").unwrap());
        assert!(close(page.cursor().top(), seen.top()), "the page moved");
        let passage = page.update(|editor, _| editor.passages()[0].range.clone());
        assert_eq!(&theirs[passage], "roof");

        page.press("cmd-z");
        assert_eq!(page.text(), draft, "undo brings back the draft from before");
    }
}

#[test]
fn an_editor_goes_back_to_a_place_from_another_one() {
    let window = size(px(600.), px(400.));
    for mode in MODES {
        let draft = LONG_PARAGRAPH.repeat(20) + "Rain moved over the roof.\n";
        let mut page = Page::open(&draft, mode, window);
        page.go_to("moved");
        page.press("shift-alt-right");
        page.scroll(px(100.));
        let (seen, place) = (
            page.cursor(),
            page.update(|editor, _| editor.writer_place()),
        );

        let mut again = Page::open(&draft, mode, window);
        let events = Rc::new(RefCell::new(0));
        let editor = again.editor.clone();
        let _events = again.cx.update(|_, cx| {
            let events = events.clone();
            cx.subscribe(&editor, move |_, _: &EditorEvent, _| {
                *events.borrow_mut() += 1
            })
        });
        again.update(|editor, cx| editor.go_back_to(place, cx));
        assert_eq!(again.selected_text(), "moved");
        assert_eq!(again.update(|editor, _| editor.writer_place()), place);
        assert!(close(again.cursor().top(), seen.top()), "the page moved");
        assert_eq!(*events.borrow(), 0);

        let mut shorter = Page::open("日本", mode, window);
        shorter.update(|editor, cx| editor.go_back_to(place, cx));
        assert_eq!(shorter.selection().head.offset, "日本".len());
        let inside = Position {
            section: 3,
            offset: 4,
        };
        let place = EditorPlace {
            selection: Selection {
                anchor: inside,
                head: inside,
            },
            page: inside,
            page_top: px(0.),
        };
        shorter.update(|editor, cx| editor.go_back_to(place, cx));
        assert_eq!(shorter.selection().head.offset, "日".len());
    }
}

#[test]
fn an_editor_goes_back_only_to_places_for_the_cursor() {
    for draft in [
        "one\r\ntwo\r\n",
        "a👩‍👩‍👧b 🇯🇵🇫🇷",
        "e\u{301}x\n\n日本",
        "**bold** and *more*, `code` &amp; [a link](https://example.com)\n",
        "- [ ] item\n\n> # quote\n\n```\ncode\n```\n",
        "",
    ] {
        for mode in MODES {
            let mut page = Page::open(draft, mode, WINDOW);
            let mut places = BTreeSet::from([0, draft.len()]);
            for (start, is_forward) in [(0, true), (draft.len(), false)] {
                page.select(start..start);
                for _ in draft.chars() {
                    page.update(|editor, cx| editor.move_beside(is_forward, false, cx));
                    places.insert(page.selection().head.offset);
                }
            }
            for offset in 0..=draft.len() + 1 {
                let position = |offset| Position { section: 0, offset };
                for (anchor, head) in [(offset, offset), (0, offset), (offset, 0)] {
                    let place = EditorPlace {
                        selection: Selection {
                            anchor: position(anchor),
                            head: position(head),
                        },
                        page: position(offset),
                        page_top: px(0.),
                    };
                    let selection = page.update(|editor, cx| {
                        editor.go_back_to(place, cx);
                        editor.writer_place().selection
                    });
                    for (wanted, end) in [(anchor, selection.anchor), (head, selection.head)] {
                        let case = format!("{draft:?} {mode:?} {wanted} {end:?}");
                        assert!(places.contains(&end.offset), "{case}");
                        assert!(!places.contains(&wanted) || end.offset == wanted, "{case}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_reload_keeps_unfinished_text() {
    for mode in MODES {
        for (before, finished) in [
            ("one ⟦⟧two\n", "zero one 日本two\n"),
            ("one ⟦two⟧\n", "zero one 日本\n"),
        ] {
            let mut page = open_at(before, mode, WINDOW);
            page.compose("にほ");
            page.update(|editor, cx| editor.reload(0, "zero one two\n", cx).unwrap());
            assert_eq!(page.text(), "zero one two\n");
            let shown: String = page.rows().into_iter().map(|(text, _)| text).collect();
            assert_eq!(shown, finished.trim().replace("日本", "にほ"));
            page.compose("にほん");
            page.with_input(|editor, window, cx| {
                editor.replace_text_in_range(None, "日本", window, cx);
            });
            assert_eq!(page.text(), finished);
        }
        let mut page = open_at("one ⟦two⟧\n", mode, WINDOW);
        page.compose("に");
        page.update(|editor, cx| editor.reload(0, "one\n", cx).unwrap());
        page.compose("");
        assert_eq!(page.text(), "one\n", "what another app deleted came back");
    }
}

#[test]
fn a_pause_ends_an_undo_step() {
    let mut page = open_at("one⟦⟧\n", ViewMode::Hidden, WINDOW);
    page.press("x x");
    page.update(|editor, _| editor.end_run());
    page.press("y y cmd-z");
    assert_eq!(page.text(), "onexx\n");
}

#[test]
fn tab_and_shift_tab_move_items_and_indent_paragraphs() {
    let mut page = Page::open("- one\n- two\n", ViewMode::Hidden, WINDOW);
    page.go_to("two");
    page.press("tab");
    assert_eq!(page.text(), "- one\n  - two\n");
    page.press("shift-tab");
    assert_eq!(page.text(), "- one\n- two\n");

    let mut page = Page::open("one\n", ViewMode::Hidden, WINDOW);
    page.go_to("one");
    page.press("tab tab");
    assert_eq!(page.text(), "\u{2003}\u{2003}one\n");
    page.press("shift-tab");
    assert_eq!(page.text(), "\u{2003}one\n");
}

/// Has every kind of block, with and without text, and inside each other.
const EVERY_KIND: &str = "\
# \n
- one
- \n  - nested
- \n
  below
- two

  second paragraph

  - deep
    1. deeper

10. ten
11. \n
- [ ] \n- [x] done

> \n
> a **b**
> \n> - q
>   - r

```
```

- ```
  code

  more
  ```
- # heading
- > quote
- ***
- | a |  |
  |---|---|
  | b | c |

[^1]: \n
[^2]: - item

    later[^1]

---

end\n\n\n";

/// The cursor in every place that Right goes to from the start.
fn walk(page: &mut Page) -> Vec<(Position, Bounds<Pixels>)> {
    page.select(0..0);
    let mut places = vec![(page.selection().head, page.cursor())];
    loop {
        page.press("right");
        let head = page.selection().head;
        let (last, last_cursor) = places[places.len() - 1];
        if head == last {
            return places;
        }
        let cursor = page.cursor();
        assert_ne!(cursor, last_cursor, "it looked stuck at {head:?}");
        places.push((head, cursor));
    }
}

#[test]
fn the_cursor_goes_everywhere_in_every_kind_of_block() {
    for mode in MODES {
        eprintln!("{mode:?}");
        let mut page = Page::open(EVERY_KIND, mode, size(px(760.), px(2400.)));
        check_every_text_has_rows(&mut page, "every kind");
        let places = walk(&mut page);
        assert_eq!(places[places.len() - 1].0.offset, EVERY_KIND.len());
        for (_, cursor) in places.iter().rev().skip(1) {
            page.press("left");
            assert_eq!(page.cursor(), *cursor);
        }
        for (_, cursor) in &places {
            let place = cursor.center() + point(px(0.4), px(0.));
            page.cx.simulate_click(place, Modifiers::none());
            assert_eq!(page.cursor(), *cursor);
        }

        let mut levels: Vec<Pixels> = page.rows().iter().map(|(_, row)| row.top()).collect();
        levels.dedup_by(|one, other| close(*one, *other));
        page.select(0..0);
        for _ in 1..levels.len() {
            let above = page.cursor();
            page.press("down");
            assert!(page.cursor().top() > above.top());
        }
        assert_eq!(page.selection().head.offset, EVERY_KIND.len());
    }
}

#[test]
fn typed_text_shows_at_the_cursor_in_every_kind_of_block() {
    for mode in MODES {
        eprintln!("{mode:?}");
        let mut page = Page::open(EVERY_KIND, mode, size(px(760.), px(2400.)));
        let is_letter = |at: usize| {
            EVERY_KIND
                .as_bytes()
                .get(at)
                .is_some_and(u8::is_ascii_alphabetic)
        };
        let mut places: Vec<usize> = walk(&mut page)
            .into_iter()
            .map(|(place, _)| place.offset)
            .collect();
        places.retain(|at| *at == 0 || !is_letter(*at) || !is_letter(at - 1));
        for at in places {
            for keys in ["x", "enter x", "shift-enter x", "backspace x", "delete x"] {
                page.select(at..at);
                page.press(keys);
                let text = page.text();
                let head = page.selection().head;
                let shown = page.update(|editor, _| {
                    let view = editor.view(0).unwrap();
                    let place = view.screen_position(head.offset);
                    view.blocks().get(place.block).unwrap().text[..place.offset].to_owned()
                });
                assert!(shown.ends_with('x'), "{keys} at {at} gives {text:?}");
                let cursor = page.cursor();
                let is_in_row = page.rows().into_iter().any(|(text, row)| {
                    text.contains('x') && row.contains(&(cursor.center() - point(px(1.), px(0.))))
                });
                assert!(is_in_row, "{keys} at {at} gives {text:?}");
                for _ in 0..4 {
                    if page.text() != EVERY_KIND {
                        page.press("cmd-z");
                    }
                }
                assert_eq!(page.text(), EVERY_KIND, "{keys} at {at}");
            }
        }
    }
}

#[test]
fn a_screen_reader_gets_the_text_by_rows() {
    Page::each(|page| {
        page.cx.simulate_accessibility_activation();
        page.go_to("looked up");
        let tree = page
            .cx
            .update(|window, _| window.debug_a11y_tree_json())
            .unwrap();
        assert!(tree.contains("MultilineTextInput"));
        let rows = page.rows();
        assert_eq!(tree.matches("\"TextRun\"").count(), rows.len());
        for (text, _) in rows {
            let text = text.replace('\u{fffc}', "A lamp on a bench");
            let runs = [format!("\"{text}\""), format!("\"{text}\\n\"")];
            let has_run = runs.iter().any(|run| tree.contains(run));
            assert!(has_run, "no run has {text:?}");
        }
    });
}

#[test]
fn a_screen_reader_can_ask_for_any_place() {
    Page::each(|page| {
        page.cx.simulate_accessibility_activation();
        for words in ["low", "tide", "bench. She", "hinges |", "Nobody"] {
            page.go_to(words);
            page.press("right left");
            let selection = page.selection();
            page.update(|editor, _| {
                let runs = editor.text_runs.clone();
                let position = runs.borrow().selected_positions().unwrap().1;
                let (section, screen) = runs.borrow().screen_position(&position).unwrap();
                let shown = editor.screen_position(selection.head).unwrap();
                assert_eq!((section, screen), (0, shown), "{words}");
            });
        }
    });
}

#[test]
fn changes_are_found_around_text_that_stays() {
    let moved = |old: &str, new: &str, words: &str| {
        let changes = changes(old, new, 4);
        let start = old.find(words).unwrap();
        let from = follow(&changes, start, true);
        let to = follow(&changes, start + words.len(), false);
        new[from..to].to_owned()
    };
    assert_eq!(moved("one two three", "one xtwo three", "three"), "three");
    assert_eq!(moved("one two three", "one two xthree", "two"), "two");
    assert_eq!(moved("one two three", "one *two three*", "two"), "two");
    assert_eq!(moved("one *two three*", "one two three", "two"), "two");
    assert_eq!(moved("one two three", "one txwo three", "two"), "txwo");
    assert_eq!(moved("one two three", "one three", "two"), "");
    assert_eq!(moved("ああい う", "ああああ う", "う"), "う");
}

/// Drafts that are easy to lay out wrong.
const ODD_DRAFTS: [&str; 12] = [
    "| a | b |\n|---|---|\n| x | y | z |\n",
    "| a | b |\n|---|---|\n| x | y | z | more | cells |\n| only |\n| **p** | r |\n",
    "> | a |\n> |---|\n> | b | c |\n",
    "- one\n\n  | a |\n  |---|\n  | b | c |\n  d\n",
    "|a|\n|-|\n||\n",
    "| a | b |\n|---|\n| c |\n",
    "---\ntitle: One\n---\n\nTwo\n",
    "```\none\n\n\ntwo\n```\n",
    "<div>\none\n</div>\n\n<!-- two -->\n",
    "> one\n>\n> - two\n>\n>   ```\n>   three\n>   ```\n",
    "One  \ntwo\\\nthree\n***\n~~four~~ five[^1]\n\n[^1]: Six\n\n    seven\n",
    "\n\n\none\n\n\n\n",
];

fn check_every_text_has_rows(page: &mut Page, name: &str) {
    page.update(|editor, _| {
        let frame = editor.frame.take().unwrap();
        let view = editor.view(0).unwrap();
        let mut shown = Vec::new();
        for placed in &frame.pieces {
            let geometry = placed.geometry(&editor.layout);
            let geometry = geometry.unwrap_or_else(|| panic!("{name:?} has no geometry"));
            let mut cells = HashSet::new();
            for leaf in &placed.piece.leaves {
                let is_new = cells.insert((leaf.row, leaf.column));
                assert!(is_new || !matches!(placed.piece.kind, PieceKind::Table { .. }));
            }
            let is_apart = |row: &Row, other: &Row| {
                row.leaf == other.leaf || !row.bounds.intersects(&other.bounds)
            };
            for (index, row) in geometry.rows().iter().enumerate() {
                let mut later = geometry.rows().iter().skip(index + 1);
                assert!(later.all(|other| is_apart(row, other)), "{name:?} overlaps");
            }
            for (index, leaf) in placed.piece.leaves.iter().enumerate() {
                let rows: Vec<_> = geometry
                    .rows()
                    .iter()
                    .filter(|row| row.leaf == index)
                    .collect();
                assert_eq!(rows[0].range.start, 0, "{name:?}");
                assert_eq!(rows[rows.len() - 1].range.end, leaf.text.len(), "{name:?}");
                let block = placed.blocks.start + leaf.block;
                shown.resize(shown.len().max(block + 1), String::new());
                shown[block] += &leaf.text;
            }
        }
        let blocks: Vec<_> = view.blocks().iter().map(|block| &block.text).collect();
        assert_eq!(shown.iter().collect::<Vec<_>>(), blocks, "{name:?}");
        for offset in 0..=editor.section_text(0).len() {
            if editor.section_text(0).is_char_boundary(offset) {
                let position = Position { section: 0, offset };
                let place = editor.cursor_place(position, &frame);
                assert!(place.is_some(), "{name:?} has no cursor at {offset}");
            }
        }
        editor.frame = Some(frame);
    });
}

#[test]
fn every_text_has_rows_and_every_place_a_cursor() {
    for mode in MODES {
        eprintln!("{mode:?}");
        for draft in ODD_DRAFTS {
            let mut page = Page::open(draft, mode, WINDOW);
            check_every_text_has_rows(&mut page, draft);
        }
    }
}

#[test]
fn typing_a_pipe_anywhere_in_a_table_keeps_its_text() {
    let draft = "| a | b |\n|---|---|\n| x | y |\n";
    for mode in MODES {
        eprintln!("{mode:?}");
        let mut page = Page::open(draft, mode, WINDOW);
        for offset in 0..=draft.len() {
            page.select(offset..offset);
            page.cx.simulate_input("|");
            let text = page.text();
            check_every_text_has_rows(&mut page, &text);
            page.press("cmd-z");
            assert_eq!(page.text(), draft);
        }
    }
}

/// The text a screen reader gets for a place, and how it says where the place is.
struct Heard {
    text: String,
    character: usize,
    x: f32,
    /// Its left, top, right and bottom.
    bounds: [f32; 4],
}

impl Page {
    fn heard_at_cursor(&mut self, scale: f32) -> Heard {
        self.update(|editor, _| {
            let runs = TextRuns::new(editor, scale);
            let (run, character) = runs.selection.unwrap().1;
            let node = runs.runs[run].node.as_ref().unwrap();
            let bounds = node.bounds().unwrap();
            let positions = node.character_positions().unwrap();
            let widths = node.character_widths().unwrap();
            for index in 1..positions.len() {
                let end = positions[index - 1] + widths[index - 1];
                assert!((end - positions[index]).abs() < 1., "letters have a gap");
            }
            let end = || positions[character - 1] + widths[character - 1];
            Heard {
                text: node.value().unwrap().to_owned(),
                character,
                x: positions.get(character).copied().unwrap_or_else(end),
                bounds: [bounds.x0, bounds.y0, bounds.x1, bounds.y1].map(|edge| edge as f32),
            }
        })
    }
}

fn check_heard_at_cursor(page: &mut Page) {
    let cursor = page.cursor();
    let row = page.rows().into_iter().find(|(_, row)| {
        row.top() <= cursor.center().y
            && cursor.center().y < row.bottom()
            && row.left() <= cursor.left() + px(1.)
            && cursor.left() <= row.right() + px(1.)
    });
    let (text, row) = row.unwrap();
    let heard = page.heard_at_cursor(2.);
    assert!(
        heard.text.starts_with(&text) || text.contains('\u{fffc}'),
        "the cursor is in {text:?} and the screen reader says {:?}",
        heard.text
    );
    let is_after_break =
        heard.text.ends_with('\n') && heard.character == heard.text.graphemes(true).count();
    assert!(!is_after_break, "it says the cursor is after {text:?}");
    let expected =
        [row.left(), row.top(), row.right(), row.bottom()].map(|edge| edge.as_f32() * 2.);
    for (edge, expected) in heard.bounds.iter().zip(expected) {
        assert!((edge - expected).abs() < 1., "{:?}", heard.text);
    }
    let x = heard.bounds[0] + heard.x;
    assert!(
        (x - cursor.left().as_f32() * 2.).abs() < 1.,
        "{:?} has a letter in the wrong place",
        heard.text
    );
}

#[test]
fn a_screen_reader_hears_the_row_and_letter_at_the_cursor() {
    Page::each(|page| {
        for keys in ["right", "down cmd-right"] {
            page.select(0..0);
            let mut last = None;
            while last != Some(page.selection()) {
                last = Some(page.selection());
                check_heard_at_cursor(page);
                page.press(keys);
            }
        }
    });
}

#[test]
fn a_screen_reader_can_move_the_cursor() {
    Page::each(|page| {
        page.cx.simulate_accessibility_activation();
        page.go_to("looked up");
        let anchor = page.selection().head;
        let positions = |page: &mut Page| {
            page.update(|editor, _| editor.text_runs.borrow().selected_positions().unwrap())
        };
        let start = positions(page).1;
        page.go_to("Nobody minded");
        let head = page.selection().head;
        let end = positions(page).1;
        page.select(0..0);
        let select = |page: &mut Page, anchor, focus| {
            page.update(|editor, cx| {
                let selection = TextSelection { anchor, focus };
                let data = ActionData::SetTextSelection(selection);
                editor.on_accessible_selection(Some(&data), cx);
            });
        };
        select(page, end, end);
        assert_eq!(page.selection(), Selection::cursor(head));
        select(page, start, end);
        assert_eq!(page.selection(), Selection { anchor, head });
    });
}

#[test]
fn right_to_left_text_stays_on_the_page() {
    let words = "המנורה דלקה על השולחן ואיש לא הביט בה עד שהגשם פסק ";
    let mixed = "The sign over the door said ".to_owned() + &words.repeat(3) + "and then more. ";
    for draft in [words.repeat(8), mixed.repeat(2)] {
        let draft = draft.trim_end().to_owned() + "\n\nAfter\n";
        let mut page = Page::open(&draft, ViewMode::Hidden, WINDOW);
        let tokens = tokens();
        let left = (WINDOW.width - tokens.column_width) / 2. - px(2.);
        let right = WINDOW.width - left;
        let letters = page.letters();
        // Spaces between Hebrew words are painted like letters.
        let count = draft.split_whitespace().flat_map(str::chars).count();
        assert!(letters.len() >= count, "some letters aren't painted");
        for letter in letters {
            let inside =
                letter.left().0 >= left.as_f32() * 2. && letter.right().0 <= right.as_f32() * 2.;
            assert!(inside, "a letter is painted at {letter:?}");
        }
        let rows = page.rows();
        assert!(rows.len() >= 6, "there are {} rows", rows.len());
        for (text, row) in &rows {
            assert!(row.size.width <= tokens.column_width, "{text:?}");
        }
        let text: String = rows.into_iter().map(|(text, _)| text).collect();
        assert_eq!(text, draft.replace('\n', ""));
    }
}

#[test]
fn unfinished_text_can_replace_a_selection() {
    for mode in MODES {
        eprintln!("{mode:?}");
        for (draft, start, end, expected) in [
            ("one two three\n", "two", " three", "one 日本 three\n"),
            ("one two\n\nthree four\n", "two", " four", "one 日本 four\n"),
        ] {
            let mut page = Page::open(draft, mode, WINDOW);
            let passage = Passage {
                section: 0,
                range: 2..draft.len() - 3,
                look: PassageLook::Tint,
            };
            let passages = vec![passage];
            page.update(|editor, cx| editor.set_passages(passages.clone(), cx));
            let range = draft.find(start).unwrap()..draft.find(end).unwrap();
            page.select(range.clone());
            let selection = page.selection();
            page.compose("に");
            page.compose("にほ");
            assert_eq!(page.text(), draft, "the draft changed too soon");
            let shown: String = page.rows().into_iter().map(|(text, _)| text).collect();
            assert_eq!(shown, expected.trim().replace("日本", "にほ"));

            page.compose("");
            assert_eq!(page.text(), draft, "giving up lost the selected text");
            assert_eq!(page.selection(), selection);
            assert_eq!(
                page.update(|editor, _| editor.passages().to_vec()),
                passages
            );

            page.compose("にほ");
            page.with_input(|editor, window, cx| {
                editor.replace_text_in_range(None, "日本", window, cx);
            });
            assert_eq!(page.text(), expected);
            page.press("cmd-z");
            assert_eq!(page.text(), draft, "one undo takes it back");
            assert_eq!(page.selection(), selection);
        }
    }
}

#[test]
fn giving_up_brings_back_the_page_from_before() {
    for mode in MODES {
        eprintln!("{mode:?}");
        let mut page = Page::open(&sample::DRAFT.repeat(3), mode, WINDOW);
        let text = page.text();
        let (end, _) = text.match_indices("Nobody minded").nth(1).unwrap();
        page.select(10..end);
        page.scroll(px(-300.));
        let seen = |page: &mut Page| {
            let mut rows = page.rows();
            rows.retain(|(_, row)| row.bottom() > px(0.) && row.top() < WINDOW.height);
            rows
        };
        let before = seen(&mut page);
        page.compose("に");
        assert_ne!(seen(&mut page), before);
        page.compose("");
        let after = seen(&mut page);
        assert_eq!(after.len(), before.len());
        for ((text, row), (text_before, row_before)) in after.iter().zip(&before) {
            assert_eq!(text, text_before);
            assert!(close(row.top(), row_before.top()), "{text:?} moved");
        }
    }
}

#[test]
fn passages_can_change_while_text_is_unfinished() {
    for mode in MODES {
        eprintln!("{mode:?}");
        let tint = tokens().passage_tint;
        let mut page = Page::open("one two three four\n", mode, WINDOW);
        let passages = vec![Passage {
            section: 0,
            range: 8..13,
            look: PassageLook::Tint,
        }];
        let set_passages = |page: &mut Page, passages: &[Passage]| {
            page.update(|editor, cx| editor.set_passages(passages.to_vec(), cx));
        };
        set_passages(&mut page, &passages);
        let tinted = page.painted(tint);
        assert_eq!(tinted.len(), 1);
        set_passages(&mut page, &[]);

        page.select(4..7);
        page.compose("にほ");
        set_passages(&mut page, &passages);
        let tinted_with_unfinished = page.painted(tint);
        page.compose("");
        assert_eq!(page.painted(tint), tinted, "after giving up");

        set_passages(&mut page, &[]);
        page.compose("にほ");
        set_passages(&mut page, &passages);
        page.with_input(|editor, window, cx| {
            editor.replace_text_in_range(None, "にほ", window, cx);
        });
        assert_eq!(page.text(), "one にほ three four\n");
        let range = page.update(|editor, _| editor.passages()[0].range.clone());
        assert_eq!(&page.text()[range], "three");
        assert_eq!(page.painted(tint), tinted_with_unfinished);
    }
}

/// Drafts, a range to select in them, and how they look once "にほ" is unfinished text there.
const UNFINISHED: [(&str, Range<usize>, &str); 2] = [
    (
        "one two three four\n\nlast line\n",
        4..4,
        "one にほtwo three four\n\nlast line\n",
    ),
    (
        "one old two three four\n\nlast line\n",
        4..8,
        "one にほtwo three four\n\nlast line\n",
    ),
];

#[test]
fn an_input_method_can_point_past_unfinished_text() {
    for mode in MODES {
        for (draft, selected, shown) in UNFINISHED {
            eprintln!("{mode:?}, {draft:?}");
            let mut finished = Page::open(shown, mode, WINDOW);
            let mut page = Page::open(draft, mode, WINDOW);
            page.select(selected);
            page.compose("にほ");
            for (index, (offset, character)) in shown.char_indices().enumerate() {
                if character == '\n' {
                    continue;
                }
                finished.select(offset..offset);
                let place = finished.cursor().center() + point(px(1.), px(0.));
                let found = page.with_input(|editor, window, cx| {
                    editor.character_index_for_point(place, window, cx)
                });
                assert_eq!(found, Some(index), "{character} at {offset}");
            }
        }
    }
}

#[test]
fn a_screen_reader_can_move_the_cursor_past_unfinished_text() {
    for mode in MODES {
        for (draft, selected, shown) in UNFINISHED {
            eprintln!("{mode:?}, {draft:?}");
            let row = shown.lines().next().unwrap();
            for character_index in 0..=row.chars().count() {
                let mut page = Page::open(draft, mode, WINDOW);
                page.cx.simulate_accessibility_activation();
                page.select(0..0);
                let start = page.update(|editor, _| {
                    let runs = editor.text_runs.borrow();
                    runs.selected_positions().unwrap().0
                });
                page.select(selected.clone());
                page.compose("にほ");
                let position = TextPosition {
                    character_index,
                    ..start
                };
                let selection = TextSelection {
                    anchor: position,
                    focus: position,
                };
                page.update(|editor, cx| {
                    let data = ActionData::SetTextSelection(selection);
                    editor.on_accessible_selection(Some(&data), cx);
                });
                assert_eq!(page.text(), shown);
                let offset: usize = row.chars().take(character_index).map(char::len_utf8).sum();
                assert_eq!(page.selection().head.offset, offset);
            }
        }
    }
}

#[test]
fn input_methods_count_utf16_units() {
    for mode in MODES {
        let draft = "Before\n\n🔧 and 𠮷 é then\n";
        let mut page = Page::open(draft, mode, WINDOW);
        for (words, units) in [("🔧", 0), (" and", 2), ("𠮷", 7), (" é", 9), ("then", 12)] {
            page.go_to(words);
            let cursor = page.cursor();
            let head = page.selection().head;
            page.with_input(|editor, window, cx| {
                let selected = editor.selected_text_range(false, window, cx).unwrap();
                assert_eq!(selected.range, units..units, "{words}");
                let length = words.encode_utf16().count();
                let mut adjusted = None;
                let range = units..units + length;
                let text = editor.text_for_range(range.clone(), &mut adjusted, window, cx);
                assert_eq!(text.as_deref(), Some(words));
                let bounds = editor.bounds_for_range(range, Bounds::default(), window, cx);
                assert!(close(bounds.unwrap().left(), cursor.left()), "{words}");
                let place = cursor.center() + point(px(1.), px(0.));
                let index = editor.character_index_for_point(place, window, cx);
                assert_eq!(index, Some(units), "{words}");
                let range = Some(units..units);
                editor.replace_text_in_range(range, "x", window, cx);
            });
            let expected = [&draft[..head.offset], "x", &draft[head.offset..]].concat();
            assert_eq!(page.text(), expected);
            page.press("cmd-z");
        }

        page.go_to("then");
        page.with_input(|editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "𠮷も", Some(2..3), window, cx);
            let marked = editor.marked_text_range(window, cx);
            assert_eq!(marked, Some(12..15));
            let selected = editor.selected_text_range(false, window, cx).unwrap();
            assert_eq!(selected.range, 14..15);
        });
    }
}

#[test]
fn a_passage_never_starts_inside_a_character() {
    for (selected, typed, expected) in [
        ("あ", "も", "もいう"),
        ("い", "も", "あもう"),
        ("う", "ぅ", "あいぅ"),
        ("あいう", "も", "も"),
        ("あ", "もも", "ももいう"),
        ("い", "もも", "あももう"),
        ("う", "もも", "あいもも"),
        ("あ", "Â", "Âいう"),
        ("う", "Æ", "あいÆ"),
        ("あ", "", "いう"),
        ("い", "", "あう"),
    ] {
        let draft = "xあいう y\n";
        let mut page = Page::open(draft, ViewMode::Hidden, WINDOW);
        let start = draft.find('あ').unwrap();
        let passage = Passage {
            section: 0,
            range: start..start + "あいう".len(),
            look: PassageLook::Tint,
        };
        page.update(|editor, cx| editor.set_passages(vec![passage], cx));
        let start = draft.find(selected).unwrap();
        let end = start + selected.len();
        if typed.is_empty() {
            page.select(end..end);
            page.press("backspace");
        } else {
            page.select(start..end);
            page.with_input(|editor, window, cx| {
                editor.replace_text_in_range(None, typed, window, cx);
            });
        }
        let text = page.text();
        assert_eq!(text, draft.replace(selected, typed));
        let passages = page.update(|editor, _| editor.passages().to_vec());
        let words = passages.iter().map(|it| text.get(it.range.clone()));
        let words: Option<String> = words.collect();
        assert_eq!(words.as_deref(), Some(expected), "{selected} to {typed}");
    }
}

#[test]
fn an_edit_moves_only_the_passages_of_its_section() {
    let mut page = Page::open("", ViewMode::Hidden, WINDOW);
    let passage = |section, range| Passage {
        section,
        range,
        look: PassageLook::Tint,
    };
    page.update(|editor, cx| {
        let pictures = editor.pictures.clone();
        let document = Document::new(["One two\n", "Three four\n"]);
        let mode = ViewMode::Hidden;
        *editor = Editor::new(document, mode, tokens(), pictures, cx);
        editor.set_passages(vec![passage(0, 4..7), passage(1, 6..10)], cx);
        editor.run(&Command::Type("Now ".into()), cx);
    });
    let passages = page.update(|editor, _| editor.passages().to_vec());
    assert_eq!(passages, [passage(0, 8..11), passage(1, 6..10)]);
}

#[test]
fn an_edit_that_fails_says_so() {
    let mut page = Page::open("One\n", ViewMode::Hidden, WINDOW);
    let problems = page.problems();
    page.select(40..40);
    page.press("x");
    assert_eq!(page.text(), "One\n");
    let problems = problems.borrow();
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("CannotEdit"), "{problems:?}");
}

#[test]
fn the_first_row_keeps_its_margin() {
    for mode in MODES {
        for draft in [sample::DRAFT.repeat(3), "One line\n\n".repeat(90)] {
            let window = size(px(760.), px(600.));
            let mut page = Page::open(&draft, mode, window);
            let margin = tokens().page_margin;
            let mut check = |keys: &str| {
                page.press(keys);
                let top = page.rows()[0].1.top();
                assert_eq!(top, margin, "{mode:?}, after {keys:?}");
            };
            check("");
            check("right");
            check("down");
            page.scroll(px(-3000.));
            page.scroll(px(9000.));
            assert_eq!(page.rows()[0].1.top(), margin, "after scrolling");
            for _ in 0..30 {
                page.press("down");
            }
            for _ in 0..60 {
                page.press("up");
            }
            assert_eq!(page.rows()[0].1.top(), margin, "after coming back");
        }
    }
}

#[test]
fn a_new_width_lays_the_page_out_again() {
    Page::each(|page| {
        let mode = page.mode;
        for width in [px(480.), px(620.), WINDOW.width] {
            let window = size(width, WINDOW.height);
            page.cx.simulate_resize(window);
            page.cx.run_until_parked();
            let mut new = Page::open(sample::DRAFT, mode, window);
            assert_eq!(page.rows(), new.rows(), "{width}");
            assert_eq!(page.letters(), new.letters(), "{width}");
        }
    });
}

#[test]
fn lines_and_raised_numbers_are_drawn() {
    let tokens = tokens();
    let draft = "One ~~two~~ three[^1]\n\n***\n\n[^1]: Four\n";
    let mut page = Page::open(draft, ViewMode::Hidden, WINDOW);

    let rule = page.painted(tokens.line);
    assert_eq!(rule.len(), 1, "one scene break is drawn");
    assert!(close(rule[0].size.width, tokens.column_width));
    let rows = page.rows();
    let row = rows.iter().find(|(text, _)| text == "One two three1");
    let row = row.unwrap().1;
    assert!(rule[0].top() > row.bottom());

    page.go_to("~~ three");
    let end = page.cursor();
    page.go_to("two");
    let start = page.cursor();
    let lines = page.lines(tokens.text);
    assert_eq!(lines.len(), 1, "one line is drawn through text");
    assert!(close(lines[0].left(), start.left()));
    assert!(close(lines[0].right(), end.left()));
    let middle = start.center().y;
    assert!((lines[0].top() - middle).abs() < px(5.));

    let is_in_row = |letter: &&Bounds<ScaledPixels>| {
        letter.top().0 > row.top().as_f32() * 2. && letter.bottom().0 < row.bottom().as_f32() * 2.
    };
    let letters = page.letters();
    let in_row: Vec<_> = letters.iter().filter(is_in_row).collect();
    let last = in_row.iter().max_by_key(|letter| letter.left()).unwrap();
    let first = in_row.iter().min_by_key(|letter| letter.left()).unwrap();
    assert!(last.size.height < first.size.height);
    assert!(
        last.bottom().0 < first.bottom().0 - 8.,
        "the number isn't raised"
    );

    page.go_to("three");
    page.with_input(|editor, window, cx| {
        editor.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
    });
    let line = *page
        .lines(tokens.text)
        .iter()
        .max_by_key(|line| line.top())
        .unwrap();
    let end = page.cursor();
    assert!(
        close(line.right(), end.left()),
        "unfinished text is underlined"
    );
    assert!(line.size.width > px(40.));
    assert!(line.top() > end.center().y && line.bottom() <= row.bottom());
}

/// How much a pixel's color can differ before it counts as another color.
const COLOR_TOLERANCE: u8 = 24;

/// The screenshots are compared in squares with sides of this many pixels, so that a small thing
/// that's wrong doesn't get lost in a large picture.
const SQUARE: u32 = 32;

/// How many pixels of a square can be another color, because versions of macOS smooth letters
/// differently.
const PIXEL_TOLERANCE: usize = 100;

#[test]
fn looks_the_same_as_its_screenshots() {
    for mode in MODES {
        let text_system = text_system();
        let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
            gpui_platform::current_headless_renderer()
        });
        let window = cx
            .open_window(WINDOW, |window, cx| {
                let editor = cx.new(|cx| new_editor(sample::DRAFT, mode, cx));
                window.focus(&editor.focus_handle(cx), cx);
                editor
            })
            .unwrap();
        cx.run_until_parked();
        let screenshot = cx.capture_screenshot(window.into()).unwrap();

        let name = format!("{mode:?}.png");
        let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("screenshots");
        let expected = folder.join(&name);
        if std::env::var_os("UPDATE_SCREENSHOTS").is_some() {
            std::fs::create_dir_all(&folder).unwrap();
            screenshot.save(&expected).unwrap();
        }
        let expected = image::open(&expected).unwrap().into_rgba8();
        assert_eq!(screenshot.dimensions(), expected.dimensions(), "{name}");
        let is_different = |(x, y): (u32, u32)| {
            let channels = screenshot.get_pixel(x, y).0;
            let mut channels = channels.iter().zip(expected.get_pixel(x, y).0);
            channels.any(|(channel, expected)| channel.abs_diff(expected) > COLOR_TOLERANCE)
        };
        let (width, height) = screenshot.dimensions();
        let mut different = HashMap::new();
        for place in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
            if is_different(place) {
                let square = (place.0 / SQUARE, place.1 / SQUARE);
                *different.entry(square).or_insert(0) += 1;
            }
        }
        different.retain(|_, count| *count > PIXEL_TOLERANCE);
        assert!(different.is_empty(), "{name} is different in {different:?}");
    }
}

fn dark_mars() -> Tokens {
    let theme = Theme {
        planet: Planet::Mars,
        ..Theme::default()
    };
    Tokens::new(theme.colors(Shade::Dark), Reading::default())
}

#[test]
fn other_colors_move_nothing() {
    for mode in MODES {
        let mut page = Page::open(sample::DRAFT, mode, size(px(760.), px(500.)));
        page.go_to("Rain moved");
        page.press("x shift-right shift-right");
        page.scroll(px(70.));
        let text = page.text();
        let before = (page.rows(), page.selection(), page.cursor());
        assert_eq!(page.painted(tokens().selection).len(), 1);

        page.update(|editor, cx| editor.set_tokens(dark_mars(), cx));
        assert_eq!((page.rows(), page.selection(), page.cursor()), before);
        assert_eq!(page.painted(tokens().selection), []);
        assert_eq!(page.painted(dark_mars().selection).len(), 1);

        page.press("cmd-z");
        assert_eq!(page.text(), sample::DRAFT);
        assert_eq!(page.painted(dark_mars().cursor).len(), 1);
        page.press("cmd-shift-z");
        assert_eq!(page.text(), text);
    }
}

/// Every choice for the text, a step at a time, and back to the first.
fn readings() -> Vec<Reading> {
    let mut readings = vec![Reading::default()];
    let mut add = |change: &dyn Fn(&mut Reading)| {
        let mut reading = *readings.last().unwrap();
        change(&mut reading);
        readings.push(reading);
    };
    for _ in 0..8 {
        add(&|reading| reading.size = reading.size.larger());
    }
    for face in [Face::Clear, Face::Typewriter] {
        add(&|reading| reading.face = face);
    }
    for line_spacing in [LineSpacing::Tight, LineSpacing::Open] {
        add(&|reading| reading.line_spacing = line_spacing);
    }
    for column in [Column::Narrow, Column::Wide] {
        add(&|reading| reading.column = column);
    }
    add(&|reading| *reading = Reading::default());
    readings
}

fn long_paragraphs() -> String {
    let words: Vec<String> = (0..1500).map(|number| format!("word{number}")).collect();
    let paragraphs = words.chunks(300).map(|words| words.join(" "));
    paragraphs
        .collect::<Vec<_>>()
        .join("\n\n## A **bold** heading\n\n")
}

#[test]
fn other_text_settings_keep_the_line_that_the_writer_looks_at() {
    let window = size(px(900.), px(500.));
    for mode in MODES {
        for shows_cursor in [false, true] {
            let mut page = Page::open(&long_paragraphs(), mode, window);
            page.go_to("word700");
            page.scroll(px(if shows_cursor { -47. } else { -900. }));
            let looked_at = |page: &mut Page| {
                if shows_cursor {
                    return ("word700".to_owned(), page.cursor().center().y);
                }
                let rows = page.rows();
                let row = rows.iter().find(|(_, row)| row.top() >= px(0.)).unwrap();
                let word = row.0.split(' ').next().unwrap();
                (word.to_owned(), row.1.top())
            };
            let before = page.rows();
            let (word, top) = looked_at(&mut page);
            for reading in readings() {
                let new = Tokens::new(Theme::default().colors(Shade::Light), reading);
                let line_height = new.text_size * new.line_height;
                page.update(|editor, cx| editor.set_tokens(new, cx));
                let rows = page.rows();
                let row = rows.iter().find(|(text, _)| text.contains(&word)).unwrap();
                let distance = if shows_cursor {
                    page.cursor().center().y - top
                } else {
                    row.1.top() - top
                };
                assert!(distance.abs() < line_height / 2., "{reading:?}: {distance}");
            }
            let after = page.rows();
            assert_eq!(after.len(), before.len());
            for (before, after) in before.iter().zip(&after) {
                assert_eq!(after.0, before.0);
                assert!(close(after.1.top(), before.1.top()));
            }
        }
    }
}

#[test]
fn the_page_can_still_scroll_after_the_text_gets_larger() {
    let mut page = Page::open(&long_paragraphs(), ViewMode::Hidden, WINDOW);
    let reading = Reading {
        size: TextSize::LARGEST,
        ..Reading::default()
    };
    let larger = Tokens::new(Theme::default().colors(Shade::Light), reading);
    page.update(|editor, cx| editor.set_tokens(larger.clone(), cx));
    let before = page.rows();
    page.scroll(px(-100.));
    assert_eq!(page.rows()[0].1.top(), before[0].1.top() - px(100.));

    let first_seen = |page: &mut Page| {
        let mut rows = page.rows().into_iter();
        rows.find(|(_, row)| row.top() >= px(0.)).unwrap().1.top()
    };
    page.scroll(px(-800.));
    let top = first_seen(&mut page);
    page.update(|editor, cx| editor.set_tokens(tokens(), cx));
    let words = page.rows();
    assert!(words.iter().any(|(_, row)| close(row.top(), top)));
}

#[test]
fn everything_in_the_draft_gets_larger_with_its_text() {
    let reading = Reading {
        size: TextSize::LARGEST,
        ..Reading::default()
    };
    let larger = Tokens::new(Theme::default().colors(Shade::Light), reading);
    let ratio = larger.text_size / tokens().text_size;
    assert!(ratio > 1.3);
    for (one, other) in [
        (tokens().code_size, larger.code_size),
        (tokens().reference_size, larger.reference_size),
        (tokens().blank_line_height, larger.blank_line_height),
        (tokens().indent, larger.indent),
        (tokens().marker_gap, larger.marker_gap),
        (tokens().cell_padding, larger.cell_padding),
        (tokens().column_width, larger.column_width),
    ] {
        assert!(close(one * ratio, other), "{one} and {other}");
    }
    let mut page = Page::open(
        "# One\n\n> two\n\n```\nthree\n```\n",
        ViewMode::Hidden,
        WINDOW,
    );
    let before = page.rows();
    page.update(|editor, cx| editor.set_tokens(larger, cx));
    for ((text, before), (_, after)) in before.into_iter().zip(page.rows()) {
        assert!(after.size.height > before.size.height * 1.3, "{text}");
    }
}

#[test]
fn symbols_can_show_and_hide_in_the_middle_of_unfinished_text() {
    for (before, after) in [
        ("*a* one ⟦⟧two\n", "*a* one 日本two\n"),
        ("*a* one ⟦two⟧\n", "*a* one 日本\n"),
    ] {
        let mut page = open_at(before, ViewMode::Hidden, WINDOW);
        let text = page.text();
        page.compose("にほ");
        for (mode, shown) in [
            (ViewMode::Faded, "*a* one にほ"),
            (ViewMode::Hidden, "a one にほ"),
        ] {
            page.update(|editor, cx| editor.set_mode(mode, cx));
            assert!(page.rows()[0].0.starts_with(shown), "{:?}", page.rows());
            assert_eq!(page.text(), text);
            page.update(|editor, _| assert_eq!(editor.viewpoint().mode(), mode));
        }
        page.with_input(|editor, window, cx| {
            editor.replace_text_in_range(None, "日本", window, cx);
        });
        assert_eq!(page.text(), after);
        page.press("cmd-z");
        assert_eq!(marked(&mut page), before);
    }
}

#[test]
fn symbols_that_show_or_hide_leave_the_page_where_it_is() {
    let mut page = Page::open(
        &long_paragraphs(),
        ViewMode::Hidden,
        size(px(900.), px(500.)),
    );
    page.go_to("word700");
    page.scroll(px(-900.));
    let before = page.rows();
    page.press("cmd-/");
    page.press("cmd-/");
    assert_eq!(page.rows(), before);
}

#[test]
fn unfinished_text_goes_on_in_other_colors() {
    for mode in MODES {
        for (before, after) in [
            ("one ⟦⟧two\n", "one 日本two\n"),
            ("one ⟦two⟧\n", "one 日本\n"),
        ] {
            let mut page = open_at(before, mode, WINDOW);
            let text = page.text();
            page.compose("にほ");
            let shown = page.rows();
            page.update(|editor, cx| editor.set_tokens(dark_mars(), cx));
            assert_eq!(page.rows(), shown);
            assert_eq!(page.text(), text);
            assert_eq!(page.lines(dark_mars().text).len(), 1, "it's underlined");
            page.with_input(|editor, window, cx| {
                editor.replace_text_in_range(None, "日本", window, cx);
            });
            assert_eq!(page.text(), after);
            page.press("cmd-z");
            assert_eq!(page.text(), text);
        }
    }
}
