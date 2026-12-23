//! The native half of `--self-test`. `src/selftest.ts` decides what to check. This feeds it real
//! input, reads the disk, and takes the timings.
//!
//! Input is made of `NSEvent`s posted to our own event queue, so it takes the same route as a real
//! keyboard and mouse: NSApplication, tao, WKWebView, the text input system, the web process, then
//! CodeMirror. That needs no accessibility permission. Input methods are played by calling
//! `NSTextInputClient` on the web view, which is the interface they use.

use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, ProtocolObject, Sel};
use objc2::{
    AnyThread, ClassType, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSBitmapImageFileType, NSBitmapImageRep, NSEvent, NSEventMask,
    NSEventModifierFlags, NSEventType, NSImage, NSPasteboard, NSPasteboardNameGeneral, NSScreen,
};
use objc2_foundation::{
    NSDictionary, NSError, NSNotFound, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRect,
    NSString, ns_string,
};
use objc2_quartz_core::CATransaction;
use objc2_web_kit::{WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView};
use serde::{Deserialize, Serialize};
use tauri::webview::PlatformWebview;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::session::{DocumentView, Session};
use crate::{Editor, mac};

/// A hung test must not leave a window open for ever.
const TIME_LIMIT: Duration = Duration::from_secs(120);

type Reply<T> = Result<T, String>;

pub struct SelfTest {
    folder: PathBuf,
    /// The copied draft, and what it and its comments file held at the start.
    draft: PathBuf,
    original: Vec<u8>,
    original_comments: Option<Vec<u8>>,
    /// The file that's open now.
    path: Mutex<PathBuf>,
}

/// Copies the draft and its comments to a temporary folder and returns the copy's path.
pub fn prepare(app: &AppHandle, path: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let folder = tempfile::Builder::new()
        .prefix("pliny-self-test-")
        .tempdir()?
        .keep();
    let name = path.file_name().ok_or("that isn't a file")?;
    let copy = folder.join(name);
    std::fs::copy(path, &copy)?;
    let comments = Path::new(".pliny").join(format!("{}.comments.json", name.to_string_lossy()));
    let saved_comments = path.with_file_name("").join(&comments);
    if saved_comments.exists() {
        std::fs::create_dir(folder.join(".pliny"))?;
        std::fs::copy(saved_comments, folder.join(comments))?;
    }
    app.add_capability(include_str!("../capabilities/selftest.json"))?;
    app.manage(SelfTest {
        folder: folder.clone(),
        draft: copy.clone(),
        original: std::fs::read(&copy)?,
        original_comments: std::fs::read(comments_path(&copy)).ok(),
        path: Mutex::new(copy.clone()),
    });
    use_private_pasteboard();
    use_synthetic_buttons();
    std::thread::spawn(move || {
        std::thread::sleep(TIME_LIMIT);
        eprintln!("pliny: the self-test didn't finish in {TIME_LIMIT:?}");
        let _ = std::fs::remove_dir_all(folder);
        std::process::exit(1);
    });
    Ok(copy)
}

fn comments_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(".pliny")
        .join(format!("{name}.comments.json"))
}

#[derive(Serialize)]
pub struct Start {
    /// Where to write pictures of the window, if asked.
    snapshots: bool,
    /// Skip the slow typing measurement.
    quick: bool,
}

#[tauri::command]
pub fn selftest_start() -> Start {
    Start {
        snapshots: std::env::var_os("PLINY_SNAPSHOTS").is_some(),
        quick: std::env::var_os("PLINY_QUICK").is_some(),
    }
}

/// Shows on stderr how far the test has got.
#[tauri::command]
pub fn selftest_progress(message: &str) {
    eprintln!("self-test: {message}");
}

unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(source: i32, kind: u32) -> f64;
}

/// Brings the window to the front if nobody has touched this Mac for a few seconds. It doesn't take
/// the keyboard from someone who is using it.
#[tauri::command(async)]
pub fn selftest_front(window: WebviewWindow) -> Reply<bool> {
    const HARDWARE: i32 = 1;
    const ANY_INPUT: u32 = u32::MAX;
    // SAFETY: a plain query that needs no permission.
    let idle = unsafe { CGEventSourceSecondsSinceLastEventType(HARDWARE, ANY_INPUT) };
    if idle < 5.0 {
        return Ok(false);
    }
    on_web_view(&window, |view, send| {
        #[expect(
            deprecated,
            reason = "its replacement can be refused, and a test needs the keys"
        )]
        NSApplication::sharedApplication(view.mtm()).activateIgnoringOtherApps(true);
        if let Some(window) = view.window() {
            window.makeKeyAndOrderFront(None);
        }
        let _ = send.send(true);
    })
}

// ---- Input ----

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    Key {
        code: u16,
        characters: String,
        plain: String,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    /// One key press for each character.
    Text {
        text: String,
    },
    /// Page coordinates, in CSS pixels.
    Mouse {
        kind: MouseKind,
        x: f64,
        y: f64,
        clicks: isize,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    Wheel {
        lines: i32,
    },
    /// What an input method sends while text is still being composed.
    Marked {
        text: String,
        caret: usize,
        replace: Option<(usize, usize)>,
    },
    /// What an input method, dictation or the accent menu sends to commit text.
    Insert {
        text: String,
        replace: Option<(usize, usize)>,
    },
    /// Picks a menu item, as a click would. No keyboard shortcut is involved.
    Menu {
        title: String,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Shift,
    Option,
    Command,
    Control,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseKind {
    Down,
    Drag,
    Up,
}

fn flags(modifiers: &[Modifier]) -> NSEventModifierFlags {
    modifiers
        .iter()
        .fold(NSEventModifierFlags::empty(), |flags, modifier| {
            flags
                | match modifier {
                    Modifier::Shift => NSEventModifierFlags::Shift,
                    Modifier::Option => NSEventModifierFlags::Option,
                    Modifier::Command => NSEventModifierFlags::Command,
                    Modifier::Control => NSEventModifierFlags::Control,
                }
        })
}

fn ns_range(range: Option<(usize, usize)>) -> NSRange {
    match range {
        Some((from, to)) => NSRange::new(from, to - from),
        None => NSRange::new(NSNotFound as usize, 0),
    }
}

/// Runs `f` with the web view on the main thread and waits for the result.
fn on_web_view<T: Send + 'static>(
    window: &WebviewWindow,
    f: impl FnOnce(&WKWebView, SyncSender<T>) + Send + 'static,
) -> Reply<T> {
    let (send, receive) = sync_channel(1);
    window
        .with_webview(move |webview| f(&mac::web_view(&webview), send))
        .map_err(|e| e.to_string())?;
    receive_soon(&receive)
}

fn receive_soon<T>(receive: &Receiver<T>) -> Reply<T> {
    receive
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "WebKit didn't answer within 5 seconds".to_owned())
}

#[tauri::command(async)]
pub fn selftest_input(window: WebviewWindow, inputs: Vec<Input>) -> Reply<()> {
    on_web_view(&window, move |view, send| {
        for input in &inputs {
            perform(view, input);
        }
        let _ = send.send(());
    })
}

fn perform(view: &WKWebView, input: &Input) {
    let mtm = view.mtm();
    let app = NSApplication::sharedApplication(mtm);
    let window = view.window().expect("the web view has no window");
    let number = window.windowNumber();
    let title_bar = view.safeAreaInsets().top;
    let to_window = |x, y: f64| view.convertPoint_toView(NSPoint::new(x, y + title_bar), None);
    let now = seconds_since_boot();
    match input {
        Input::Key {
            code,
            characters,
            plain,
            modifiers,
        } => {
            for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
                let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                    kind, NSPoint::ZERO, flags(modifiers), now, number, None,
                    &NSString::from_str(characters), &NSString::from_str(plain), false, *code,
                );
                app.postEvent_atStart(&event.expect("bad key event"), false);
            }
        }
        Input::Text { text } => {
            for letter in text.chars() {
                perform(view, &letter_key(letter));
            }
        }
        Input::Mouse {
            kind,
            x,
            y,
            clicks,
            modifiers,
        } => {
            let kind = match kind {
                MouseKind::Down => NSEventType::LeftMouseDown,
                MouseKind::Drag => NSEventType::LeftMouseDragged,
                MouseKind::Up => NSEventType::LeftMouseUp,
            };
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind, to_window(*x, *y), flags(modifiers), now, number, None, 0, *clicks, 1.0,
            );
            app.postEvent_atStart(&event.expect("bad mouse event"), false);
        }
        Input::Wheel { lines } => scroll_wheel(view, *lines),
        Input::Marked {
            text,
            caret,
            replace,
        } => {
            let text = NSString::from_str(text);
            let selected = NSRange::new(*caret, 0);
            // SAFETY: WKWebView implements NSTextInputClient with these types.
            unsafe {
                let _: () = msg_send![view, setMarkedText: &*text, selectedRange: selected, replacementRange: ns_range(*replace)];
            }
        }
        Input::Insert { text, replace } => {
            let text = NSString::from_str(text);
            // SAFETY: as above.
            unsafe {
                let _: () =
                    msg_send![view, insertText: &*text, replacementRange: ns_range(*replace)];
            }
        }
        Input::Menu { title } => {
            let title = NSString::from_str(title);
            let menus = app.mainMenu().map(|m| m.itemArray());
            for menu in menus.iter().flatten().filter_map(|item| item.submenu()) {
                let index = menu.indexOfItemWithTitle(&title);
                if index >= 0 {
                    menu.performActionForItemAtIndex(index);
                    return;
                }
            }
            eprintln!("pliny: no menu item called {title}");
        }
    }
}

static PRESSED_BUTTONS: AtomicUsize = AtomicUsize::new(0);

/// Makes AppKit report the buttons that our own mouse events hold down. WebKit asks for the state
/// of the real mouse, so without this a synthetic drag looks like a move with nothing pressed.
fn use_synthetic_buttons() {
    type Pressed = extern "C-unwind" fn(&AnyClass, Sel) -> usize;
    extern "C-unwind" fn pressed(_: &AnyClass, _: Sel) -> usize {
        PRESSED_BUTTONS.load(Ordering::Relaxed)
    }
    if let Some(method) = NSEvent::class().class_method(sel!(pressedMouseButtons)) {
        // SAFETY: the replacement has the signature of the method that it replaces.
        unsafe { method.set_implementation(std::mem::transmute::<Pressed, Imp>(pressed)) };
    }
}

unsafe extern "C" {
    fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
    fn CGEventSetLocation(event: *mut c_void, location: NSPoint);
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheels: u32,
        first: i32,
        second: i32,
        third: i32,
    ) -> *mut c_void;
    fn CFRelease(object: *const c_void);
}

fn scroll_wheel(view: &WKWebView, lines: i32) {
    const LINES: u32 = 1;
    // An event made this way belongs to no window, so WebKit reads its screen position as if it
    // were a window position. Put that in the middle of the window. CoreGraphics counts down from
    // the top of the first screen, AppKit up from the bottom.
    let first_screen = NSScreen::screens(view.mtm()).firstObject();
    let height = first_screen.map_or(0.0, |screen| screen.frame().size.height);
    let middle = view.bounds().size;
    let at = NSPoint::new(middle.width / 2.0, height - middle.height / 2.0);
    // SAFETY: a null source is allowed. The event is released once NSEvent has wrapped it. It goes
    // straight to our own view and is never posted to the system.
    unsafe {
        let event = CGEventCreateScrollWheelEvent2(std::ptr::null(), LINES, 1, lines, 0, 0);
        CGEventSetLocation(event, at);
        let wrapped: Option<Retained<NSEvent>> =
            msg_send![NSEvent::class(), eventWithCGEvent: event.cast::<AnyObject>()];
        if let Some(wrapped) = wrapped {
            view.scrollWheel(&wrapped);
        }
        CFRelease(event);
    }
}

fn seconds_since_boot() -> f64 {
    objc2_foundation::NSProcessInfo::processInfo().systemUptime()
}

#[derive(Serialize)]
pub struct Caret {
    /// The cursor's offset, counted the way input methods count it: in the text WebKit has drawn.
    offset: usize,
    x: f64,
    y: f64,
    height: f64,
}

/// Where the system would put an input method's candidate window, in page coordinates.
#[tauri::command(async)]
pub fn selftest_caret(window: WebviewWindow) -> Reply<Caret> {
    // SAFETY, for both calls: WKWebView implements NSTextInputClient_Async with these types.
    let selected = on_web_view(&window, |view, send| {
        let block = RcBlock::new(move |range: NSRange| {
            let _ = send.send(range);
        });
        unsafe {
            let _: () = msg_send![view, selectedRangeWithCompletionHandler: &*block];
        }
    })?;
    on_web_view(&window, move |view, send| {
        let view_again = view.retain();
        let block = RcBlock::new(move |rect: NSRect, _: NSRange| {
            let Some(window) = view_again.window() else {
                return;
            };
            let rect = view_again.convertRect_fromView(window.convertRectFromScreen(rect), None);
            let _ = send.send(Caret {
                offset: selected.location,
                x: rect.origin.x,
                // The web view reaches under the title bar, and the page starts below it.
                y: rect.origin.y - view_again.safeAreaInsets().top,
                height: rect.size.height,
            });
        });
        unsafe {
            let _: () =
                msg_send![view, firstRectForCharacterRange: selected, completionHandler: &*block];
        }
    })
}

// ---- Files ----

/// Opens another file made from `name` and `contents`, so that the tests can cover line endings
/// the draft doesn't have. With neither, puts the draft back as it was and opens that.
#[tauri::command(async)]
pub fn selftest_switch(
    editor: State<'_, Editor>,
    test: State<'_, SelfTest>,
    other: Option<(String, String)>,
) -> Reply<DocumentView> {
    let path = match &other {
        Some((name, _)) => test.folder.join(name),
        None => test.draft.clone(),
    };
    let contents = other.as_ref().map(|(_, contents)| contents.as_bytes());
    let write = || {
        std::fs::write(&path, contents.unwrap_or(&test.original))?;
        match &test.original_comments {
            Some(comments) => std::fs::write(comments_path(&test.draft), comments),
            None => Ok(()),
        }
    };
    write().map_err(|e| e.to_string())?;
    let session = Session::open(&path).map_err(|e| e.to_string())?;
    let view = session.view().map_err(|e| e.to_string())?;
    *editor.session() = session;
    *crate::lock(&test.path) = path;
    Ok(view)
}

#[derive(Serialize)]
pub struct Disk {
    text: String,
    /// The bytes match the file as it was before the test began.
    is_original: bool,
    comments: Option<String>,
}

#[tauri::command(async)]
pub fn selftest_disk(test: State<'_, SelfTest>) -> Reply<Disk> {
    let path = crate::lock(&test.path).clone();
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    Ok(Disk {
        is_original: bytes == test.original,
        text: String::from_utf8_lossy(&bytes).into_owned(),
        comments: std::fs::read_to_string(comments_path(&path)).ok(),
    })
}

/// Plays another program changing the file.
#[tauri::command(async)]
pub fn selftest_write_outside(test: State<'_, SelfTest>, contents: &str) -> Reply<()> {
    std::fs::write(&*crate::lock(&test.path), contents).map_err(|e| e.to_string())
}

// ---- Timing ----

/// Timestamps for one keystroke, all from this process's clock.
#[derive(Debug, Clone, Copy)]
struct Stroke {
    /// NSApplication took the key from its queue.
    received: Instant,
    /// The page's `keydown` handler ran.
    keydown: Option<Instant>,
    /// CodeMirror had updated the page.
    updated: Option<Instant>,
    /// The page's next frame began.
    frame: Option<Instant>,
    /// This process had handed the frame to Core Animation.
    presented: Option<Instant>,
}

#[derive(Default)]
struct Timing {
    strokes: Vec<Stroke>,
    recording: bool,
    waiter: Option<SyncSender<()>>,
}

static TIMING: Mutex<Timing> = Mutex::new(Timing {
    strokes: Vec::new(),
    recording: false,
    waiter: None,
});
static FIRST_TEXT: OnceLock<SystemTime> = OnceLock::new();

define_class!(
    /// Hears the page's `probe.postMessage`, which arrives here in about a tenth of a millisecond.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Retained<WKWebView>]
    struct Probe;

    unsafe impl NSObjectProtocol for Probe {}

    unsafe impl WKScriptMessageHandler for Probe {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        unsafe fn received(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            let now = Instant::now();
            let body = unsafe { message.body() };
            let Ok(body) = body.downcast::<NSString>() else {
                return;
            };
            let view = objc2::DefinedClass::ivars(self);
            match body.to_string().as_str() {
                "shown" => after_next_frame(view, || {
                    let _ = FIRST_TEXT.set(SystemTime::now());
                }),
                "keydown" => {
                    let waiting = with_stroke(|stroke| stroke.keydown = Some(now));
                    if waiting {
                        after_next_frame(view, || {
                            let now = Instant::now();
                            with_stroke(|stroke| stroke.presented = Some(now));
                            if let Some(waiter) = crate::lock(&TIMING).waiter.take() {
                                let _ = waiter.send(());
                            }
                        });
                    }
                }
                "updated" => {
                    with_stroke(|stroke| stroke.updated = Some(now));
                }
                "frame" => {
                    with_stroke(|stroke| stroke.frame = Some(now));
                }
                _ => {}
            }
        }
    }
);

fn with_stroke(f: impl FnOnce(&mut Stroke)) -> bool {
    let mut timing = crate::lock(&TIMING);
    if !timing.recording {
        return false;
    }
    timing.strokes.last_mut().map(f).is_some()
}

/// Calls `f` once the web process's next frame has been committed to the screen by this process.
///
/// WebKit runs the block after applying the page's layers. Those changes sit in the current Core
/// Animation transaction, so we flush it before looking at the clock.
fn after_next_frame(view: &WKWebView, f: impl FnOnce() + 'static) {
    let f = RefCell::new(Some(f));
    let block = RcBlock::new(move || {
        CATransaction::flush();
        if let Some(f) = f.borrow_mut().take() {
            f();
        }
    });
    // SAFETY: private API with this signature in WebKit's WKWebViewPrivate.h. Self-test only.
    unsafe {
        let _: () = msg_send![view, _doAfterNextPresentationUpdate: &*block];
    }
}

/// Connects the probe and starts timestamping key events.
pub fn attach(webview: &PlatformWebview) {
    let view = mac::web_view(webview);
    let mtm = MainThreadMarker::new().expect("not on the main thread");
    let probe = Probe::alloc(mtm).set_ivars(view.clone());
    // SAFETY: `init` is NSObject's. The handler outlives the page: the controller retains it.
    let probe: Retained<Probe> = unsafe { msg_send![super(probe), init] };
    unsafe {
        let controller = view.configuration().userContentController();
        controller
            .addScriptMessageHandler_name(ProtocolObject::from_ref(&*probe), ns_string!("probe"));
    }
    // WebKit stops drawing a window that is covered, and other apps may be in use during the test.
    // SAFETY: private API with this signature in WKWebViewPrivate.h. Self-test only.
    unsafe {
        let _: () = msg_send![&*view, _setWindowOcclusionDetectionEnabled: false];
    }
    if objc2_foundation::NSProcessInfo::processInfo().isLowPowerModeEnabled() {
        eprintln!("pliny: Low Power Mode is on, so WebKit draws at half its usual rate");
    }
    if screen_is_locked() {
        eprintln!(
            "pliny: the screen is locked, so nothing is really shown and timings don't count"
        );
    }
    // AppKit calls this as NSApplication hands out each event, before any view sees it.
    let monitor = RcBlock::new(|event: NonNull<NSEvent>| {
        let received = Instant::now();
        // SAFETY: AppKit passes a live event.
        let kind = unsafe { event.as_ref() }.r#type();
        if kind != NSEventType::KeyDown {
            // SAFETY: as above. All the other events we listen for are mouse events.
            if !is_ours(unsafe { event.as_ref() }) {
                return std::ptr::null_mut();
            }
            let pressed = usize::from(kind != NSEventType::LeftMouseUp);
            PRESSED_BUTTONS.store(pressed, Ordering::Relaxed);
            return event.as_ptr();
        }
        let mut timing = crate::lock(&TIMING);
        if timing.recording {
            timing.strokes.push(Stroke {
                received,
                keydown: None,
                updated: None,
                frame: None,
                presented: None,
            });
        }
        event.as_ptr()
    });
    // SAFETY: the block returns the event it was given, or null to drop a real mouse event. The
    // monitor stays for the process's life.
    let mask = NSEventMask::KeyDown
        | NSEventMask::MouseMoved
        | NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseDragged
        | NSEventMask::LeftMouseUp;
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &monitor) };
    std::mem::forget(monitor);
}

unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *mut AnyObject;
}

/// Whether this process made the event. One from the real mouse has no process.
fn is_ours(event: &NSEvent) -> bool {
    const SOURCE_PROCESS: u32 = 41;
    // SAFETY: the CGEvent lives as long as the NSEvent.
    let process = unsafe {
        let event: *mut c_void = msg_send![event, CGEvent];
        if event.is_null() {
            return true;
        }
        CGEventGetIntegerValueField(event, SOURCE_PROCESS)
    };
    process == i64::from(std::process::id())
}

fn screen_is_locked() -> bool {
    // SAFETY: the function returns an owned dictionary, or null when nobody is logged in.
    let session: Option<Retained<NSDictionary<NSString, AnyObject>>> =
        unsafe { Retained::from_raw(CGSessionCopyCurrentDictionary().cast()) };
    session.is_some_and(|session| {
        session
            .objectForKey(ns_string!("CGSSessionScreenIsLocked"))
            .is_some()
    })
}

#[derive(Serialize)]
pub struct Typing {
    samples: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    work_p95_ms: f64,
    /// How often WebKit draws when the page keeps asking for frames.
    refresh_hz: f64,
    /// How often the display can refresh. Low Power Mode and WebKit's own limit don't change it.
    display_hz: isize,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

/// Types `count` characters at 10 a second and measures each one.
///
/// 100 ms is a whole number of frames at both 60 and 120 Hz, so evenly spaced keys would all land
/// at the same point in a frame. A small varying offset spreads them out, as real typing does.
#[tauri::command(async)]
pub fn selftest_probe(window: WebviewWindow, count: usize, refresh_hz: f64) -> Reply<Typing> {
    const TEXT: &str = "the lamp on the quay was lit again and nobody could say who had lit it ";
    const GAP: Duration = Duration::from_millis(100);
    {
        let mut timing = crate::lock(&TIMING);
        timing.strokes.clear();
        timing.recording = true;
    }
    let start = Instant::now();
    for (index, letter) in (0_u32..).zip(TEXT.chars().cycle().take(count)) {
        // Steps of the golden ratio cover the range evenly.
        let offset = (f64::from(index) * 0.618_034).fract() * 16.7;
        let due = start + GAP * index + Duration::from_secs_f64(offset / 1000.0);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));

        let (send, receive) = sync_channel(1);
        crate::lock(&TIMING).waiter = Some(send);
        selftest_input(window.clone(), vec![letter_key(letter)])?;
        let _ = receive.recv_timeout(Duration::from_secs(1));
    }
    crate::lock(&TIMING).recording = false;
    let display_hz = on_web_view(&window, |view, send| {
        let screen = view.window().and_then(|window| window.screen());
        let _ = send.send(screen.map_or(0, |screen| screen.maximumFramesPerSecond()));
    })?;
    let strokes = &crate::lock(&TIMING).strokes;
    Ok(summarize(strokes, count, refresh_hz, display_hz))
}

fn summarize(strokes: &[Stroke], count: usize, refresh_hz: f64, display_hz: isize) -> Typing {
    let ms = |from: Instant, to: Instant| to.saturating_duration_since(from).as_secs_f64() * 1000.0;
    let mut out_of_order = 0;
    let (mut total, mut work) = (Vec::new(), Vec::new());
    let mut phases = [const { Vec::new() }; 4];
    for stroke in strokes {
        let (Some(keydown), Some(updated), Some(frame), Some(presented)) = (
            stroke.keydown,
            stroke.updated,
            stroke.frame,
            stroke.presented,
        ) else {
            continue;
        };
        // The frame must have begun after the letter was in the page, or it isn't in the picture.
        if updated > frame || frame > presented {
            out_of_order += 1;
            continue;
        }
        total.push(ms(stroke.received, presented));
        work.push(ms(stroke.received, updated) + ms(frame, presented));
        phases[0].push(ms(stroke.received, keydown));
        phases[1].push(ms(keydown, updated));
        phases[2].push(ms(updated, frame));
        phases[3].push(ms(frame, presented));
    }
    let names = [
        "key to page",
        "CodeMirror",
        "waiting for a frame",
        "layout, paint, commit",
    ];
    for (name, values) in names.iter().zip(&mut phases) {
        let (p50, p95) = (percentile(values, 0.5), percentile(values, 0.95));
        eprintln!("typing: {name}: p50 {p50:.1} ms, p95 {p95:.1} ms");
    }
    let samples = total.len();
    Typing {
        samples,
        p50_ms: round(percentile(&mut total, 0.5)),
        p95_ms: round(percentile(&mut total, 0.95)),
        max_ms: round(percentile(&mut total, 1.0)),
        work_p95_ms: round(percentile(&mut work, 0.95)),
        refresh_hz: refresh_hz.round(),
        display_hz,
        problem: (samples < count)
            .then(|| format!("only {samples} of {count} timed; {out_of_order} out of order")),
    }
}

/// The nearest-rank percentile. Sorts `values`.
fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let rank = (values.len() as f64 * fraction).ceil() as usize;
    values.get(rank.saturating_sub(1)).copied().unwrap_or(0.0)
}

fn round(ms: f64) -> f64 {
    (ms * 10.0).round() / 10.0
}

fn letter_key(letter: char) -> Input {
    Input::Key {
        code: key_code(letter),
        characters: letter.into(),
        plain: letter.into(),
        modifiers: Vec::new(),
    }
}

/// The key that types `letter` on a US keyboard.
fn key_code(letter: char) -> u16 {
    const KEYS: &str = "asdfhgzxcv\u{0}bqweryt";
    match letter {
        ' ' => 49,
        'o' => 31,
        'u' => 32,
        'i' => 34,
        'p' => 35,
        'l' => 37,
        'j' => 38,
        'k' => 40,
        'n' => 45,
        'm' => 46,
        _ => KEYS
            .chars()
            .position(|key| key == letter)
            .and_then(|code| u16::try_from(code).ok())
            .unwrap_or(0),
    }
}

// ---- Report ----

#[derive(Deserialize, Serialize)]
pub struct Check {
    name: String,
    status: Status,
    detail: String,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pass,
    Fail,
    NotTested,
}

#[derive(Serialize)]
struct Report {
    app: &'static str,
    checks: Vec<Check>,
    typing: Option<serde_json::Value>,
    startup_ms: f64,
    memory_mb: f64,
}

/// Prints the report and exits.
#[tauri::command(async)]
pub fn selftest_finish(
    window: WebviewWindow,
    test: State<'_, SelfTest>,
    checks: Vec<Check>,
    typing: Option<serde_json::Value>,
) -> Reply<()> {
    let helpers = on_web_view(&window, |view, send| {
        let _ = send.send(helper_processes(view));
    })?;
    let mut total = 0;
    for (name, pid) in std::iter::once(("app", own_pid())).chain(helpers) {
        let bytes = memory_footprint(pid);
        eprintln!("memory: {name} (pid {pid}): {:.1} MB", megabytes(bytes));
        total += bytes;
    }
    let startup = FIRST_TEXT
        .get()
        .and_then(|shown| shown.duration_since(process_start()?).ok());
    let failed = checks.iter().any(|check| check.status == Status::Fail);
    let report = Report {
        app: "tauri",
        checks,
        typing,
        startup_ms: startup.map_or(0.0, |t| (t.as_secs_f64() * 1000.0).round()),
        memory_mb: round(megabytes(total)),
    };
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    println!("{json}");
    let _ = std::fs::remove_dir_all(&test.folder);
    std::process::exit(i32::from(failed));
}

#[expect(clippy::cast_precision_loss)]
fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

fn own_pid() -> c_int {
    std::process::id().cast_signed()
}

/// WebKit's helpers for this web view. launchd starts them, so they aren't our children and look
/// the same as every other app's. WebKit itself says which are ours.
fn helper_processes(view: &WKWebView) -> Vec<(&'static str, c_int)> {
    // SAFETY: private read-only properties, declared `pid_t` in WKWebViewPrivate.h and
    // WKWebsiteDataStorePrivate.h. Self-test only.
    unsafe {
        let store = view.configuration().websiteDataStore();
        vec![
            ("web content", msg_send![view, _webProcessIdentifier]),
            ("graphics", msg_send![view, _gpuProcessIdentifier]),
            ("networking", msg_send![&*store, _networkProcessIdentifier]),
        ]
    }
}

/// Physical footprint: the number Activity Monitor shows as "Memory".
fn memory_footprint(pid: c_int) -> u64 {
    // SAFETY: the buffer is the type that this flavor fills in.
    unsafe {
        let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
        let buffer = (&raw mut usage).cast();
        if pid <= 0 || libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, buffer) != 0 {
            eprintln!("pliny: couldn't read the memory of process {pid}");
            return 0;
        }
        usage.ri_phys_footprint
    }
}

fn process_start() -> Option<SystemTime> {
    // SAFETY: the buffer is the type that this flavor fills in, and its size is passed along.
    let info = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = c_int::try_from(size_of_val(&info)).ok()?;
        let buffer = (&raw mut info).cast();
        let read = libc::proc_pidinfo(own_pid(), libc::PROC_PIDTBSDINFO, 0, buffer, size);
        (read == size).then_some(info)?
    };
    let start =
        Duration::from_secs(info.pbi_start_tvsec) + Duration::from_micros(info.pbi_start_tvusec);
    Some(UNIX_EPOCH + start)
}

// ---- Pictures ----

unsafe extern "C" {
    /// Deprecated, but still there, and an app may picture its own windows without permission.
    fn CGWindowListCreateImage(bounds: NSRect, option: u32, window: u32, image: u32)
    -> *mut c_void;
    static CGRectNull: NSRect;
}

/// Saves the window as it is on screen, caret and selection included, to `PLINY_SNAPSHOTS`.
#[tauri::command(async)]
pub fn selftest_snapshot(window: WebviewWindow, name: String) -> Reply<()> {
    let Some(folder) = std::env::var_os("PLINY_SNAPSHOTS") else {
        return Ok(());
    };
    let folder = PathBuf::from(folder);
    on_web_view(&window, move |view, send| {
        let screen = picture_window(view);
        if screen.is_none() {
            eprintln!("pliny: couldn't picture the window; {name} has only WebKit's own drawing");
        }
        if let Some(png) = screen {
            let _ = std::fs::write(folder.join(format!("{name}.png")), png);
            let _ = send.send(());
            return;
        }
        let block = RcBlock::new(move |image: *mut NSImage, _: *mut NSError| {
            // SAFETY: WebKit passes a live image or null.
            let png = unsafe { image.as_ref() }
                .and_then(NSImage::TIFFRepresentation)
                .and_then(|tiff| NSBitmapImageRep::imageRepWithData(&tiff))
                .and_then(|bitmap| to_png(&bitmap));
            if let Some(png) = png {
                let _ = std::fs::write(folder.join(format!("{name}.png")), png);
            }
            let _ = send.send(());
        });
        unsafe { view.takeSnapshotWithConfiguration_completionHandler(None, &block) };
    })
}

fn picture_window(view: &WKWebView) -> Option<Vec<u8>> {
    const JUST_THIS_WINDOW: u32 = 1 << 3;
    const WITHOUT_SHADOW: u32 = 1;
    let number = u32::try_from(view.window()?.windowNumber()).ok()?;
    // SAFETY: the arguments follow CGWindow.h. We own the returned image and release it.
    unsafe {
        let image = CGWindowListCreateImage(CGRectNull, JUST_THIS_WINDOW, number, WITHOUT_SHADOW);
        if image.is_null() {
            return None;
        }
        let bitmap: Retained<NSBitmapImageRep> =
            msg_send![NSBitmapImageRep::alloc(), initWithCGImage: image.cast::<AnyObject>()];
        CFRelease(image);
        to_png(&bitmap)
    }
}

fn to_png(bitmap: &NSBitmapImageRep) -> Option<Vec<u8>> {
    // SAFETY: an empty property list is valid.
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    data.map(|data| data.to_vec())
}

// ---- Clipboard ----

/// Points this process's general pasteboard at a private one, so that testing copy and paste
/// doesn't touch whatever the person at this Mac has copied.
fn use_private_pasteboard() {
    static NAMED: OnceLock<Imp> = OnceLock::new();
    type Named = extern "C-unwind" fn(&AnyClass, Sel, &NSString) -> *mut NSPasteboard;

    extern "C-unwind" fn named(class: &AnyClass, sel: Sel, name: &NSString) -> *mut NSPasteboard {
        let original = NAMED.get().expect("the original is stored before the swap");
        // SAFETY: this is AppKit's implementation, which has this signature.
        let original = unsafe { std::mem::transmute::<Imp, Named>(*original) };
        let general = unsafe { NSPasteboardNameGeneral };
        if name == general {
            original(
                class,
                sel,
                ns_string!("app.pliny.prototype.tauri.self-test"),
            )
        } else {
            original(class, sel, name)
        }
    }
    extern "C-unwind" fn general(class: &AnyClass, _: Sel) -> *mut NSPasteboard {
        named(class, sel!(pasteboardWithName:), unsafe {
            NSPasteboardNameGeneral
        })
    }

    let class = NSPasteboard::class();
    // SAFETY: both replacements have the signature of the method that they replace. They return
    // AppKit's own autoreleased object.
    unsafe {
        if let Some(method) = class.class_method(sel!(pasteboardWithName:)) {
            let _ = NAMED.set(method.implementation());
            method.set_implementation(std::mem::transmute::<Named, Imp>(named));
        }
        if let Some(method) = class.class_method(sel!(generalPasteboard)) {
            type General = extern "C-unwind" fn(&AnyClass, Sel) -> *mut NSPasteboard;
            method.set_implementation(std::mem::transmute::<General, Imp>(general));
        }
    }
}
