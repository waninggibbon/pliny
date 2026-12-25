use std::{
    process,
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail, ensure};
use gpui::{
    AppContext as _, AsyncApp, Bounds, Focusable as _, WindowBounds, WindowHandle, WindowOptions,
    profiler::{FrameEvent, FrameTimingCollector, set_trace_enabled},
    px, size,
};
use pliny_doc::{Command, Document, Outcome, Position, Selection, View, ViewMode, Viewpoint};
use pliny_editor::{Editor, LayoutKind, Tokens};

use crate::{native, sample};

const KEYS: usize = 120;
const TYPED: &str = "the lamp was on and the desk was clear so there was nothing left to do ";

struct Draft {
    name: &'static str,
    words: usize,
    sections: usize,
    /// How soon 95% of typed letters have to appear.
    limit: Duration,
}

const DRAFTS: [Draft; 3] = [
    Draft {
        name: "short",
        words: 10_000,
        sections: 1,
        limit: Duration::from_millis(8),
    },
    Draft {
        name: "long",
        words: 150_000,
        sections: 1,
        limit: Duration::from_millis(16),
    },
    Draft {
        name: "sections",
        words: 150_000,
        sections: 40,
        limit: Duration::from_millis(16),
    },
];

pub fn run() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let layouts = choose(
        LayoutKind::ALL.map(|layout| match layout {
            LayoutKind::Own => ("own", layout),
            LayoutKind::EditorHost => ("editor-host", layout),
        }),
        &arguments,
    );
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

    gpui_platform::application().run(move |cx| {
        let activity = native::stay_awake();
        cx.spawn(async move |cx| {
            let mut problems = 0;
            let mut report = |name: String, result: anyhow::Result<String>| match result {
                Ok(result) => println!("ok      {name}: {result}"),
                Err(problem) => {
                    problems += 1;
                    println!("FAILED  {name}: {problem:#}");
                }
            };
            for (_, layout) in &layouts {
                for (_, mode) in &modes {
                    for (_, part) in &parts {
                        let name = format!("{layout:?}, {mode:?}");
                        match part {
                            Part::Input => {
                                let result = input_methods(*layout, *mode, cx).await;
                                report(format!("{name}, input methods"), result);
                                let result = screen_reader(*layout, *mode, cx).await;
                                report(format!("{name}, screen reader"), result);
                            }
                            Part::Typing => {
                                for (_, draft) in &drafts {
                                    let result = typing(*layout, *mode, draft, cx).await;
                                    report(format!("{name}, typing, {}", draft.name), result);
                                }
                            }
                        }
                    }
                }
            }
            drop(activity);
            // Quitting through AppKit would always end with success.
            process::exit(i32::from(problems > 0));
        })
        .detach();
    });
    Ok(())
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
        layout: LayoutKind,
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
                    let tokens = Tokens::light();
                    let mut editor = Editor::new(document, mode, layout, tokens, pictures, cx);
                    editor.select(selection, cx);
                    editor
                });
                window.focus(&editor.focus_handle(cx), cx);
                editor
            }))
        })?;
        let window = opening.await?;
        let view = window.update(cx, |_, window, _| native::View::new(window))??;
        let mut opened = Self {
            window,
            view,
            frames,
            is_shown: true,
            cx: cx.clone(),
        };
        opened.is_shown = opened.frame_after(start).await.is_ok();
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

    /// The first frame that was drawn after `time`.
    async fn frame_after(&mut self, time: Instant) -> anyhow::Result<Frame> {
        const STEP: u64 = 4;
        if !self.is_shown {
            return self.draw();
        }
        let mut drawn = None;
        for _ in 0..2000 / STEP {
            for event in self.frames.collect_unseen() {
                match (event, drawn) {
                    (FrameEvent::Draw(draw), None) if draw.draw_start >= time => {
                        drawn = Some((draw.draw_start, draw.draw_end));
                    }
                    (FrameEvent::Present(present), Some(draw)) => {
                        return Ok(Frame {
                            draw,
                            present: Some((present.present_start, present.present_end)),
                        });
                    }
                    _ => {}
                }
            }
            self.wait(STEP).await;
        }
        bail!("nothing appeared for two seconds")
    }

    fn text(&mut self) -> anyhow::Result<String> {
        let text = self.window.update(&mut self.cx, |editor, _, _| {
            let section = editor.viewpoint().selection().head.section;
            editor.document().section_text(section)
        })?;
        text.context("the section is gone")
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

async fn typing(
    layout: LayoutKind,
    mode: ViewMode,
    draft: &Draft,
    cx: &mut AsyncApp,
) -> anyhow::Result<String> {
    let text = invented(draft.words / draft.sections);
    let document = || Document::new((0..draft.sections).map(|_| text.as_str()));
    let middle = text.len() / 2;
    let offset = text.get(middle..).and_then(|rest| rest.find("kettle"));
    let start = Position {
        section: draft.sections / 2,
        offset: middle + offset.context("the draft has no kettle")?,
    };
    let viewpoint = Viewpoint::new(Selection::cursor(start), mode);
    let mut test = TestWindow::open(layout, document(), &viewpoint, cx).await?;

    let mut appeared = Vec::new();
    let mut worked = Vec::new();
    let mut drew = Vec::new();
    let mut typed = String::new();
    for (index, character) in TYPED.chars().cycle().take(KEYS).enumerate() {
        let sent = test.view.press(character);
        let handled = Instant::now();
        let Frame { draw, present } = test.frame_after(sent).await?;
        test.view.release(character);
        let handling = handled.min(draw.0) - sent;
        let mut work = handling + (draw.1 - draw.0);
        if let Some((start, end)) = present {
            appeared.push(end - sent);
            work += end - start;
        }
        worked.push(work);
        drew.push(draw.1 - draw.0);
        typed.push(character);
        cx.background_executor().timer(pause(index)).await;
    }
    ensure!(
        test.text()? == inserted(&text, start.offset, &typed)?,
        "the draft doesn't have what was typed. Did someone use the window?"
    );
    let is_shown = test.is_shown;
    drop(test);

    let in_document = time_document(document(), viewpoint, cx).await?;
    let work = format!(
        "Handling and drawing took {}, and drawing alone {}. pliny-doc alone takes {}",
        shown(percentile(&mut worked, 95)),
        shown(percentile(&mut drew, 95)),
        shown(in_document)
    );
    ensure!(
        is_shown,
        "macOS isn't showing the window, so how soon letters appear wasn't tested. {work}"
    );
    let late = percentile(&mut appeared, 95);
    let result = format!(
        "half appeared within {} and 95% within {}. {work}",
        shown(percentile(&mut appeared, 50)),
        shown(late),
    );
    ensure!(late <= draft.limit, "over {}: {result}", shown(draft.limit));
    Ok(result)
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

async fn open_sample(
    layout: LayoutKind,
    mode: ViewMode,
    cx: &mut AsyncApp,
) -> anyhow::Result<(TestWindow, usize)> {
    let words = "Nobody minded";
    let offset = sample::DRAFT.find(words).context("the sample changed")? + words.len();
    let cursor = Selection::cursor(Position { section: 0, offset });
    let document = Document::new([sample::DRAFT]);
    let mut test = TestWindow::open(layout, document, &Viewpoint::new(cursor, mode), cx).await?;
    test.window.update(&mut test.cx, |editor, _, cx| {
        editor.set_passages(sample::passages(), cx);
    })?;
    Ok((test, offset))
}

/// Makes the calls that a Japanese input method and the press-and-hold menu for accents make.
async fn input_methods(
    layout: LayoutKind,
    mode: ViewMode,
    cx: &mut AsyncApp,
) -> anyhow::Result<String> {
    let (mut test, offset) = open_sample(layout, mode, cx).await?;
    let cursor = test.view.selected_range().start;

    test.view.set_marked_text("あめ", 2..2);
    ensure!(test.text()? == sample::DRAFT, "unfinished text got saved");
    let marked = test.view.marked_range();
    ensure!(marked == Some(cursor..cursor + 2), "it marked {marked:?}");

    let changed = Instant::now();
    test.view.set_marked_text("あめのおと", 5..5);
    test.frame_after(changed).await?;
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
    Ok(format!(
        "unfinished text, choosing, undoing, giving up and accents work. The keyboard was {}",
        source.as_deref().unwrap_or("unknown")
    ))
}

/// Asks for the text as VoiceOver would.
async fn screen_reader(
    layout: LayoutKind,
    mode: ViewMode,
    cx: &mut AsyncApp,
) -> anyhow::Result<String> {
    let (mut test, _) = open_sample(layout, mode, cx).await?;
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
    test.frame_after(sent).await?;
    test.view.release('s');
    ensure!(
        text.text().contains("Nobody mindeds"),
        "a typed letter didn't arrive"
    );
    Ok("the text, the cursor, its row and the place of a letter are right".into())
}
