//! `--self-test` on an iPhone: calls GPUI's text input view the way UIKit does and prints one
//! JSON object.
//!
//! This skips the on-screen keyboard and touches, so it says nothing about autocorrection,
//! handles or how typing feels.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::profiler::{FrameTimingCollector, set_trace_enabled};
use gpui::{AsyncApp, WindowHandle};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::{NSArray, NSObject, NSString};
use objc2_ui_kit::{
    UITextGranularity, UITextPosition, UITextRange, UITextStorageDirection, UIView,
};
use pliny_proto_core::{Comments, Document};
use serde_json::{Value, json};

use crate::editor::Editor;
use crate::markdown::Block;
use crate::timing::{frame_at, ms, percentile, round};
use crate::undo;
use crate::view::EditorView;

const SAMPLES: usize = 200;
const KEY_INTERVAL: Duration = Duration::from_millis(100);

type Check = Result<String, String>;

macro_rules! ensure {
    ($condition:expr, $($message:tt)+) => {
        let holds: bool = $condition;
        if !holds {
            return Err(format!($($message)+));
        }
    };
}

/// GPUI's view, called as UIKit calls it. Ranges are in UTF-16.
struct Input(Retained<UIView>);

// SAFETY, for all of these: GPUI's view implements `UITextInput`, whose methods have these
// signatures.
impl Input {
    fn insert(&self, text: &str) {
        let text = NSString::from_str(text);
        unsafe { msg_send![&self.0, insertText: &*text] }
    }

    fn delete(&self) {
        unsafe { msg_send![&self.0, deleteBackward] }
    }

    fn position(&self, offset: usize) -> Option<Retained<UITextPosition>> {
        let offset = isize::try_from(offset).ok()?;
        unsafe {
            let start: Retained<UITextPosition> = msg_send![&self.0, beginningOfDocument];
            msg_send![&self.0, positionFromPosition: &*start, offset: offset]
        }
    }

    fn range(&self, range: Range<usize>) -> Option<Retained<UITextRange>> {
        let (start, end) = (self.position(range.start)?, self.position(range.end)?);
        unsafe { msg_send![&self.0, textRangeFromPosition: &*start, toPosition: &*end] }
    }

    fn select(&self, range: Range<usize>) {
        let range = self.range(range);
        unsafe { msg_send![&self.0, setSelectedTextRange: range.as_deref()] }
    }

    /// What autocorrection does.
    fn replace(&self, range: Range<usize>, text: &str) {
        let text = NSString::from_str(text);
        if let Some(range) = self.range(range) {
            unsafe { msg_send![&self.0, replaceRange: &*range, withText: &*text] }
        }
    }

    fn selection_rects(&self, range: Range<usize>) -> Vec<CGRect> {
        let Some(range) = self.range(range) else {
            return Vec::new();
        };
        let rects: Retained<NSArray<NSObject>> =
            unsafe { msg_send![&self.0, selectionRectsForRange: &*range] };
        rects
            .iter()
            .map(|rect| unsafe { msg_send![&rect, rect] })
            .collect()
    }

    fn caret(&self, offset: usize) -> Option<CGRect> {
        let position = self.position(offset)?;
        Some(unsafe { msg_send![&self.0, caretRectForPosition: &*position] })
    }

    fn ends_line(&self, offset: usize) -> bool {
        let Some(position) = self.position(offset) else {
            return false;
        };
        unsafe {
            let tokenizer: Retained<NSObject> = msg_send![&self.0, tokenizer];
            msg_send![
                &tokenizer,
                isPosition: &*position,
                atBoundary: UITextGranularity::Line,
                inDirection: UITextStorageDirection::Forward.0
            ]
        }
    }

    fn offset_at(&self, point: CGPoint) -> Option<usize> {
        let offset: isize = unsafe {
            let start: Retained<UITextPosition> = msg_send![&self.0, beginningOfDocument];
            let at: Option<Retained<UITextPosition>> =
                msg_send![&self.0, closestPositionToPoint: point];
            msg_send![&self.0, offsetFromPosition: &*start, toPosition: &*at?]
        };
        usize::try_from(offset).ok()
    }
}

struct Test {
    window: WindowHandle<EditorView>,
    input: Input,
    path: PathBuf,
    original: Vec<u8>,
    comments: Vec<u8>,
    cx: AsyncApp,
}

const CHECKS: [&str; 11] = [
    "no_edit_save",
    "one_word_edit",
    "undo_redo",
    "comment_inside_edits",
    "comment_outside_edits",
    "selection_rects",
    "position_equality",
    "line_ends",
    "input_view_area",
    "visible_words_stay",
    "handle_at_edge",
];

/// Runs every check on `path`, which it changes, and ends the app.
pub async fn run(path: &Path, cx: &mut AsyncApp) -> Result<(), super::OpenError> {
    set_trace_enabled(true);
    let mut frames = FrameTimingCollector::new();
    let window = super::open_window(path, true, cx).await?;
    let input = window.update(cx, |view, window, cx| {
        view.take_keyboard(100.0, 300.0, window, cx);
        view.system_text.as_ref().map(|system| system.input())
    })?;
    let mut test = Test {
        window,
        input: Input(input.ok_or("GPUI's text input view was not found")?),
        path: path.to_owned(),
        original: fs::read(path)?,
        comments: fs::read(comments_path(path))?,
        cx: cx.clone(),
    };
    test.wait(1500).await;

    let mut checks = Vec::new();
    for name in CHECKS {
        test.reset().await;
        let result = match name {
            "no_edit_save" => test.no_edit_save().await,
            "one_word_edit" => test.one_word_edit().await,
            "undo_redo" => test.undo_redo().await,
            "comment_inside_edits" => test.comment_inside_edits().await,
            "comment_outside_edits" => test.comment_outside_edits().await,
            "selection_rects" => test.selection_rects().await,
            "position_equality" => test.position_equality(),
            "line_ends" => test.line_ends().await,
            "input_view_area" => test.input_view_area(),
            "visible_words_stay" => test.visible_words_stay().await,
            "handle_at_edge" => test.handle_at_edge().await,
            _ => unreachable!("{name} is not a check"),
        };
        let (status, detail) = match result {
            Ok(detail) => ("pass", detail),
            Err(why) => ("fail", why),
        };
        checks.push(json!({ "name": name, "status": status, "detail": detail }));
    }
    test.reset().await;
    let typing = test.typing(&mut frames).await;
    test.reset().await;
    let failed = checks.iter().any(|check| check["status"] == "fail");
    let report = json!({
        "app": "gpui",
        "platform": "iOS simulator",
        "input": "calls to UITextInput, not the on-screen keyboard or touches",
        "checks": checks,
        "typing": typing,
    });
    println!("{report:#}");
    std::process::exit(failed.into());
}

fn comments_path(document: &Path) -> PathBuf {
    let name = document.file_name().unwrap_or_default().to_string_lossy();
    document
        .with_file_name(".pliny")
        .join(format!("{name}.comments.json"))
}

impl Test {
    async fn wait(&self, milliseconds: u64) {
        let time = Duration::from_millis(milliseconds);
        self.cx.background_executor().timer(time).await;
    }

    fn edit<R>(&mut self, act: impl FnOnce(&mut Editor) -> R) -> R {
        let result = self.window.update(&mut self.cx, |view, _, cx| {
            cx.notify();
            act(&mut view.editor.borrow_mut())
        });
        result.expect("the window is open")
    }

    async fn reset(&mut self) {
        fs::write(&self.path, &self.original).expect("Documents is writable");
        fs::write(comments_path(&self.path), &self.comments).expect("still writable");
        self.edit(|e| {
            e.reload();
            e.select(0, 0);
        });
        self.wait(200).await;
    }

    fn text(&mut self) -> String {
        self.edit(|e| e.text().to_owned())
    }

    fn file(&self) -> Vec<u8> {
        fs::read(&self.path).unwrap_or_default()
    }

    /// A byte offset in UTF-16.
    fn units(&mut self, byte: usize) -> usize {
        self.edit(|e| e.bytes_to_utf16(&(byte..byte)).start)
    }

    /// Selects as UIKit does, then waits for a frame.
    async fn select(&mut self, bytes: Range<usize>) {
        let range = self.edit(|e| e.bytes_to_utf16(&bytes));
        self.input.select(range);
        self.wait(50).await;
    }

    fn comment(&mut self) -> Result<(Range<usize>, String), String> {
        let found = self.edit(|e| {
            let comment = e.attached_comments().next();
            comment.map(|(_, _, range)| (range.clone(), e.text()[range].to_owned()))
        });
        found.ok_or_else(|| "no comment is attached".to_owned())
    }

    /// What the comment is attached to for someone who opens the saved files afresh.
    fn saved_passage(&self) -> Option<String> {
        let document = Document::open(&self.path).ok()?;
        let comments = Comments::load(&document).ok()?;
        let range = comments.iter().next()?.range()?;
        Some(document.text()[range].to_owned())
    }

    async fn no_edit_save(&mut self) -> Check {
        self.edit(Editor::save);
        ensure!(
            self.file() == self.original,
            "saving changed an unedited file"
        );
        self.select(500..500).await;
        self.input.insert("x");
        ensure!(
            self.text().len() == self.original.len() + 1,
            "the letter was dropped"
        );
        self.input.delete();
        self.edit(Editor::save);
        ensure!(
            self.file() == self.original,
            "typing and deleting a letter left a change"
        );
        Ok("identical bytes, untouched and after typing and deleting a letter".into())
    }

    async fn one_word_edit(&mut self) -> Check {
        let text = self.text();
        let word = text.find("toaster").ok_or("the draft has no toaster")?;
        let bytes = word..word + "toaster".len();
        let range = self.edit(|e| e.bytes_to_utf16(&bytes));
        self.input.replace(range, "kettle");
        let mut expected = text;
        expected.replace_range(bytes, "kettle");
        ensure!(self.text() == expected, "something else changed");
        self.edit(Editor::save);
        let mut on_disk = self.original.clone();
        on_disk.splice(word..word + "toaster".len(), *b"kettle");
        ensure!(self.file() == on_disk, "other bytes changed on disk");
        Ok("replaced one word as autocorrection does, and only its bytes changed on disk".into())
    }

    async fn undo_redo(&mut self) -> Check {
        let original = self.text();
        let (range, words) = self.comment()?;
        let at = range.start + 2;
        self.select(at..at).await;
        let units = self.units(at);
        self.input.insert("teh");
        self.input.replace(units..units + 3, "the");
        self.input.insert(" ");
        let first = self.text();
        self.wait(undo::PAUSE.as_millis() as u64 + 100).await;
        self.input.insert("end ");
        let second = self.text();
        ensure!(
            second[at..].starts_with("the end "),
            "typed {:?}",
            &second[at..at + 8]
        );
        self.edit(Editor::undo);
        ensure!(self.text() == first, "undo missed the pause");
        self.edit(Editor::undo);
        ensure!(
            self.text() == original,
            "undo did not take back the corrected word"
        );
        ensure!(
            self.edit(|e| e.selection()) == (at..at),
            "undo left the cursor elsewhere"
        );
        ensure!(
            self.comment()? == (range.clone(), words.clone()),
            "undo moved the comment"
        );
        self.edit(Editor::redo);
        self.edit(Editor::redo);
        ensure!(self.text() == second, "redo did not bring everything back");
        self.edit(Editor::undo);
        self.edit(Editor::undo);
        self.select(range.clone()).await;
        self.input.delete();
        ensure!(self.comment().is_err(), "the comment outlived its passage");
        self.edit(Editor::undo);
        ensure!(
            self.comment()? == (range, words),
            "the comment did not come back"
        );
        self.edit(Editor::save);
        ensure!(
            self.file() == self.original,
            "undoing everything left a change"
        );
        Ok("a word and its correction are one step; text, cursor and comment came back".into())
    }

    async fn comment_inside_edits(&mut self) -> Check {
        let (range, words) = self.comment()?;
        let before = range.start - 20;
        self.select(before..before).await;
        self.input.insert("earlier ");
        let (moved, now) = self.comment()?;
        ensure!(
            moved.start == range.start + 8 && now == words,
            "typing before it broke it"
        );
        let word = words.find("lamp").ok_or("the passage has no lamp")?;
        let start = moved.start + word;
        let units = self.units(start);
        self.input.replace(units..units + 4, "lantern");
        let expected = words.replacen("lamp", "lantern", 1);
        let (moved, now) = self.comment()?;
        ensure!(now == expected, "after a correction it covers {now:?}");
        self.select(moved.end..moved.end).await;
        self.input.insert(" after");
        let (_, now) = self.comment()?;
        ensure!(now == expected, "typing past its end made it cover {now:?}");
        self.edit(Editor::save);
        let saved = self.saved_passage();
        ensure!(
            saved.as_ref() == Some(&expected),
            "reopened, it covers {saved:?}"
        );
        Ok("typed before and after, corrected a word inside, saved and read it back".into())
    }

    async fn comment_outside_edits(&mut self) -> Check {
        let (_, words) = self.comment()?;
        let text = self.text();
        let changed = words.replacen("lamp", "lantern", 1);
        let outside = format!("Another app.\n\n{}", text.replacen(&words, &changed, 1));
        fs::write(&self.path, outside).map_err(|e| e.to_string())?;
        self.wait(2300).await;
        let noticed = self.edit(|e| e.notice().is_some());
        ensure!(noticed, "the change went unnoticed");
        self.edit(Editor::reload);
        let (_, now) = self.comment()?;
        ensure!(now == changed, "after the outside edit it covers {now:?}");
        Ok("noticed another program's change, reloaded, and the comment covers it".into())
    }

    async fn selection_rects(&mut self) -> Check {
        // From the middle of the title into the second row of the paragraph under it.
        let (from, to) = self
            .edit(|e| {
                let column = e.column();
                let title = (0..column.len())
                    .find(|line| matches!(column.line_style(*line).0, Block::Heading(_)))?;
                let paragraph = (title + 1..column.len())
                    .find(|line| column.line_box(*line).is_some_and(|l| l.rows.len() > 1))?;
                let row = &column.line_box(paragraph)?.rows[1];
                Some((
                    column.line_start(title) + 6,
                    column.line_start(paragraph) + row.stops[row.stops.len() / 2].0,
                ))
            })
            .ok_or("found no heading above a wrapped paragraph")?;
        self.select(from..to).await;
        let units = self.edit(|e| e.bytes_to_utf16(&(from..to)));
        let rects = self.input.selection_rects(units.clone());
        ensure!(rects.len() >= 3, "only {} rects", rects.len());
        let (first, last) = (rects[0], rects[rects.len() - 1]);
        ensure!(
            first.size.height > last.size.height + 5.0,
            "the heading's rect is {} pt tall and the paragraph's {}",
            first.size.height,
            last.size.height
        );
        for (end, x, rect) in [
            (units.start, first.origin.x, first),
            (units.end, last.origin.x + last.size.width, last),
        ] {
            let caret = self.input.caret(end).ok_or("no caret")?;
            ensure!(
                (caret.origin.x - x).abs() < 1.0
                    && (caret.origin.y - rect.origin.y).abs() < 1.0
                    && (caret.size.height - rect.size.height).abs() < 1.0,
                "the caret at {end} is at {caret:?}, but the highlight there is {rect:?}"
            );
        }
        for pair in rects.windows(2) {
            ensure!(
                pair[1].origin.y >= pair[0].origin.y + pair[0].size.height - 0.2,
                "rects overlap: {pair:?}"
            );
        }
        // Every place in the selection finds itself again, except where a row wraps.
        let mut missed = 0;
        for offset in units.clone() {
            let caret = self.input.caret(offset).ok_or("no caret")?;
            let middle = CGPoint::new(
                caret.origin.x + 0.2,
                caret.origin.y + caret.size.height / 2.0,
            );
            missed += usize::from(self.input.offset_at(middle) != Some(offset));
        }
        ensure!(
            missed <= 1,
            "{missed} of {} places don't find themselves",
            units.len()
        );
        // The same question after scrolling, before and after the next frame.
        self.edit(|e| e.scroll_by(40.0));
        let moved = self.input.selection_rects(units)[0];
        let distance = first.origin.y - moved.origin.y;
        ensure!(
            (distance - 40.0).abs() < 0.5,
            "after scrolling 40 pt, rects moved {distance}"
        );
        Ok(format!(
            "{} rects from a {:.1} pt row to a {:.1} pt row match their carets; {} places find \
             themselves; rects follow scrolling at once",
            rects.len(),
            first.size.height,
            last.size.height,
            to - from
        ))
    }

    /// GPUI's positions need our `isEqual:`. See `equality.rs`.
    fn position_equality(&mut self) -> Check {
        let (a, b) = (self.input.range(3..9), self.input.range(3..9));
        let (a, b) = (a.ok_or("no range")?, b.ok_or("no range")?);
        let other = self.input.range(3..10).ok_or("no range")?;
        ensure!(a == b, "two ranges for the same text differ");
        ensure!(a != other, "ranges for different text are equal");
        ensure!(
            self.input.position(5) == self.input.position(5),
            "two positions for the same place differ"
        );
        Ok("UIKit can tell when two positions or ranges are the same".into())
    }

    /// UIKit keeps a tapped cursor where it is only at places that it knows end a line. See
    /// `tokenizer.rs`.
    async fn line_ends(&mut self) -> Check {
        let text = self.text();
        let end = text
            .find(" in it.\n")
            .ok_or("the first paragraph changed")?
            + " in it.".len();
        self.select(end..end).await;
        let units = self.units(end);
        let caret = self.input.caret(units).ok_or("no caret")?;
        let y = caret.origin.y + caret.size.height / 2.0;
        // Far to the right of the last word, and on the blank line under it.
        for (y, expected) in [(y, units), (y + caret.size.height, units + 1)] {
            let point = CGPoint::new(380.0, y);
            let got = self.input.offset_at(point);
            ensure!(
                got == Some(expected),
                "a tap at {point:?} is at {got:?}, not {expected}"
            );
            ensure!(
                self.input.ends_line(expected),
                "UIKit doesn't see that a line ends at {expected}"
            );
        }
        ensure!(
            !self.input.ends_line(units - 2),
            "a line ends inside a word"
        );
        // To the right of a row that wraps, which must not count as the next row.
        let above = CGPoint::new(380.0, y - caret.size.height);
        let wrapped = self.input.offset_at(above).ok_or("no place there")?;
        let row = self.input.caret(wrapped).ok_or("no caret")?;
        ensure!(
            row.origin.y < caret.origin.y - 1.0,
            "a tap beside a wrapped row is at {wrapped}, on the next row"
        );
        ensure!(
            self.input.ends_line(wrapped),
            "UIKit would move a tap beside a wrapped row on to the next"
        );
        Ok(
            "taps beside a paragraph's end, a blank line and a wrapped row stay on their row"
                .into(),
        )
    }

    /// UIKit keeps a dragged handle inside the view's size and ignores where its bounds start.
    fn input_view_area(&mut self) -> Check {
        let height = f64::from(self.edit(|e| e.size().1));
        let bounds = self.input.0.bounds();
        ensure!(
            bounds.origin == CGPoint::ZERO,
            "the view's bounds start at {:?}",
            bounds.origin
        );
        let text = self.input.0.maskView().ok_or("nothing hides the handles")?;
        let text = text.frame();
        ensure!(
            (text.size.height - height).abs() < 0.5 && text.origin.y > 0.0,
            "handles show in {text:?}, but the text is {height} pt tall"
        );
        ensure!(
            (bounds.size.height - text.max().y).abs() < 0.5,
            "the text ends at {} and the view at {}",
            text.max().y,
            bounds.size.height
        );
        Ok("handles can reach the last row and show only over the text".into())
    }

    async fn visible_words_stay(&mut self) -> Check {
        self.edit(|e| e.scroll_by(60.0));
        self.wait(50).await;
        let (first, last, before) = self.edit(|e| {
            let height = e.size().1;
            let mut row = |y: f32, step: f32| {
                let mut y = y;
                loop {
                    let at = e.position_at(60.0, y).offset;
                    let rect = e.first_rect(at..at);
                    if rect.y >= 0.0 && rect.y + rect.height <= height {
                        return at;
                    }
                    y += step;
                }
            };
            (row(1.0, 4.0), row(height - 1.0, -4.0), e.scroll())
        });
        for at in [first, last] {
            self.select(at..at + 1).await;
            let after = self.edit(|e| e.scroll());
            ensure!(
                (after - before).abs() < 0.1,
                "selecting at {at} scrolled from {before} to {after}"
            );
        }
        Ok("selecting in the first and last whole rows scrolls nothing".into())
    }

    /// Says where a finger holds a handle, as UIKit's gesture does. No gesture runs.
    async fn handle_at_edge(&mut self) -> Check {
        let word = self.text().find("toaster").ok_or("no toaster")?;
        self.select(word..word + 7).await;
        let text = self.input.0.maskView().ok_or("no mask")?.frame();
        let (from, to) = (text.origin.y as f32, text.max().y as f32);
        let before = self.edit(|e| e.scroll());

        self.hold_handle(Some((200.0, to - 30.0)));
        self.wait(100).await;
        self.hold_handle(Some((200.0, to - 4.0)));
        self.wait(500).await;
        self.hold_handle(None);
        let (down, range) = self.edit(|e| (e.scroll(), e.selection()));
        ensure!(down > before + 50.0, "it scrolled {} pt", down - before);
        ensure!(
            range.start == word && range.end > word + 100,
            "the selection is {range:?}, but began at {word}"
        );
        self.wait(200).await;
        let rest = self.edit(|e| e.scroll());
        ensure!(rest == down, "it went on scrolling after the finger lifted");

        self.hold_handle(Some((200.0, to - 30.0)));
        self.hold_handle(Some((200.0, from + 4.0)));
        self.wait(300).await;
        self.hold_handle(None);
        let up = self.edit(|e| e.scroll());
        ensure!(up < down, "holding a handle at the top didn't scroll");
        Ok(format!(
            "scrolled {:.0} pt in half a second at the bottom, back at the top, and stopped",
            down - before
        ))
    }

    fn hold_handle(&mut self, finger: Option<(f32, f32)>) {
        self.window
            .update(&mut self.cx, |view, _, cx| view.handle_dragged(finger, cx))
            .expect("the window is open");
    }

    async fn typing(&mut self, frames: &mut FrameTimingCollector) -> Value {
        let text = self.text();
        let middle = text.len() / 2;
        let at = text[middle..].find(' ').map_or(middle, |at| middle + at);
        self.select(at..at).await;
        self.wait(500).await;
        frames.collect_unseen();

        let sentence = "the lamp was on and the desk was clear so there was nothing left to do ";
        let mut keys = Vec::new();
        let mut events = Vec::new();
        let start = Instant::now();
        for (i, character) in sentence.chars().cycle().take(SAMPLES).enumerate() {
            let due = start + KEY_INTERVAL * i as u32;
            let wait = due.saturating_duration_since(Instant::now());
            self.cx.background_executor().timer(wait).await;
            let sent = Instant::now();
            self.input.insert(character.encode_utf8(&mut [0; 4]));
            keys.push((self.edit(|e| e.revision()), sent));
            events.extend(frames.collect_unseen());
        }
        self.wait(300).await;
        events.extend(frames.collect_unseen());
        let drawn = self
            .window
            .update(&mut self.cx, |view, _, _| view.drawn.clone())
            .ok()
            .flatten()
            .unwrap_or_default();
        let (mut latencies, mut builds) = (Vec::new(), Vec::new());
        for (revision, sent) in keys {
            let shown = drawn.iter().find(|(shown, _)| *shown >= revision);
            if let Some(frame) = shown.and_then(|(_, at)| frame_at(&events, *at)) {
                latencies.push(ms(frame.present.1 - sent));
                builds.push(ms(frame.draw.1 - frame.draw.0));
            }
        }
        latencies.sort_by(f64::total_cmp);
        builds.sort_by(f64::total_cmp);
        json!({
            "warning": "a simulator on a Mac; says nothing about a real iPhone",
            "samples": latencies.len(),
            "sent": SAMPLES,
            "p50_ms": percentile(&latencies, 0.5).map(round),
            "p95_ms": percentile(&latencies, 0.95).map(round),
            "max_ms": percentile(&latencies, 1.0).map(round),
            "frame_build_p95_ms": percentile(&builds, 0.95).map(round),
        })
    }
}
