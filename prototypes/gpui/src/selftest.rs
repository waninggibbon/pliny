//! `--self-test`: drives a real window with real AppKit events and prints one JSON object.

use std::ffi::OsString;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

use gpui::profiler::{FrameEvent, FrameTimingCollector, set_trace_enabled};
use gpui::{AppContext as _, AsyncApp, WindowHandle};
use pliny_proto_core::{Comments, DiskState, Document};
use serde_json::{Value, json};

use crate::editor::{Editor, Notice};
use crate::markdown::{Block, style};
use crate::native::{self, COMMAND, OPTION, RealInput, SHIFT, View};
use crate::undo;
use crate::view::{EditorView, decorations};

const SAMPLES: usize = 300;
const KEY_INTERVAL: Duration = Duration::from_millis(100);

enum Problem {
    Failed(String),
    NotTested(String),
}

/// What a check did, if it passed.
type Check = Result<String, Problem>;

macro_rules! ensure {
    ($condition:expr, $($message:tt)+) => {
        let holds: bool = $condition;
        if !holds {
            return Err(Problem::Failed(format!($($message)+)));
        }
    };
}

fn not_tested<T>(why: impl Into<String>) -> Result<T, Problem> {
    Err(Problem::NotTested(why.into()))
}

struct Test {
    window: WindowHandle<EditorView>,
    view: View,
    path: PathBuf,
    original: Vec<u8>,
    comments: Option<Vec<u8>>,
    /// Whether macOS is asking for frames. It doesn't while the display sleeps.
    has_display: bool,
    input: RealInput,
    /// Clicks sent to the window, to compare with those the editor heard.
    clicks_sent: usize,
    /// Someone used the mouse or keyboard at some point.
    was_interrupted: bool,
    cx: AsyncApp,
}

/// Prints how long the first frame took, for comparing builds.
pub fn startup(source: &Path) -> ExitCode {
    set_trace_enabled(true);
    let mut frames = FrameTimingCollector::new();
    let source = source.to_owned();
    crate::launch(async move |cx| {
        let window = crate::open_window(&source, true, cx).await?;
        let mut events = Vec::new();
        let mut waited = 0;
        while waited < 100 {
            let time = Duration::from_millis(50);
            cx.background_executor().timer(time).await;
            waited += 1;
            let drawn = window.update(cx, |view, _, _| view.drawn.clone())?;
            let first = drawn.iter().flatten().next();
            events.extend(frames.collect_unseen());
            if let Some(took) = first.and_then(|first| since_start(&events, first.1)) {
                println!("{took:.1}");
                std::process::exit(0);
            }
        }
        Err("macOS asked for no frames".into())
    });
    ExitCode::from(2)
}

/// Milliseconds from the start of the process to the end of the first presented frame that had
/// text in it.
fn since_start(events: &[FrameEvent], first_text: Instant) -> Option<f64> {
    let presented = present_after(events, first_text)?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    let presented = now.as_secs_f64() - presented.elapsed().as_secs_f64();
    Some((presented - native::process_start()?) * 1000.0)
}

const CHECKS: [&str; 11] = [
    "no_edit_save",
    "one_word_edit",
    "mixed_size_cursor",
    "mixed_size_selection",
    "scroll_to_end",
    "undo_redo",
    "comment_inside_edits",
    "comment_outside_edits",
    "composition",
    "symbol_fade_no_shift",
    "disk_conflict",
];

/// Runs checks over and over, to look for failures that come and go. `names` has commas between
/// them. Prints a line for each check and stops after `count` rounds, after 25 seconds or when
/// someone uses the Mac.
pub fn repeat(names: &str, count: usize, source: &Path) -> ExitCode {
    let names: Vec<String> = names.split(',').map(str::to_owned).collect();
    if names.iter().any(|name| !CHECKS.contains(&name.as_str())) {
        eprintln!("the checks are {}", CHECKS.join(", "));
        return ExitCode::from(2);
    }
    in_copy(source, async move |mut test, _| {
        let start = Instant::now();
        let mut failed = false;
        for round in 1..=count {
            for name in &names {
                let check = test.check(name).await;
                println!("{round} {name} {}: {}", check["status"], check["detail"]);
                failed |= check["status"] == "fail";
                if test.was_interrupted || start.elapsed() > Duration::from_secs(25) {
                    return failed;
                }
            }
        }
        failed
    })
}

pub fn run(source: &Path) -> ExitCode {
    in_copy(source, async |test, frames| {
        let report = drive(test, frames).await;
        println!("{report:#}");
        has_failure(&report)
    })
}

/// Opens a window on a temporary copy of a file and hands it to `act`, which says whether anything
/// failed.
fn in_copy(
    source: &Path,
    act: impl AsyncFnOnce(Test, &mut FrameTimingCollector) -> bool + 'static,
) -> ExitCode {
    // Tracing has to be on before the first frame.
    set_trace_enabled(true);
    let mut frames = FrameTimingCollector::new();

    let folder = match tempfile::tempdir() {
        Ok(folder) => folder,
        Err(error) => return fail(&error),
    };
    let path = match copy(source, folder.path()) {
        Ok(path) => path,
        Err(error) => return fail(&error),
    };

    crate::launch(async move |cx| {
        let input = RealInput::watch();
        let window = crate::open_window(&path, true, cx).await?;
        let view = window.update(cx, |_, window, _| View::new(window))?;
        let test = Test {
            window,
            view: view.ok_or("the window has no NSView")?,
            original: fs::read(&path)?,
            comments: fs::read(comments_path(&path)).ok(),
            path,
            has_display: true,
            input,
            clicks_sent: 0,
            was_interrupted: false,
            cx: cx.clone(),
        };
        let failed = act(test, &mut frames).await;
        // `NSApplication` ends the process itself when it quits, which would lose the exit code.
        drop(folder);
        std::process::exit(failed.into());
    });
    ExitCode::from(2)
}

fn fail(error: &dyn std::error::Error) -> ExitCode {
    eprintln!("{error}");
    ExitCode::from(2)
}

fn has_failure(report: &Value) -> bool {
    let checks = report["checks"].as_array();
    checks.is_none_or(|checks| checks.iter().any(|check| check["status"] == "fail"))
}

fn comments_path(document: &Path) -> PathBuf {
    let mut name = OsString::from(document.file_name().unwrap_or_default());
    name.push(".comments.json");
    document.with_file_name(".pliny").join(name)
}

fn copy(source: &Path, folder: &Path) -> std::io::Result<PathBuf> {
    let path = folder.join(source.file_name().unwrap_or_default());
    fs::copy(source, &path)?;
    if comments_path(source).exists() {
        fs::create_dir(folder.join(".pliny"))?;
        fs::copy(comments_path(source), comments_path(&path))?;
    }
    Ok(path)
}

async fn drive(mut test: Test, frames: &mut FrameTimingCollector) -> Value {
    test.wait(600).await;
    let first_text = test.drawn().first().map(|first| first.1);
    let startup = first_text.and_then(|at| since_start(&frames.collect_unseen(), at));

    let mut checks = Vec::new();
    for name in CHECKS {
        let mut check = test.check(name).await;
        eprintln!("{name} {}: {}", check["status"], check["detail"]);
        check["name"] = json!(name);
        checks.push(check);
    }
    test.reset().await;
    let typing = test.typing(SAMPLES, frames).await;
    let memory = native::memory_mb().map(round);
    let accessibility = test.check("accessibility").await;
    // The questions above make GPUI describe every frame for screen readers from then on.
    let with_screen_reader = test.typing(SAMPLES / 3, frames).await;
    test.reset().await;
    let allowed_before = native::quit_is_allowed();
    test.view.type_text("x");
    // This leaves a question open in the window, so it has to come last.
    let asks = allowed_before && !native::quit_is_allowed();
    json!({
        "app": "gpui",
        "checks": checks,
        "typing": typing,
        "startup_ms": startup.map(round),
        "memory_mb": memory,
        "quit_asks_about_unsaved_changes": asks,
        "accessibility": accessibility,
        "typing_with_screen_reader": with_screen_reader,
    })
}

/// Rounds to two decimal places.
fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn find(text: &str, passage: &str) -> Option<Range<usize>> {
    text.find(passage).map(|at| at..at + passage.len())
}

impl Test {
    /// Starts afresh and runs one check. If someone used the Mac meanwhile, the result can't be
    /// trusted either way.
    async fn check(&mut self, name: &str) -> Value {
        self.reset().await;
        self.clicks_sent = self.clicks_heard();
        let result = match name {
            "no_edit_save" => self.no_edit_save().await,
            "one_word_edit" => self.one_word_edit().await,
            "mixed_size_cursor" => self.mixed_size_cursor().await,
            "mixed_size_selection" => self.mixed_size_selection().await,
            "scroll_to_end" => self.scroll_to_end().await,
            "undo_redo" => self.undo_redo().await,
            "comment_inside_edits" => self.comment_inside_edits().await,
            "comment_outside_edits" => self.comment_outside_edits().await,
            "composition" => self.composition().await,
            "symbol_fade_no_shift" => self.symbol_fade_no_shift().await,
            "disk_conflict" => self.disk_conflict().await,
            "accessibility" => self.accessibility().await,
            _ => unreachable!("{name} is not a check"),
        };
        let extra = self.clicks_heard().saturating_sub(self.clicks_sent);
        let result = if extra == 0 {
            result
        } else {
            let outcome = match result {
                Ok(detail) => format!("pass: {detail}"),
                Err(Problem::Failed(why)) => format!("fail: {why}"),
                Err(Problem::NotTested(why)) => format!("not_tested: {why}"),
            };
            Err(Problem::Failed(format!(
                "the editor heard {extra} more clicks than the test sent. The check itself ended with {outcome}"
            )))
        };
        let (status, detail) = match result {
            Ok(detail) => ("pass", detail),
            Err(Problem::Failed(why)) => ("fail", why),
            Err(Problem::NotTested(why)) => ("not_tested", why),
        };
        match self.interruption() {
            Some(input) => json!({
                "status": "not_tested",
                "detail": format!(
                    "someone used the Mac during this check ({input}). It would have been \
                     {status}: {detail}"
                ),
            }),
            None => json!({ "status": status, "detail": detail }),
        }
    }

    /// What someone did with the mouse or keyboard since the last call.
    fn interruption(&mut self) -> Option<String> {
        let input = self.input.take();
        self.was_interrupted |= input.is_some();
        input
    }

    /// Lets time pass, and leaves the window with an up to date frame.
    async fn wait(&mut self, milliseconds: u64) {
        let time = Duration::from_millis(milliseconds);
        self.cx.background_executor().timer(time).await;
        // Drawing the frames that macOS doesn't ask for keeps every check working but the timings.
        if !self.has_display {
            self.draw();
        }
    }

    fn draw(&mut self) {
        let window = self.window.into();
        let drawn = self.cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        });
        drawn.expect("the window is open");
    }

    /// Waits for a few frames, so that what follows sees the result of what came before.
    async fn settle(&mut self) {
        self.wait(50).await;
    }

    fn edit<R>(&mut self, act: impl FnOnce(&mut Editor) -> R) -> R {
        let result = self.window.update(&mut self.cx, |view, _, cx| {
            cx.notify();
            act(&mut view.editor.borrow_mut())
        });
        result.expect("the window is open")
    }

    fn text(&mut self) -> String {
        self.edit(|e| e.text().to_owned())
    }

    fn selection(&mut self) -> Range<usize> {
        self.edit(|e| e.selection())
    }

    fn file(&self) -> Vec<u8> {
        fs::read(&self.path).unwrap_or_default()
    }

    async fn reset(&mut self) {
        fs::write(&self.path, &self.original).expect("the temporary folder is writable");
        if let Some(comments) = &self.comments {
            fs::write(comments_path(&self.path), comments).expect("still writable");
        }
        self.edit(|e| {
            e.reload();
            e.select(0, 0);
        });
        let mut frames = FrameTimingCollector::new();
        self.has_display = true;
        self.wait(100).await;
        let events = frames.collect_unseen();
        self.has_display = events
            .iter()
            .any(|event| matches!(event, FrameEvent::Present(_)));
        self.settle().await;
    }

    /// Scrolls to a place in the text, then clicks on it.
    async fn click_at(
        &mut self,
        offset: usize,
        clicks: isize,
        flags: usize,
    ) -> Result<(), Problem> {
        let before = self.edit(|e| {
            let before = (e.selection(), e.is_reversed());
            e.select(offset, offset);
            before
        });
        self.settle().await;
        let rect = self.edit(|e| {
            let rect = e.cursor_rect();
            let (selection, reversed) = before;
            if reversed {
                e.select(selection.end, selection.start);
            } else {
                e.select(selection.start, selection.end);
            }
            rect
        });
        let y = rect.y + rect.height / 2.0;
        self.click(rect.x + 0.5, y, clicks, flags)?;
        self.settle().await;
        Ok(())
    }

    /// Clicks, and makes sure that the editor heard it at once.
    ///
    /// AppKit keeps clicks on the window's edge to itself, in case they start a resize. It may send
    /// them on half a second later, in the middle of something else.
    fn click(&mut self, x: f32, y: f32, clicks: isize, flags: usize) -> Result<(), Problem> {
        self.view.click(x, y, clicks, flags);
        self.expect_clicks(clicks as usize, x, y)
    }

    fn drag(&mut self, from: (f32, f32), to: (f32, f32)) -> Result<(), Problem> {
        self.view.drag(from, to);
        self.expect_clicks(1, from.0, from.1)
    }

    fn expect_clicks(&mut self, count: usize, x: f32, y: f32) -> Result<(), Problem> {
        self.clicks_sent += count;
        let heard = self.clicks_heard();
        ensure!(
            heard >= self.clicks_sent,
            "a click at ({x}, {y}) did not reach the editor"
        );
        ensure!(
            heard == self.clicks_sent,
            "a click that the test did not send, or one held back from earlier, came before the \
             one at ({x}, {y})"
        );
        Ok(())
    }

    fn clicks_heard(&mut self) -> usize {
        let heard = self
            .window
            .update(&mut self.cx, |view, _, _| view.mouse_downs);
        heard.expect("the window is open")
    }

    fn comment(&mut self) -> Result<(Range<usize>, String), Problem> {
        let found = self.edit(|e| {
            let comment = e.attached_comments().next();
            comment.map(|(_, _, range)| (range.clone(), e.text()[range].to_owned()))
        });
        found.map_or_else(|| not_tested("the file has no attached comment"), Ok)
    }

    /// What the comment is attached to for someone who opens the saved files afresh.
    fn saved_passage(&self) -> Option<String> {
        let document = Document::open(&self.path).ok()?;
        let comments = Comments::load(&document).ok()?;
        let range = comments.iter().next()?.range()?;
        Some(document.text()[range].to_owned())
    }

    // Checks

    async fn no_edit_save(&mut self) -> Check {
        self.view.press(native::S, COMMAND);
        self.settle().await;
        ensure!(
            self.file() == self.original,
            "Cmd-S changed an unedited file"
        );
        self.click_at(self.original.len() / 2, 1, 0).await?;
        self.view.type_text("x");
        self.view.press(native::BACKSPACE, 0);
        self.view.press(native::S, COMMAND);
        self.settle().await;
        ensure!(
            self.file() == self.original,
            "typing and deleting a letter left a change"
        );
        Ok("Cmd-S gave identical bytes, untouched and after typing and deleting a letter".into())
    }

    async fn one_word_edit(&mut self) -> Check {
        let text = self.text();
        // A plain word past the middle, with plain words around it.
        let is_plain = |word: &str| word.len() >= 5 && word.chars().all(|c| c.is_ascii_lowercase());
        let mut at = 0;
        let mut words = text.split(' ').map(|word| {
            at += word.len() + 1;
            (at - word.len() - 1, word)
        });
        let found = words.find(|(start, word)| *start > text.len() / 2 && is_plain(word));
        let Some((at, _)) = found else {
            return not_tested("found no plain word to change");
        };
        self.click_at(at + 3, 2, 0).await?;
        let word = self.selection();
        let old = text[word.clone()].to_owned();
        ensure!(is_plain(&old), "double-clicking selected {old:?}");
        self.view.type_text("replaced");
        self.settle().await;
        let mut expected = text;
        expected.replace_range(word.clone(), "replaced");
        ensure!(
            self.text() == expected,
            "typing over {old:?} changed something else"
        );
        self.view.press(native::S, COMMAND);
        self.settle().await;
        // Compares bytes on disk, so line endings and a byte order mark count too.
        let file = self.file();
        let same_start = file
            .iter()
            .zip(&self.original)
            .take_while(|(a, b)| a == b)
            .count();
        let pairs = file.iter().rev().zip(self.original.iter().rev());
        let same_end = pairs.take_while(|(a, b)| a == b).count();
        let changed = self.original.len().saturating_sub(same_start + same_end);
        ensure!(file != self.original, "nothing was saved");
        ensure!(
            changed <= old.len(),
            "{changed} bytes changed for a {} byte word",
            old.len()
        );
        Ok(format!(
            "double-clicked {old:?}, typed over it, and only its bytes changed on disk"
        ))
    }

    /// The first line of a heading that has a wrapped paragraph soon after it.
    fn heading_and_paragraph(&mut self) -> Result<(usize, usize), Problem> {
        let found = self.edit(|e| {
            let count = e.column().len();
            e.lay_out_more(Duration::from_secs(5));
            let column = e.column();
            (0..count).find_map(|line| {
                let is_heading = matches!(column.line_style(line).0, Block::Heading(_));
                let near = line + 1..(line + 5).min(count);
                let is_wrapped = |i: &usize| {
                    column.line_style(*i).0 == Block::Body
                        && column.line_box(*i).is_some_and(|l| l.rows.len() > 1)
                };
                let paragraph = near.into_iter().find(is_wrapped)?;
                let has_text_before = (0..line).any(|i| column.line_text(i).len() > 60);
                (is_heading && has_text_before).then_some((line, paragraph))
            })
        });
        found.map_or_else(
            || not_tested("found no heading near a wrapped paragraph"),
            Ok,
        )
    }

    async fn mixed_size_cursor(&mut self) -> Check {
        let (heading, _) = self.heading_and_paragraph()?;
        let start = self.edit(|e| {
            let column = e.column();
            let line = (0..heading)
                .rev()
                .find(|line| column.line_text(*line).len() > 60);
            line.map(|line| column.line_start(line) + 40)
        });
        let Some(start) = start else {
            return not_tested("no long line before the heading to start from");
        };
        self.click_at(start, 1, 0).await?;
        let goal = self.edit(|e| e.cursor_rect().x);

        // Goes down through 80 rows and comes back up.
        let mut down = Vec::new();
        let mut heights = Vec::new();
        for _ in 0..80 {
            let (offset, rect, scroll, row_width) = self.cursor_details();
            down.push(offset);
            let height = (rect.height * 10.0).round() / 10.0;
            if !heights.contains(&height) {
                heights.push(height);
            }
            ensure!(
                (rect.x - goal).abs() < 12.0 || (rect.x < goal && rect.x >= row_width - 0.5),
                "the cursor drifted from x={goal} to x={} at byte {offset}",
                rect.x
            );
            ensure!(
                rect.y >= 0.0 && rect.bottom() <= 850.0,
                "the cursor left the window at byte {offset}"
            );
            self.view.press(native::DOWN, 0);
            self.wait(12).await;
            let (_, next, next_scroll, _) = self.cursor_details();
            let gap = (next.y + next_scroll) - (rect.bottom() + scroll);
            ensure!(
                gap.abs() < 0.2,
                "down skipped {gap} points after byte {offset}"
            );
        }
        for expected in down.iter().rev() {
            self.view.press(native::UP, 0);
            self.wait(12).await;
            let offset = self.selection().start;
            ensure!(
                offset == *expected,
                "up went to byte {offset}, not {expected}"
            );
        }
        ensure!(heights.len() >= 3, "only met rows of heights {heights:?}");

        // Clicks between the letters of every visible row.
        let heading = self.line_start(heading);
        self.click_at(heading, 1, 0).await?;
        let rows = self.edit(|e| {
            let mut points = Vec::new();
            for line in e.visible_lines() {
                let start = e.column().line_start(line);
                let stops: Vec<_> = {
                    let laid_out = e.column().line_box(line);
                    let rows = laid_out.map_or(&[][..], |l| &l.rows);
                    rows.iter()
                        .filter_map(|row| row.stops.get(row.stops.len() / 2))
                        .copied()
                        .collect()
                };
                for (offset, _) in stops {
                    let rect = e.first_rect(start + offset..start + offset);
                    // The bottom few points of the window belong to AppKit, for resizing.
                    if rect.y > 0.0 && rect.bottom() < 840.0 {
                        points.push((start + offset, rect));
                    }
                }
            }
            points
        });
        for (offset, rect) in &rows {
            // Near the top and the bottom of the row, where a wrong row height would show.
            for y in [rect.y + 1.5, rect.bottom() - 1.5] {
                self.click(rect.x + 0.5, y, 1, 0)?;
                // Lets the click count and the frame pass.
                self.wait(4).await;
                let got = self.selection();
                ensure!(
                    got == (*offset..*offset),
                    "clicking byte {offset} chose {got:?}"
                );
            }
        }
        heights.sort_by(f32::total_cmp);
        Ok(format!(
            "80 rows down and back with arrow keys through row heights {heights:?} pt, keeping x; \
             clicked the middle of {} rows near their top and bottom edges",
            rows.len()
        ))
    }

    fn line_start(&mut self, line: usize) -> usize {
        self.edit(|e| e.column().line_start(line))
    }

    /// The cursor's offset and box, the scroll position, and where the cursor's row ends.
    fn cursor_details(&mut self) -> (usize, crate::layout::Rect, f32, f32) {
        self.edit(|e| {
            let head = e.head();
            let line = e.column().line_at(head.offset);
            let start = e.column().line_start(line);
            let left = e.column_x();
            let end = e.column().line_box(line).map_or(0.0, |laid_out| {
                let row = &laid_out.rows[laid_out.row_at(head.offset - start, head.affinity)];
                row.stops[row.stops.len() - 1].1
            });
            (head.offset, e.cursor_rect(), e.scroll(), left + end)
        })
    }

    async fn mixed_size_selection(&mut self) -> Check {
        let (heading, paragraph) = self.heading_and_paragraph()?;
        let from = self.line_start(heading) + 6;
        let to = self.edit(|e| {
            let column = e.column();
            let row = &column.line_box(paragraph).expect("laid out").rows[1];
            column.line_start(paragraph) + row.stops[row.stops.len() / 2].0
        });
        self.click_at(from, 1, 0).await?;
        // Brings both ends into view.
        self.edit(|e| e.scroll_by(300.0));
        self.settle().await;
        let (a, b) = self.edit(|e| (e.first_rect(from..from), e.first_rect(to..to)));
        let middle = |r: crate::layout::Rect| (r.x + 0.5, r.y + r.height / 2.0);
        self.drag(middle(a), middle(b))?;
        self.settle().await;
        let got = self.selection();
        ensure!(
            got == (from..to),
            "dragging from byte {from} to {to} selected {got:?}"
        );
        let rects = self.edit(|e| e.range_rects(from..to, true));
        for pair in rects.windows(2) {
            let gap = pair[1].y - pair[0].bottom();
            ensure!(
                gap.abs() < 0.2,
                "the highlight has a {gap} point gap or overlap"
            );
        }
        let taller = rects[0].height > rects[rects.len() - 1].height;
        ensure!(
            taller,
            "the heading's highlight is no taller than the paragraph's"
        );

        // Shift extends from the same anchor, by keys and by clicking.
        self.view.press(native::LEFT, SHIFT);
        self.view.press(native::RIGHT, SHIFT | OPTION);
        let got = self.selection();
        ensure!(
            got.start == from && got.end >= to,
            "Shift lost the anchor: {got:?}"
        );
        self.view.press(native::RIGHT, SHIFT | COMMAND);
        let row_end = self.selection().end;
        self.view.press(native::UP, SHIFT);
        ensure!(
            self.selection().end < row_end,
            "Shift-Up did not move back a row"
        );
        self.click_at(from + 3, 1, SHIFT).await?;
        let got = self.selection();
        ensure!(
            got == (from..from + 3),
            "Shift-click at byte {} with the anchor at {from} selected {got:?}",
            from + 3
        );
        self.click_at(from + 3, 3, 0).await?;
        let line = self.edit(|e| {
            let start = e.column().line_start(heading);
            start..start + e.column().line_text(heading).len() + 1
        });
        let got = self.selection();
        ensure!(got == line, "triple click selected {got:?}, not {line:?}");
        self.view.press(native::A, COMMAND);
        let all = 0..self.text().len();
        ensure!(self.selection() == all, "Cmd-A missed some text");
        Ok(format!(
            "dragged from a heading into a wrapped paragraph across {} rows with no gaps; \
             Shift-arrows, Shift-click, triple click and Cmd-A. Copying is left to `cargo test` \
             because it would replace your clipboard",
            rects.len()
        ))
    }

    async fn scroll_to_end(&mut self) -> Check {
        let mut frames = FrameTimingCollector::new();
        let mut scroll = 0.0;
        let mut ticks = 0;
        loop {
            self.view.scroll(120, 500.0, 400.0);
            self.wait(8).await;
            let (now, end) = self.edit(|e| (e.scroll(), e.max_scroll()));
            ticks += 1;
            if now >= end - 0.5 {
                break;
            }
            ensure!(now > scroll, "scrolling stopped at {now} of {end}");
            ensure!(ticks < 3000, "never reached the end");
            scroll = now;
        }
        self.settle().await;
        let last = self.edit(|e| {
            let line = e.column().len() - 1;
            let end = e.text().len();
            (
                e.visible_lines().contains(&line),
                e.first_rect(end..end).bottom(),
            )
        });
        ensure!(
            last.0 && last.1 <= 850.0,
            "the last line is not fully visible: {last:?}"
        );
        let seen = frames.collect_unseen();
        let slowest = seen.iter().filter_map(|event| match event {
            FrameEvent::Draw(draw) => Some(ms(draw.draw_end - draw.draw_start)),
            FrameEvent::Present(_) => None,
        });
        let slowest = round(slowest.fold(0.0, f64::max));

        self.view.press(native::UP, COMMAND);
        self.settle().await;
        ensure!(
            self.edit(|e| e.visible_lines().start) == 0,
            "Cmd-Up did not show the start"
        );
        self.view.press(native::DOWN, COMMAND);
        self.settle().await;
        let cursor = self.edit(|e| e.cursor_rect());
        ensure!(
            self.selection().start == self.text().len(),
            "Cmd-Down missed the end"
        );
        ensure!(
            cursor.y > 0.0 && cursor.bottom() <= 850.0,
            "the cursor is off screen"
        );
        Ok(format!(
            "{ticks} scroll events to the end, slowest frame {slowest} ms to build; Cmd-Up and \
             Cmd-Down show both ends"
        ))
    }

    async fn undo_redo(&mut self) -> Check {
        let original = self.text();
        // Next to the comment if there is one, so that undo has it to restore.
        let at = self
            .comment()
            .map_or(original.len() / 2, |(range, _)| range.start + 2);
        self.click_at(at, 1, 0).await?;
        let at = self.selection().start;
        let pause = undo::PAUSE.as_millis() as u64 + 100;
        let passage = self.comment().ok();

        self.view.type_text("one two");
        self.wait(pause).await;
        self.view.type_text(" three");
        self.view.press(native::LEFT, 0);
        self.view.type_text("x");
        self.view.press(native::S, COMMAND);
        self.view.type_text("y");
        let edited = self.text();
        ensure!(
            edited[at..].starts_with("one two threxye"),
            "typed {:?}",
            &edited[at..at + 15]
        );
        // A pause, a cursor move and a save each ended a step.
        let steps = ["one two threxe", "one two three", "one two", ""];
        for typed in steps {
            self.view.press(native::Z, COMMAND);
            let mut expected = original.clone();
            expected.insert_str(at, typed);
            ensure!(self.text() == expected, "undo did not go back to {typed:?}");
        }
        ensure!(
            self.selection() == (at..at),
            "undo left the cursor elsewhere"
        );
        ensure!(
            self.comment().ok() == passage,
            "undo left the comment elsewhere"
        );
        for _ in steps {
            self.view.press(native::Z, COMMAND | SHIFT);
        }
        ensure!(self.text() == edited, "redo did not bring everything back");
        ensure!(
            self.selection() == (at + 14..at + 14),
            "redo left the cursor elsewhere"
        );
        for _ in steps {
            self.view.press(native::Z, COMMAND);
        }

        // Replacing a selection comes back selected.
        self.click_at(at + 1, 2, 0).await?;
        let word = self.selection();
        self.view.type_text("z");
        self.view.press(native::Z, COMMAND);
        ensure!(
            self.selection() == word,
            "undo did not select the replaced word again"
        );

        let mut detail = "steps split at a pause, a cursor move and a save; text and selection \
                          came back both ways"
            .to_owned();
        if let Some((range, words)) = passage {
            // Deletes the whole passage, which detaches the comment.
            self.click_at(range.start, 1, 0).await?;
            self.click_at(range.end, 1, SHIFT).await?;
            self.view.press(native::BACKSPACE, 0);
            ensure!(self.comment().is_err(), "the comment outlived its passage");
            self.view.press(native::Z, COMMAND);
            let back = self.comment().ok();
            ensure!(
                back == Some((range, words)),
                "the comment came back as {back:?}"
            );
            detail.push_str("; a comment came back with its deleted passage");
        } else {
            return not_tested("text and selection passed, but the file has no comment to restore");
        }
        self.view.press(native::S, COMMAND);
        ensure!(
            self.file() == self.original,
            "saving after undoing everything left a change"
        );
        Ok(detail)
    }

    async fn comment_inside_edits(&mut self) -> Check {
        let (range, words) = self.comment()?;
        // Before the passage, inside it, and right after it.
        self.click_at(range.start.saturating_sub(20), 1, 0).await?;
        self.view.type_text("earlier ");
        let (moved, now) = self.comment()?;
        ensure!(
            moved.start == range.start + 8 && now == words,
            "typing before it broke it"
        );
        self.click_at(moved.start + words.len() / 2, 1, 0).await?;
        let at = self.selection().start;
        ensure!(
            moved.contains(&at),
            "clicking inside {moved:?} went to {at}"
        );
        let at = at - moved.start;
        self.view.type_text("inside ");
        let mut expected = words.clone();
        expected.insert_str(at, "inside ");
        let (inside, now) = self.comment()?;
        ensure!(now == expected, "after typing inside it, it covers {now:?}");
        self.click_at(inside.end, 1, 0).await?;
        self.view.type_text(" after");
        let (_, now) = self.comment()?;
        ensure!(
            now == expected,
            "after typing past its end, it covers {now:?}"
        );
        self.view.press(native::S, COMMAND);
        self.settle().await;
        let saved = self.saved_passage();
        ensure!(
            saved.as_ref() == Some(&expected),
            "reopened from disk, it covers {saved:?}"
        );
        Ok("typed before, inside and after the passage, saved, and read it back from disk".into())
    }

    async fn comment_outside_edits(&mut self) -> Check {
        let (range, words) = self.comment()?;
        let text = self.text();
        let mut outside = text.clone();
        let word = words.split(' ').nth(1).unwrap_or(&words);
        let word = find(&words, word).expect("it came from there");
        outside.replace_range(
            range.start + word.start..range.start + word.end,
            "rewritten",
        );
        outside.insert_str(0, "A paragraph from another app.\n\n");
        fs::write(&self.path, &outside).map_err(|e| Problem::Failed(e.to_string()))?;
        // The editor looks every two seconds.
        self.wait(2300).await;
        let changed = Some(Notice::DiskChanged(DiskState::Changed));
        ensure!(
            self.edit(|e| e.notice().cloned()) == changed,
            "the change went unnoticed"
        );
        self.edit(Editor::reload);
        self.settle().await;
        let mut expected = words;
        expected.replace_range(word, "rewritten");
        let (_, now) = self.comment()?;
        ensure!(now == expected, "after the outside edit it covers {now:?}");
        Ok(
            "another program added a paragraph above and changed a word inside; the editor \
            noticed, reloaded, and the comment covers the changed passage"
                .into(),
        )
    }

    async fn composition(&mut self) -> Check {
        let text = self.text();
        self.click_at(text.len() / 2, 1, 0).await?;
        let at = self.selection().start;
        let units = self.edit(|e| e.bytes_to_utf16(&(at..at)).start);
        let with = |typed: &str| {
            let mut text = text.clone();
            text.insert_str(at, typed);
            text
        };

        // The calls a Japanese input method makes while "nihon" becomes 日本.
        for typed in ["n", "に", "にh", "にほ", "にほn", "にほん", "日本"] {
            let end = typed.encode_utf16().count();
            self.view.set_marked_text(typed, end..end);
            ensure!(
                self.text() == with(typed),
                "half-typed {typed:?} did not show"
            );
            let marked = self.view.marked_range();
            ensure!(
                marked.location == units && marked.length == end,
                "marked {marked:?}"
            );
        }
        let underlined = self.edit(|e| {
            let line = e.column().line_at(at);
            let runs = decorations(e, line);
            runs.iter()
                .filter(|r| r.underline.is_some())
                .map(|r| r.len)
                .sum::<u32>()
        });
        ensure!(
            underlined as usize >= "日本".len(),
            "half-typed text is not underlined"
        );
        // Asked before the next frame, as input methods do.
        let candidate = self.view.first_rect(units..units + 2);
        let cursor = self.edit(|e| e.first_rect(at..at));
        ensure!(
            (candidate.0 - f64::from(cursor.x)).abs() < 1.5
                && (candidate.2 - f64::from(cursor.bottom())).abs() < 1.5,
            "candidates would show at {candidate:?}, not next to {cursor:?}"
        );
        self.settle().await;
        self.view.insert_text("日本", None);
        ensure!(self.text() == with("日本"), "committing changed the text");
        ensure!(
            self.edit(|e| e.marked()).is_none(),
            "text stayed half-typed after committing"
        );
        self.view.press(native::Z, COMMAND);
        ensure!(
            self.text() == text,
            "undo did not remove the composition in one step"
        );

        // Press-and-hold replaces the letter that is already there.
        self.view.type_text("e");
        self.view.insert_text("è", Some(units..units + 1));
        ensure!(
            self.text() == with("è"),
            "press-and-hold did not replace the letter"
        );
        self.view.press(native::Z, COMMAND);

        let done = "made the calls macOS makes for Japanese and for press-and-hold: half-typed text \
                    showed underlined with candidates at the cursor, and committed as one undo step";
        let source = self.view.input_source();
        let has_dead_keys = ["com.apple.keylayout.US", "com.apple.keylayout.ABC"];
        if !has_dead_keys.contains(&source.as_str()) {
            return not_tested(format!(
                "{done}. Dead keys need a US or ABC layout, not {source:?}"
            ));
        }
        if !self.view.is_key() || !self.has_display {
            return not_tested(format!(
                "{done}. Dead keys were not tried, because macOS only handles them for the app in \
                 front of an unlocked screen"
            ));
        }
        self.view.press_physical(native::E, OPTION);
        ensure!(
            self.edit(|e| e.marked()).is_some(),
            "Option-E did not start an accent"
        );
        self.view.press_physical(native::E, 0);
        ensure!(self.text() == with("é"), "Option-E then E did not make é");
        Ok(format!(
            "{done}. Option-E then E went through macOS's own input system and made é. No real \
             Japanese input method was used"
        ))
    }

    async fn symbol_fade_no_shift(&mut self) -> Check {
        // A line whose first bold phrase has text on both sides, and a heading.
        let found = self.edit(|e| {
            e.lay_out_more(Duration::from_secs(5));
            let symbols = &e.parsed().symbols;
            let column = e.column();
            let of = |wanted: &dyn Fn(Block, u8) -> bool| {
                symbols.iter().find_map(|symbol| {
                    let line = column.line_at(symbol.range.start);
                    let (block, spans) = column.line_style(line);
                    let mut at = column.line_start(line);
                    let flags = spans.iter().find_map(|(len, flags)| {
                        at += len;
                        (at > symbol.range.end).then_some(*flags)
                    });
                    let matches = wanted(block, flags.unwrap_or(0));
                    matches.then(|| (line, symbol.range.clone(), symbol.construct.clone()))
                })
            };
            [
                ("bold", of(&|b, f| b == Block::Body && f & style::BOLD != 0)),
                ("link", of(&|b, f| b == Block::Body && f & style::LINK != 0)),
                ("heading", of(&|b, _| matches!(b, Block::Heading(_)))),
            ]
        });
        let mut tested = Vec::new();
        for (kind, place) in found {
            let Some((line, symbol, construct)) = place else {
                continue;
            };
            // Alpha of the symbol, and the position of every letter and row.
            let look = |e: &mut Editor| {
                let start = e.column().line_start(line);
                let mut at = start;
                let runs = decorations(e, line);
                let run = runs.iter().find(|run| {
                    at += run.len as usize;
                    at > symbol.start
                });
                let alpha = run.map_or(0.0, |run| run.color.a);
                let laid_out = e.column().line_box(line).expect("laid out");
                let rows: Vec<_> = laid_out.rows.iter().map(|r| r.stops.clone()).collect();
                let glyphs: Vec<_> = laid_out
                    .rows
                    .iter()
                    .flat_map(|row| &row.fragments)
                    .flat_map(|f| {
                        f.layout
                            .runs
                            .iter()
                            .flat_map(|run| &run.glyphs)
                            .map(|g| (f.x + f32::from(g.position.x)).to_bits())
                            .collect::<Vec<_>>()
                    })
                    .collect();
                (alpha, e.column().line_top(line), rows, glyphs)
            };
            let elsewhere = if line > 3 { 0 } else { self.original.len() / 2 };
            self.click_at(elsewhere, 1, 0).await?;
            let away = self.edit(look);
            self.click_at((construct.start + construct.end) / 2, 1, 0)
                .await?;
            let inside = self.edit(look);
            ensure!(
                (away.0 - 0.35).abs() < 0.001,
                "{kind} symbols have opacity {}",
                away.0
            );
            ensure!(
                inside.0 == 1.0,
                "{kind} symbols stay at {} with the cursor in",
                inside.0
            );
            ensure!(away.1 == inside.1, "the {kind} line moved");
            ensure!(
                away.2 == inside.2 && away.3 == inside.3,
                "text in the {kind} line shifted"
            );
            tested.push(kind);
        }
        if tested.is_empty() {
            return not_tested("the file has no bold text, links or headings");
        }
        Ok(format!(
            "{}: symbols went from 35% to 100% opacity when clicking inside, and no glyph's \
             position changed by even one bit",
            tested.join(", ")
        ))
    }

    async fn disk_conflict(&mut self) -> Check {
        self.click_at(self.original.len() / 2, 1, 0).await?;
        self.view.type_text("mine");
        let mine = self.text();
        let theirs = b"Another app wrote this.\n";
        fs::write(&self.path, theirs).map_err(|e| Problem::Failed(e.to_string()))?;
        self.view.press(native::S, COMMAND);
        self.settle().await;
        ensure!(
            self.file() == theirs,
            "Cmd-S overwrote the other app's version"
        );
        ensure!(self.text() == mine, "the unsaved text was lost");
        let changed = Some(Notice::DiskChanged(DiskState::Changed));
        ensure!(
            self.edit(|e| e.notice().cloned()) == changed,
            "the conflict was not reported"
        );
        let title = self
            .window
            .update(&mut self.cx, |view, _, _| view.title().to_owned());
        ensure!(
            title.is_ok_and(|t| t.contains("Edited")),
            "the title stopped showing changes"
        );
        self.edit(Editor::keep_mine);
        self.view.press(native::S, COMMAND);
        self.settle().await;
        let saved = Document::open(&self.path).map(|d| d.text().to_owned());
        ensure!(
            saved.is_ok_and(|text| text == mine),
            "keeping my version did not save it"
        );
        Ok(
            "Cmd-S left the other version alone, kept the unsaved text and said so; choosing to \
            keep mine and saving again replaced it"
                .into(),
        )
    }

    /// Asks what VoiceOver asks, in the same way, but from inside the app.
    async fn accessibility(&mut self) -> Check {
        let text = self.text();
        let middle = text.len() / 2;
        self.click_at(middle, 1, 0).await?;
        self.view.focused_element();
        // The first answer turns descriptions on. The next frame has them.
        self.settle().await;
        // AccessKit gives nothing focus while the window isn't in front.
        let is_key = self.view.is_key();
        if is_key {
            let role = self.view.focused_element().map(|element| element.role());
            ensure!(
                role.as_deref() == Some("AXTextArea"),
                "the focus is on {role:?}"
            );
        }
        let Some(element) = self.view.text_element() else {
            return Err(Problem::Failed("found no text area".into()));
        };
        let units = text.encode_utf16().count();
        ensure!(
            element.length() as usize == units,
            "it says {} characters",
            element.length()
        );
        let whole = element.string(0..units);
        ensure!(whole == text, "the text it reads is not the document");

        let at = self.edit(|e| e.bytes_to_utf16(&e.selection()).start);
        let selected = element.selected_range();
        ensure!(
            selected.location == at,
            "it says the cursor is at {selected:?}"
        );
        self.view.press(native::DOWN, 0);
        self.settle().await;
        let head = self.edit(|e| e.bytes_to_utf16(&e.selection()).start);
        let moved = element.selected_range();
        ensure!(
            moved.location == head,
            "it did not follow the cursor to {head}: {moved:?}"
        );

        let letter = self.edit(|e| {
            let bytes = e.utf16_to_bytes(&(at..at));
            e.first_rect(bytes)
        });
        let frame = element.frame(at..at + 1, &self.view);
        let near = (frame.0 - f64::from(letter.x)).abs() < 2.0
            && (frame.1 - f64::from(letter.y)).abs() < 2.0;
        ensure!(near, "it outlines {frame:?} for a letter at {:?}", letter);
        let on_row = element.row(at);
        let expected = self.edit(|e| {
            let at = e.utf16_to_bytes(&(at..at)).start;
            let (start, end) = e.row_ends(at);
            e.bytes_to_utf16(&(start..end))
        });
        ensure!(
            on_row.location == expected.start,
            "its row is {on_row:?}, not {expected:?}"
        );

        element.select(at..at + 4);
        self.settle().await;
        let got = self.edit(|e| e.bytes_to_utf16(&e.selection()));
        ensure!(got == (at..at + 4), "selecting through it gave {got:?}");
        let done = "a text area gives the whole text, the cursor as it moves, where a letter is and \
                    which row it is on, and lets a selection be set. Asked from inside the app, \
                    without VoiceOver";
        if !is_key {
            return not_tested(format!(
                "{done}. Whether it has focus is unknown, because the window was not in front"
            ));
        }
        Ok(format!("it has focus, and {done}"))
    }

    // Measurements

    fn drawn(&mut self) -> Vec<(u64, Instant)> {
        let drawn = self.window.update(&mut self.cx, |view, _, _| {
            view.drawn.replace(Vec::new()).unwrap_or_default()
        });
        drawn.unwrap_or_default()
    }

    async fn typing(&mut self, samples: usize, frames: &mut FrameTimingCollector) -> Value {
        let refresh = self
            .window
            .update(&mut self.cx, |_, window, cx| window.refresh_interval(cx));
        let refresh_hz = refresh.ok().flatten().map(|r| round(1.0 / r.as_secs_f64()));
        if !self.has_display {
            return json!({
                "samples": 0,
                "not_tested": "macOS asked for no frames, because the display is asleep or the \
                               window is hidden",
            });
        }
        self.clicks_sent = self.clicks_heard();
        let clicked = self.click_at(self.original.len() / 2, 1, 0).await;
        if clicked.is_err() {
            return json!({
                "samples": 0,
                "not_tested": "the click in the middle of the draft never arrived",
            });
        }
        // Ends at a space, so that typing makes words.
        self.view.press(native::RIGHT, OPTION);
        self.view.type_text(" ");
        self.wait(500).await;
        self.drawn();
        frames.collect_unseen();

        let sentence = "the lamp was on and the desk was clear so there was nothing left to do ";
        let mut keys = Vec::new();
        let mut events = Vec::new();
        let start = Instant::now();
        for (i, character) in sentence.chars().cycle().take(samples).enumerate() {
            let due = start + KEY_INTERVAL * i as u32;
            let wait = due.saturating_duration_since(Instant::now());
            self.cx.background_executor().timer(wait).await;
            let received = self.view.type_character(character);
            let returned = Instant::now();
            let revision = self
                .window
                .update(&mut self.cx, |view, _, _| view.editor.borrow().revision());
            keys.push((revision.unwrap_or(0), received, returned));
            events.extend(frames.collect_unseen());
        }
        self.wait(200).await;
        events.extend(frames.collect_unseen());
        let drawn = self.drawn();

        let mut latencies = Vec::new();
        let mut work = Vec::new();
        for (revision, received, returned) in keys {
            let shown = drawn.iter().find(|(shown, _)| *shown >= revision);
            let Some(frame) = shown.and_then(|(_, at)| frame_at(&events, *at)) else {
                continue;
            };
            latencies.push(ms(frame.present.1 - received));
            // Time spent on the key event until the frame was presented, leaving out the parts
            // where that frame was drawn during it, and then the frame's own time.
            let returned = returned.min(frame.present.1);
            let nested = |(from, to): (Instant, Instant)| {
                let (from, to) = (from.max(received), to.min(returned));
                to.saturating_duration_since(from)
            };
            let handling = returned - received - nested(frame.draw) - nested(frame.present);
            let drawing = frame.draw.1 - frame.draw.0;
            let presenting = frame.present.1 - frame.present.0;
            work.push(ms(handling + drawing + presenting));
        }
        latencies.sort_by(f64::total_cmp);
        work.sort_by(f64::total_cmp);
        let percentile = |sorted: &[f64], part: f64| {
            let i = (sorted.len() as f64 * part).ceil() as usize;
            sorted.get(i.saturating_sub(1)).copied().map(round)
        };
        let interrupted = self.interruption();
        let mut report = json!({
            "samples": latencies.len(),
            "p50_ms": percentile(&latencies, 0.5),
            "p95_ms": percentile(&latencies, 0.95),
            "max_ms": percentile(&latencies, 1.0),
            "work_p95_ms": percentile(&work, 0.95),
            "refresh_hz": refresh_hz,
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "window_was_active": self.view.is_key(),
            "screen_reader_active": self.window
                .update(&mut self.cx, |_, window, _| window.is_a11y_active()).unwrap_or(false),
        });
        if let Some(input) = interrupted {
            report["not_tested"] = json!(format!(
                "someone used the Mac while this ran ({input}), so don't trust the times"
            ));
        }
        report
    }
}

/// When a frame was drawn and presented.
struct Frame {
    draw: (Instant, Instant),
    present: (Instant, Instant),
}

/// The frame that was being drawn at `at`.
fn frame_at(events: &[FrameEvent], at: Instant) -> Option<Frame> {
    let draw = events.iter().find_map(|event| match event {
        FrameEvent::Draw(d) if d.draw_start <= at && at <= d.draw_end => {
            Some((d.draw_start, d.draw_end))
        }
        _ => None,
    })?;
    let present = events.iter().find_map(|event| match event {
        FrameEvent::Present(p) if p.present_start >= draw.1 => {
            Some((p.present_start, p.present_end))
        }
        _ => None,
    })?;
    Some(Frame { draw, present })
}

fn present_after(events: &[FrameEvent], at: Instant) -> Option<Instant> {
    frame_at(events, at).map(|frame| frame.present.1)
}
