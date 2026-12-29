use std::{
    process,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, ensure};
use gpui::{
    AppContext as _, AsyncApp, Bounds, Focusable as _, WindowBounds, WindowHandle, WindowOptions,
    profiler::{FrameEvent, FrameTimingCollector, set_trace_enabled},
    px, size,
};
use pliny_doc::{
    Command, Document, Outcome, Position, Search, Selection, View, ViewMode, Viewpoint,
};
use pliny_editor::{Editor, Passage, PassageLook, Tokens};
use pliny_theme::{Reading, Shade, Theme};

use crate::{native, sample};

const KEYS: usize = 120;
const TYPED: &str = "the lamp was on and the desk was clear so there was nothing left to do ";

/// What is around the cursor in the draft called `mixed`.
const MIXED: &str = "\
| Drawer | Holds | Count |
|:-------|:-----:|------:|
| top | hinges | 12 |
| bottom | the **good** screws | 140 |

```
top     12
bottom  140
```

She set the kettle down beside the drawing.

![A lamp on a bench](lamp.png)

";

struct Draft {
    name: &'static str,
    words: usize,
    sections: usize,
    middle: &'static str,
    /// How soon 95% of typed letters have to appear.
    limit: Duration,
    /// What the find bar looks for while the letters are typed. Its matches show, and are found
    /// again away from the window's thread after each letter, as in the app.
    search: Option<&'static str>,
}

const DRAFTS: [Draft; 5] = [
    Draft {
        name: "short",
        words: 10_000,
        sections: 1,
        middle: "",
        limit: Duration::from_millis(8),
        search: None,
    },
    Draft {
        name: "mixed",
        words: 10_000,
        sections: 1,
        middle: MIXED,
        limit: Duration::from_millis(8),
        search: None,
    },
    Draft {
        name: "find",
        words: 10_000,
        sections: 1,
        middle: "",
        limit: Duration::from_millis(8),
        search: Some("the"),
    },
    Draft {
        name: "long",
        words: 150_000,
        sections: 1,
        middle: "",
        limit: Duration::from_millis(16),
        search: None,
    },
    Draft {
        name: "sections",
        words: 150_000,
        sections: 40,
        middle: "",
        limit: Duration::from_millis(16),
        search: None,
    },
];

pub fn run() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let modes = choose(
        [("hidden", ViewMode::Hidden), ("faded", ViewMode::Faded)],
        &arguments,
    );
    let parts = choose(
        [("input", Part::Input), ("typing", Part::Typing)],
        &arguments,
    );
    let drafts = choose(DRAFTS.map(|draft| (draft.name, draft)), &arguments);
    set_trace_enabled(true);
    sample::register_fonts()?;

    gpui_platform::application().run(move |cx| {
        let activity = native::stay_awake();
        cx.spawn(async move |cx| {
            describe_run();
            let (mut passed, mut failed, mut not_tested) = (0, 0, 0);
            let mut report = |name: String, result: anyhow::Result<Finding>| match result {
                Ok(Finding::Passed(result)) => {
                    passed += 1;
                    println!("ok          {name}: {result}");
                }
                Ok(Finding::NotTested(result)) => {
                    not_tested += 1;
                    println!("NOT TESTED  {name}: {result}");
                }
                Ok(Finding::Failed(result)) => {
                    failed += 1;
                    println!("FAILED      {name}: {result}");
                }
                Err(problem) => {
                    failed += 1;
                    println!("FAILED      {name}: {problem:#}");
                }
            };
            for (_, mode) in &modes {
                for (_, part) in &parts {
                    let name = format!("{mode:?}");
                    match part {
                        Part::Input => {
                            let result = input_methods(*mode, cx).await;
                            report(format!("{name}, input methods"), result);
                            let result = screen_reader(*mode, cx).await;
                            report(format!("{name}, screen reader"), result);
                        }
                        Part::Typing => {
                            for (_, draft) in &drafts {
                                let result = typing(*mode, draft, cx).await;
                                report(format!("{name}, typing, {}", draft.name), result);
                            }
                        }
                    }
                }
            }
            drop(activity);
            println!("\n{passed} passed, {failed} failed and {not_tested} not tested.");
            if not_tested > 0 {
                println!("Unlock the screen, leave the windows uncovered and run it again.");
            }
            // Quitting through AppKit would always end with success.
            process::exit(i32::from(failed + not_tested > 0));
        })
        .detach();
    });
    Ok(())
}

enum Finding {
    Passed(String),
    Failed(String),
    /// What stopped the check, and what it found anyway.
    NotTested(String),
}

fn describe_run() {
    if cfg!(debug_assertions) {
        println!("This isn't a release build, so the times mean nothing.");
    }
    let load = process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output();
    let load = match &load {
        Ok(load) => String::from_utf8_lossy(&load.stdout),
        Err(error) => format!("unknown ({error})").into(),
    };
    println!("Load averages over 1, 5 and 15 minutes: {}\n", load.trim());
}

#[derive(Clone, Copy)]
enum Part {
    Input,
    Typing,
}

/// The choices that the arguments name, or all of them if they name none.
fn choose<T, const COUNT: usize>(
    choices: [(&'static str, T); COUNT],
    arguments: &[String],
) -> Vec<(&'static str, T)> {
    let is_named = |name: &str| arguments.iter().any(|argument| argument == name);
    let names_any = choices.iter().any(|(name, _)| is_named(name));
    let chosen = choices.into_iter();
    chosen
        .filter(|(name, _)| !names_any || is_named(name))
        .collect()
}

/// A window with a draft in it, which closes when this is dropped.
struct TestWindow {
    window: WindowHandle<Editor>,
    view: native::View,
    frames: FrameTimingCollector,
    /// macOS shows no frames while the screen is locked or asleep, or another window covers this
    /// one. Then the test draws them itself, which leaves out only how soon they'd appear.
    is_shown: bool,
    cx: AsyncApp,
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let closed = self
            .window
            .update(&mut self.cx, |_, window, _| window.remove_window());
        if let Err(error) = closed {
            eprintln!("A window didn't close: {error:#}");
        }
    }
}

impl TestWindow {
    /// Opens a window and waits until it shows.
    async fn open(
        document: Document,
        viewpoint: &Viewpoint,
        cx: &mut AsyncApp,
    ) -> anyhow::Result<Self> {
        let frames = FrameTimingCollector::new();
        let start = Instant::now();
        let (mode, selection) = (viewpoint.mode(), viewpoint.selection());
        let opening = cx.update(|cx| {
            let pictures = sample::pictures(cx)?;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(760.), px(900.)),
                    cx,
                ))),
                focus: false,
                // By default GPUI draws less often in a window that isn't in front.
                inactive_frame_interval: None,
                ..WindowOptions::default()
            };
            anyhow::Ok(cx.open_window(options, move |window, cx| {
                let editor = cx.new(|cx| {
                    let tokens =
                        Tokens::new(Theme::default().colors(Shade::Light), Reading::default());
                    let mut editor = Editor::new(document, mode, tokens, pictures, cx);
                    editor.select(selection, cx);
                    editor
                });
                window.focus(&editor.focus_handle(cx), cx);
                editor
            }))
        })?;
        let window = opening.await?;
        let view = window.update(cx, |_, window, _| native::View::new(window))??;
        view.note_displays()?;
        let mut opened = Self {
            window,
            view,
            frames,
            is_shown: true,
            cx: cx.clone(),
        };
        opened.is_shown = opened.frame_after(start).await?.is_some();
        opened.settle().await?;
        Ok(opened)
    }

    async fn settle(&mut self) -> anyhow::Result<()> {
        self.wait(300).await;
        if !self.is_shown {
            self.draw()?;
        }
        Ok(())
    }

    fn draw(&mut self) -> anyhow::Result<Frame> {
        self.cx.update_window(self.window.into(), |_, window, cx| {
            let start = Instant::now();
            window.draw(cx).clear(cx);
            Frame {
                draw: (start, Instant::now()),
                present: None,
            }
        })
    }

    async fn wait(&self, milliseconds: u64) {
        let duration = Duration::from_millis(milliseconds);
        self.cx.background_executor().timer(duration).await;
    }

    /// The first frame that was drawn after `time`, or `None` if there is none for two seconds.
    async fn frame_after(&mut self, time: Instant) -> anyhow::Result<Option<Frame>> {
        const STEP: u64 = 4;
        if !self.is_shown {
            return self.draw().map(Some);
        }
        let mut drawn = None;
        for _ in 0..2000 / STEP {
            for event in self.frames.collect_unseen() {
                match (event, drawn) {
                    (FrameEvent::Draw(draw), None) if draw.draw_start >= time => {
                        drawn = Some((draw.draw_start, draw.draw_end));
                    }
                    (FrameEvent::Present(present), Some(draw)) => {
                        return Ok(Some(Frame {
                            draw,
                            present: Some((present.present_start, present.present_end)),
                        }));
                    }
                    _ => {}
                }
            }
            self.wait(STEP).await;
        }
        Ok(None)
    }

    fn text(&mut self) -> anyhow::Result<String> {
        let text = self.window.update(&mut self.cx, |editor, _, _| {
            let section = editor.viewpoint().selection().head.section;
            editor.document().section_text(section)
        })?;
        text.context("the section is gone")
    }

    fn move_cursor(&mut self, offset: usize) -> anyhow::Result<()> {
        let cursor = Selection::cursor(Position { section: 0, offset });
        self.window
            .update(&mut self.cx, |editor, _, cx| editor.select(cursor, cx))
    }

    /// Shows the matches of a search, grey, and the one at the cursor inverted.
    async fn find(&mut self, search: &Arc<Search>) -> anyhow::Result<()> {
        let (document, mode) = self.window.update(&mut self.cx, |editor, _, _| {
            (
                editor.document().without_history(),
                editor.viewpoint().mode(),
            )
        })?;
        let found = self.cx.background_spawn({
            let search = search.clone();
            async move { search.find_all(&document, mode) }
        });
        let found = found.await;
        self.window.update(&mut self.cx, |editor, _, cx| {
            let cursor = editor.viewpoint().selection().head;
            let current = found.iter().position(|found| found.start() >= cursor);
            let passages = found.into_iter().enumerate().map(|(index, found)| Passage {
                section: found.section,
                range: found.range,
                look: if Some(index) == current {
                    PassageLook::Inverted
                } else {
                    PassageLook::Grey
                },
            });
            editor.set_passages(passages.collect(), cx);
        })
    }

    fn run(&mut self, command: &Command) -> anyhow::Result<()> {
        self.window
            .update(&mut self.cx, |editor, _, cx| editor.run(command, cx))
    }
}

struct Frame {
    draw: (Instant, Instant),
    present: Option<(Instant, Instant)>,
}

async fn typing(mode: ViewMode, draft: &Draft, cx: &mut AsyncApp) -> anyhow::Result<Finding> {
    let half = invented(draft.words / draft.sections / 2);
    let text = [&half, draft.middle, &half].concat();
    let document = Document::new((0..draft.sections).map(|_| text.as_str()));
    let offset = text.get(half.len()..).and_then(|rest| rest.find("kettle"));
    let start = Position {
        section: draft.sections / 2,
        offset: half.len() + offset.context("the draft has no kettle")?,
    };
    let viewpoint = Viewpoint::new(&document, Selection::cursor(start), mode);
    let mut test = TestWindow::open(document.clone(), &viewpoint, cx).await?;
    let search = draft.search.map(|search| Arc::new(Search::new(search)));
    if let Some(search) = &search {
        test.find(search).await?;
    }

    let mut handed_over = Vec::new();
    let mut presented = Vec::new();
    let mut worked = Vec::new();
    let mut drew = Vec::new();
    let mut typed = String::new();
    for (index, character) in TYPED.chars().cycle().take(KEYS).enumerate() {
        let sent = test.view.press(character);
        let handled = Instant::now();
        let Some(Frame { draw, present }) = test.frame_after(sent).await? else {
            return Ok(Finding::NotTested(format!(
                "no frame was drawn for two seconds after letter {} of {KEYS}",
                index + 1
            )));
        };
        test.view.release(character);
        let handling = handled.min(draw.0) - sent;
        let mut work = handling + (draw.1 - draw.0);
        if let Some((start, end)) = present {
            handed_over.push(end - sent);
            work += end - start;
            presented.push((sent, (start, end)));
        }
        worked.push(work);
        drew.push(draw.1 - draw.0);
        typed.push(character);
        if let Some(search) = &search {
            test.find(search).await?;
        }
        cx.background_executor().timer(pause(index)).await;
    }
    ensure!(
        test.text()? == inserted(&text, start.offset, &typed)?,
        "the draft doesn't have what was typed. Did someone use the window?"
    );
    let refresh_rate = test.view.refresh_rate();
    // The last frames may not have been displayed yet.
    test.wait(500).await;
    drop(test);
    let on_screen = |&(sent, frame): &(Instant, (Instant, Instant))| {
        native::displayed(frame)?.checked_duration_since(sent)
    };
    let mut displayed: Vec<Duration> = presented.iter().filter_map(on_screen).collect();

    let in_document = time_document(document, viewpoint, cx).await?;
    let rate = refresh_rate.map_or("an unknown number of".into(), |rate| rate.to_string());
    let rest = format!(
        "The screen changes {rate} times a second. Handling and drawing took {}, and drawing \
        alone {}. pliny-doc alone takes {}",
        shown(percentile(&mut worked, 95)),
        shown(percentile(&mut drew, 95)),
        shown(in_document)
    );
    Ok(judge(&mut handed_over, &mut displayed, draft.limit, &rest))
}

/// Compares the times of the letters with a limit. A letter that macOS doesn't say was displayed
/// has no time in `displayed`, and may never have been on the screen, so that isn't a test.
fn judge(
    handed_over: &mut [Duration],
    displayed: &mut [Duration],
    limit: Duration,
    rest: &str,
) -> Finding {
    let late = percentile(handed_over, 95);
    let handed = if handed_over.len() < KEYS {
        format!("GPUI handed {} of them to macOS", handed_over.len())
    } else {
        format!(
            "GPUI handed 95% of them to macOS within {} and half within {}, and the limit is {}",
            shown(late),
            shown(percentile(handed_over, 50)),
            shown(limit)
        )
    };
    let count = displayed.len();
    if count < KEYS || handed_over.len() < KEYS {
        return Finding::NotTested(format!(
            "macOS confirmed that {count} of {KEYS} letters were on the screen. {handed}. {rest}"
        ));
    }
    let result = format!(
        "all {KEYS} letters were on the screen, 95% within {} and half within {}. {handed}. {rest}",
        shown(percentile(displayed, 95)),
        shown(percentile(displayed, 50))
    );
    if late > limit {
        Finding::Failed(result)
    } else {
        Finding::Passed(result)
    }
}

fn inserted(text: &str, offset: usize, new: &str) -> anyhow::Result<String> {
    let parts = text.split_at_checked(offset);
    let (before, after) = parts.context("the offset is inside a character")?;
    Ok([before, new, after].concat())
}

/// How long to wait after a key. It varies, so that the keys don't fall into step with the
/// screen.
fn pause(key: usize) -> Duration {
    Duration::from_millis(30 + key as u64 * 7 % 17)
}

/// How long `pliny-doc` takes for 95% of the same keys, with no window.
///
/// It pauses between keys too, because a processor that was idle is slower at first.
async fn time_document(
    mut document: Document,
    mut viewpoint: Viewpoint,
    cx: &AsyncApp,
) -> anyhow::Result<Duration> {
    let mut times = Vec::new();
    for (index, character) in TYPED.chars().cycle().take(KEYS).enumerate() {
        cx.background_executor().timer(pause(index)).await;
        let command = Command::Type(character.into());
        let start = Instant::now();
        let outcome = command.run(&mut document, &mut viewpoint)?;
        ensure!(outcome == Outcome::Done, "a key didn't change the draft");
        let section = viewpoint.selection().head.section;
        std::hint::black_box(View::new(&document, section, viewpoint.mode()));
        times.push(start.elapsed());
    }
    Ok(percentile(&mut times, 95))
}

/// The time that `percent` of the times are within.
fn percentile(times: &mut [Duration], percent: usize) -> Duration {
    times.sort();
    let count = (times.len() * percent).div_ceil(100);
    let time = times.get(count.saturating_sub(1));
    time.copied().unwrap_or_default()
}

fn shown(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.)
}

/// A draft of at least this many words, with headings, lists, emphasis and links.
fn invented(words: usize) -> String {
    const SENTENCES: [&str; 5] = [
        "The kettle clicked off before anyone in the workshop looked up from the bench.",
        "She had *meant* to label the drawers, but the **brass hinges** went in with the screws.",
        "Rain moved along the gutter and the radio lost its station for a minute or two.",
        "Nobody asked where the [spare lamp](https://example.com/lamp) had gone.",
        "He wrote the measurement on his wrist, then washed his hands and had to take it again.",
    ];
    let mut draft = String::new();
    let mut count = 0;
    for paragraph in 0.. {
        if count >= words {
            break;
        }
        if paragraph % 12 == 0 {
            draft += "## Another afternoon\n\n";
        }
        let sentences = SENTENCES.iter().cycle().skip(paragraph % 5).take(5);
        let text = sentences.copied().collect::<Vec<_>>().join(" ");
        count += text.split(' ').count();
        draft += &text;
        draft += "\n\n";
        if paragraph % 9 == 8 {
            draft += "- oil the runners\n- find the short screwdriver\n  - ask next door\n\n";
        }
    }
    draft
}

async fn open_sample(mode: ViewMode, cx: &mut AsyncApp) -> anyhow::Result<(TestWindow, usize)> {
    let words = "Nobody minded";
    let offset = sample::DRAFT.find(words).context("the sample changed")? + words.len();
    let cursor = Selection::cursor(Position { section: 0, offset });
    let document = Document::new([sample::DRAFT]);
    let viewpoint = Viewpoint::new(&document, cursor, mode);
    let mut test = TestWindow::open(document, &viewpoint, cx).await?;
    test.window.update(&mut test.cx, |editor, _, cx| {
        editor.set_passages(sample::passages(), cx);
    })?;
    Ok((test, offset))
}

/// Makes the calls that a Japanese input method and the press-and-hold menu for accents make.
async fn input_methods(mode: ViewMode, cx: &mut AsyncApp) -> anyhow::Result<Finding> {
    let (mut test, offset) = open_sample(mode, cx).await?;
    let cursor = test.view.selected_range().start;

    test.view.set_marked_text("あめ", 2..2);
    ensure!(test.text()? == sample::DRAFT, "unfinished text got saved");
    let marked = test.view.marked_range();
    ensure!(marked == Some(cursor..cursor + 2), "it marked {marked:?}");

    let changed = Instant::now();
    test.view.set_marked_text("あめのおと", 5..5);
    let frame = test.frame_after(changed).await?;
    frame.context("no frame was drawn for two seconds")?;
    let start = test.view.first_rect(cursor..cursor);
    let end = test.view.first_rect(cursor + 5..cursor + 5);
    ensure!(
        end.top > start.top || end.left > start.left + 50.,
        "the list of choices would be at {start:?} and then {end:?}"
    );

    test.view.set_marked_text("雨の音", 0..1);
    test.view.insert_text("雨の音", None);
    let expected = inserted(sample::DRAFT, offset, "雨の音")?;
    ensure!(test.text()? == expected, "the finished text isn't there");
    let marked = test.view.marked_range();
    ensure!(marked.is_none(), "it still marks {marked:?}");
    test.run(&Command::Undo)?;
    ensure!(test.text()? == sample::DRAFT, "undo didn't take it out");

    test.view.set_marked_text("か", 1..1);
    test.view.set_marked_text("", 0..0);
    ensure!(test.text()? == sample::DRAFT, "giving up changed the draft");
    let marked = test.view.marked_range();
    ensure!(marked.is_none(), "after giving up it marks {marked:?}");

    let cursor = test.view.selected_range().start;
    test.view.insert_text("ď", Some(cursor - 1..cursor));
    let expected = sample::DRAFT.replace("Nobody minded", "Nobody mindeď");
    ensure!(
        test.text()? == expected,
        "the accent didn't go on its letter"
    );

    let source = test.view.input_source();
    Ok(Finding::Passed(format!(
        "unfinished text, choosing, undoing, giving up and accents work. The keyboard was {}",
        source.as_deref().unwrap_or("unknown")
    )))
}

/// Asks for the text as VoiceOver would.
async fn screen_reader(mode: ViewMode, cx: &mut AsyncApp) -> anyhow::Result<Finding> {
    let (mut test, _) = open_sample(mode, cx).await?;
    test.view.accessible_text();
    test.settle().await?;
    let text = test.view.accessible_text();
    let text = text.context("there is no text area")?;

    let whole = text.text();
    let before = whole.split("Nobody minded").next().unwrap_or_default();
    let cursor = format!("{before}Nobody minded").encode_utf16().count();
    ensure!(
        text.selected_range() == (cursor..cursor),
        "the cursor is at {:?} and not {cursor}",
        text.selected_range()
    );
    let row = text.row(cursor);
    ensure!(
        text.string(row.clone()).contains("Nobody minded"),
        "the cursor's row is {:?}",
        text.string(row)
    );
    let at = text.place(cursor - 1..cursor, &test.view);
    let shown = test.view.first_rect(test.view.selected_range());
    ensure!(
        at.left < shown.left && at.top < shown.bottom && at.bottom > shown.top,
        "the letter before the cursor is at {at:?} and the cursor at {shown:?}"
    );

    let sent = test.view.press('s');
    let frame = test.frame_after(sent).await?;
    frame.context("no frame was drawn for two seconds")?;
    test.view.release('s');
    ensure!(
        text.text().contains("Nobody mindeds"),
        "a typed letter didn't arrive"
    );

    test.run(&Command::Undo)?;
    let line = "The workshop at ";
    let end = sample::DRAFT.find('\n').context("the sample changed")?;
    test.move_cursor(end)?;
    test.settle().await?;
    let whole = text.text();
    let cursor = text.selected_range().start;
    let row = text.string(text.row(cursor));
    let before: Vec<u16> = whole.encode_utf16().take(cursor).collect();
    ensure!(
        row.contains(line) && String::from_utf16_lossy(&before).ends_with(row.trim_end()),
        "at the end of the first line, the cursor is after {cursor} characters, in the row {row:?}"
    );

    test.run(&Command::NewLine)?;
    test.settle().await?;
    let cursor = text.selected_range().start;
    let row = text.string(text.row(cursor));
    let before: Vec<u16> = text.text().encode_utf16().take(cursor).collect();
    ensure!(
        row.trim().is_empty() && String::from_utf16_lossy(&before).ends_with('\n'),
        "on an empty line, the cursor is after {cursor} characters, in the row {row:?}"
    );
    Ok(Finding::Passed(
        "the text, the cursor, its row and the place of a letter are right, also at a line's end \
        and on an empty line"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_millis(8);

    /// `slow` of the letters take longer than the limit.
    fn judged(slow: usize, handed_over: usize, displayed: usize) -> Finding {
        let time = |key| LIMIT + Duration::from_millis(u64::from(key < slow));
        let mut handed_over: Vec<Duration> = (0..handed_over).map(time).collect();
        let mut displayed = vec![Duration::from_millis(20); displayed];
        judge(&mut handed_over, &mut displayed, LIMIT, "")
    }

    #[test]
    fn a_letter_that_was_not_displayed_means_not_tested() {
        for slow in [0, KEYS] {
            for displayed in [0, 1, KEYS - 1] {
                let Finding::NotTested(result) = judged(slow, KEYS, displayed) else {
                    panic!("{displayed} letters were enough");
                };
                assert!(result.contains(&format!("{displayed} of {KEYS} letters")));
            }
        }
        assert!(matches!(judged(0, 0, 0), Finding::NotTested(_)));
    }

    #[test]
    fn one_letter_in_twenty_may_be_late() {
        assert!(matches!(judged(0, KEYS, KEYS), Finding::Passed(_)));
        assert!(matches!(judged(KEYS / 20, KEYS, KEYS), Finding::Passed(_)));
        assert!(matches!(
            judged(KEYS / 20 + 1, KEYS, KEYS),
            Finding::Failed(_)
        ));
    }
}
