#![cfg(target_os = "macos")]

use std::{cell::RefCell, collections::HashMap, ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use gpui::{
    AppContext as _, Bounds, Entity, EntityInputHandler as _, Focusable as _, HeadlessAppContext,
    Hsla, Modifiers, MouseButton, Pixels, ScaledPixels, ScrollDelta, ScrollEvent, Size,
    TestAppContext, TestDispatcher, VisualTestContext, point, px, size,
};
use pliny_doc::{Command, Document, Format, Position, Selection, ViewMode};

use crate::{
    Editor, LayoutKind, Problem, Tokens, bind_keys,
    editor::{changes, follow},
};

#[path = "../sample/sample.rs"]
mod sample;

const WINDOW: Size<Pixels> = size(px(760.), px(1240.));
const MODES: [ViewMode; 2] = [ViewMode::Hidden, ViewMode::Faded];

/// An editor in a window that's never on screen, with the Mac's real fonts.
struct Page {
    editor: Entity<Editor>,
    cx: VisualTestContext,
}

fn new_editor(
    draft: &str,
    mode: ViewMode,
    layout: LayoutKind,
    cx: &mut gpui::Context<Editor>,
) -> Editor {
    let pictures = sample::pictures(cx).unwrap();
    let document = Document::new([draft]);
    let mut editor = Editor::new(document, mode, layout, Tokens::light(), pictures, cx);
    if draft == sample::DRAFT {
        editor.set_passages(sample::passages(), cx);
    }
    editor
}

impl Page {
    fn open(draft: &str, mode: ViewMode, layout: LayoutKind, window: Size<Pixels>) -> Self {
        let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
        let mut cx =
            TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system);
        cx.update(bind_keys);
        let window = cx.open_window(window, |window, cx| {
            let editor = new_editor(draft, mode, layout, cx);
            window.focus(&editor.focus_handle(cx), cx);
            editor
        });
        let editor = window.root(&mut cx).unwrap();
        let cx = VisualTestContext::from_window(window.into(), &cx);
        cx.run_until_parked();
        Self { editor, cx }
    }

    /// Runs a check on the sample draft in both layouts and both modes.
    fn each(check: impl Fn(&mut Self)) {
        for layout in LayoutKind::ALL {
            for mode in MODES {
                eprintln!("{layout:?}, {mode:?}");
                check(&mut Self::open(sample::DRAFT, mode, layout, WINDOW));
            }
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

    fn cursor(&mut self) -> Bounds<Pixels> {
        self.update(|editor, _| {
            let frame = editor.frame.take().unwrap();
            let head = editor.viewpoint().selection().head;
            let place = editor.cursor_place(head, &frame).unwrap();
            let tokens = editor.tokens.clone();
            let bounds = frame.cursor_bounds(editor.layout.as_ref(), place, &tokens);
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
                let geometry = placed.geometry(editor.layout.as_ref()).unwrap();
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
                let geometry = placed.geometry(editor.layout.as_ref()).unwrap();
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
        page.go_to("looked up");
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
        let color = Tokens::light().selection;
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
    for layout in LayoutKind::ALL {
        for mode in MODES {
            let mut page = Page::open(&sample::DRAFT.repeat(3), mode, layout, WINDOW);
            page.scroll(px(-1500.));
            let letters = page.letters();
            let middle = point(px(300.), px(500.));
            page.cx.simulate_click(middle, Modifiers::none());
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
}

#[test]
fn an_edited_page_looks_like_a_newly_opened_one() {
    for layout in LayoutKind::ALL {
        for mode in MODES {
            let mut page = Page::open(sample::DRAFT, mode, layout, WINDOW);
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
            let mut new = Page::open(&text, mode, layout, WINDOW);
            assert_eq!(page.rows(), new.rows());
            assert_eq!(page.letters(), new.letters(), "{layout:?}, {mode:?}");
        }
    }
}

#[test]
fn passages_wrap_and_follow_edits() {
    Page::each(|page| {
        let tint = Tokens::light().passage_tint;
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
        let color = Tokens::light().passage_line;
        let underlines = page.cx.update(|window, _| window.painted_underlines());
        let mine = underlines.iter().filter(|line| line.color == color).count();
        let is_hidden = page.update(|editor, _| editor.viewpoint().mode()) == ViewMode::Hidden;
        assert_eq!(mine, if is_hidden { 2 } else { 1 });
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
    for layout in LayoutKind::ALL {
        let window = size(px(600.), px(400.));
        let mut page = Page::open(&draft.repeat(60), ViewMode::Hidden, layout, window);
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
        assert!(close(page.rows()[0].1.top(), Tokens::light().page_margin));
        page.press("down");
        let cursor = page.cursor();
        assert!(cursor.top() >= px(0.) && cursor.bottom() <= window.height);
    }
}

#[test]
fn moves_between_sections() {
    for layout in LayoutKind::ALL {
        let mut page = Page::open("One\n", ViewMode::Hidden, layout, WINDOW);
        page.update(|editor, cx| {
            let pictures = editor.pictures.clone();
            let document = Document::new(["One\n", "Two\n"]);
            let mode = ViewMode::Hidden;
            *editor = Editor::new(document, mode, layout, Tokens::light(), pictures, cx);
        });
        page.cx.update(|window, cx| {
            let focus = page.editor.focus_handle(cx);
            window.focus(&focus, cx);
        });
        page.press("down down");
        assert_eq!(page.selection().head.section, 1);
        page.press("x");
        let texts = page.update(|editor, _| {
            [0, 1].map(|section| editor.document().section_text(section).unwrap())
        });
        assert_eq!(texts, ["One\n", "xTwo\n"]);
        page.press("left left");
        assert_eq!(page.selection().head.section, 0);
    }
}

#[test]
fn a_space_at_the_end_of_a_cell_does_not_wrap_it() {
    for layout in LayoutKind::ALL {
        let draft = "| one two | b |\n|---|---|\n| three | four |\n";
        let mut page = Page::open(draft, ViewMode::Faded, layout, WINDOW);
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
}

#[test]
fn a_command_that_cannot_run_says_so() {
    for layout in LayoutKind::ALL {
        let mut page = Page::open("```\ncode\n```\n", ViewMode::Hidden, layout, WINDOW);
        let problems = Rc::new(RefCell::new(Vec::new()));
        let _subscription = page.cx.update(|_, cx| {
            let problems = problems.clone();
            cx.subscribe(&page.editor, move |_, problem: &Problem, _| {
                problems.borrow_mut().push(format!("{problem:?}"));
            })
        });
        page.select(4..8);
        page.update(|editor, cx| editor.run(&Command::Format(Format::Bold), cx));
        assert_eq!(*problems.borrow(), ["CannotFormat"]);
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
    for layout in LayoutKind::ALL {
        for mode in MODES {
            let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
            let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
                gpui_platform::current_headless_renderer()
            });
            let window = cx
                .open_window(WINDOW, |window, cx| {
                    let editor = cx.new(|cx| new_editor(sample::DRAFT, mode, layout, cx));
                    window.focus(&editor.focus_handle(cx), cx);
                    editor
                })
                .unwrap();
            cx.run_until_parked();
            let screenshot = cx.capture_screenshot(window.into()).unwrap();

            let name = format!("{layout:?}-{mode:?}.png");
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
}
