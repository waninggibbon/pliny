//! Sends the window real AppKit events and asks it what an input method would ask, for the
//! self-test. Nothing here needs permission from macOS, because it all stays inside this process.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ops::Range;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Instant;

use block2::RcBlock;
use gpui::Window;
use objc2::encode::{Encoding, RefEncode};
use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, NSObject, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSArray, NSPoint, NSRange, NSRect, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub const SHIFT: usize = 1 << 17;
pub const OPTION: usize = 1 << 19;
pub const COMMAND: usize = 1 << 20;
/// Set on arrows and other function keys.
const FUNCTION: usize = 1 << 23 | 1 << 21;

/// A key: its Mac key code, and what it types.
#[derive(Debug, Clone, Copy)]
pub struct Key(u16, &'static str);

pub const LEFT: Key = Key(123, "\u{f702}");
pub const RIGHT: Key = Key(124, "\u{f703}");
pub const DOWN: Key = Key(125, "\u{f701}");
pub const UP: Key = Key(126, "\u{f700}");
pub const BACKSPACE: Key = Key(51, "\u{7f}");
pub const E: Key = Key(14, "e");
pub const S: Key = Key(1, "s");
pub const Z: Key = Key(6, "z");
pub const A: Key = Key(0, "a");

/// Key codes on a US keyboard.
const LETTERS: [(char, u16); 28] = [
    ('a', 0),
    ('b', 11),
    ('c', 8),
    ('d', 2),
    ('e', 14),
    ('f', 3),
    ('g', 5),
    ('h', 4),
    ('i', 34),
    ('j', 38),
    ('k', 40),
    ('l', 37),
    ('m', 46),
    ('n', 45),
    ('o', 31),
    ('p', 35),
    ('q', 12),
    ('r', 15),
    ('s', 1),
    ('t', 17),
    ('u', 32),
    ('v', 9),
    ('w', 13),
    ('x', 7),
    ('y', 16),
    ('z', 6),
    (' ', 49),
    ('.', 47),
];

#[repr(C)]
pub struct CGEvent(c_void);

unsafe impl RefEncode for CGEvent {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CGEvent", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheels: u32,
        first: i32,
        second: i32,
        third: i32,
    ) -> *mut CGEvent;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut CGEvent;
    fn CGEventSetFlags(event: *mut CGEvent, flags: u64);
    fn CGEventSetLocation(event: *mut CGEvent, location: NSPoint);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

/// GPUI's view, which receives every event and talks to input methods.
///
/// Its methods must be called from the main thread while GPUI isn't in the middle of an update, as
/// AppKit would.
#[derive(Clone)]
pub struct View {
    view: Retained<NSObject>,
    window: Retained<NSObject>,
    height: f64,
}

impl View {
    pub fn new(window: &Window) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI's handle points to its live `NSView`, and we are on the main thread.
        unsafe {
            let view = Retained::retain(handle.ns_view.as_ptr().cast::<NSObject>())?;
            let owner: Option<Retained<NSObject>> = msg_send![&view, window];
            Some(Self {
                view,
                window: owner?,
                height: f32::from(window.viewport_size().height).into(),
            })
        }
    }

    pub fn is_key(&self) -> bool {
        unsafe { msg_send![&self.window, isKeyWindow] }
    }

    fn number(&self) -> isize {
        unsafe { msg_send![&self.window, windowNumber] }
    }

    /// Presses and releases a key. Returns when the press was handed to the window.
    pub fn press(&self, key: Key, modifiers: usize) -> Instant {
        let is_arrow = matches!(key.0, 123..=126);
        let flags = modifiers | if is_arrow { FUNCTION } else { 0 };
        self.send_key(key.0, key.1, key.1, flags)
    }

    /// Presses a key the way the keyboard does, leaving macOS to work out what it types. That is
    /// what makes accents work.
    pub fn press_physical(&self, key: Key, modifiers: usize) {
        for is_down in [true, false] {
            unsafe {
                let event = CGEventCreateKeyboardEvent(std::ptr::null(), key.0, is_down);
                CGEventSetFlags(event, modifiers as u64);
                let native: Retained<NSObject> =
                    msg_send![class!(NSEvent), eventWithCGEvent: event];
                CFRelease(event.cast());
                let _: () = msg_send![&self.window, sendEvent: &*native];
            }
        }
    }

    /// Types a lowercase letter, space or full stop.
    pub fn type_character(&self, character: char) -> Instant {
        let code = LETTERS.iter().find(|(c, _)| *c == character);
        let code = code.expect("a character in LETTERS").1;
        let text = character.to_string();
        self.send_key(code, &text, &text, 0)
    }

    pub fn type_text(&self, text: &str) {
        for character in text.chars() {
            self.type_character(character);
        }
    }

    fn send_key(&self, code: u16, characters: &str, plain: &str, flags: usize) -> Instant {
        let event = |kind: usize| -> Retained<NSObject> {
            let (characters, plain) = (NSString::from_str(characters), NSString::from_str(plain));
            unsafe {
                msg_send![
                    class!(NSEvent),
                    keyEventWithType: kind,
                    location: NSPoint::new(0.0, 0.0),
                    modifierFlags: flags,
                    timestamp: uptime(),
                    windowNumber: self.number(),
                    context: std::ptr::null::<AnyObject>(),
                    characters: &*characters,
                    charactersIgnoringModifiers: &*plain,
                    isARepeat: Bool::NO,
                    keyCode: code
                ]
            }
        };
        let (down, up) = (event(10), event(11));
        let sent = Instant::now();
        unsafe {
            // `NSApplication` offers Command keys to the window this way before `sendEvent:`. We
            // can't go through it, because it drops keys while another app is in front.
            let taken = flags & COMMAND != 0 && {
                let taken: bool = msg_send![&self.window, performKeyEquivalent: &*down];
                taken
            };
            if !taken {
                let _: () = msg_send![&self.window, sendEvent: &*down];
            }
            let _: () = msg_send![&self.window, sendEvent: &*up];
        }
        sent
    }

    /// `x` and `y` are from the window's top left.
    fn mouse(&self, kind: usize, x: f32, y: f32, clicks: isize, flags: usize) {
        let location = NSPoint::new(x.into(), self.height - f64::from(y));
        unsafe {
            let event: Retained<NSObject> = msg_send![
                class!(NSEvent),
                mouseEventWithType: kind,
                location: location,
                modifierFlags: flags,
                timestamp: uptime(),
                windowNumber: self.number(),
                context: std::ptr::null::<AnyObject>(),
                eventNumber: 0_isize,
                clickCount: clicks,
                pressure: 1.0_f32
            ];
            let _: () = msg_send![&self.window, sendEvent: &*event];
        }
    }

    pub fn click(&self, x: f32, y: f32, clicks: isize, flags: usize) {
        for click in 1..=clicks {
            self.mouse(1, x, y, click, flags);
            self.mouse(2, x, y, click, flags);
        }
    }

    pub fn drag(&self, from: (f32, f32), to: (f32, f32)) {
        self.mouse(1, from.0, from.1, 1, 0);
        for step in 1..=8 {
            let part = step as f32 / 8.0;
            let x = from.0 + (to.0 - from.0) * part;
            let y = from.1 + (to.1 - from.1) * part;
            self.mouse(6, x, y, 1, 0);
        }
        self.mouse(2, to.0, to.1, 1, 0);
    }

    /// Scrolls down by `points` with the pointer over the text.
    pub fn scroll(&self, points: i32, x: f32, y: f32) {
        unsafe {
            let screens: Retained<NSObject> = msg_send![class!(NSScreen), screens];
            let screen: Retained<NSObject> = msg_send![&screens, objectAtIndex: 0_usize];
            let frame: NSRect = msg_send![&screen, frame];
            let event = CGEventCreateScrollWheelEvent2(std::ptr::null(), 0, 1, -points, 0, 0);
            // An event that isn't tied to a window reports its place on the screen as its place in
            // the window, so put it where those are the same.
            let top = frame.size.height - (self.height - f64::from(y));
            CGEventSetLocation(event, NSPoint::new(x.into(), top));
            let native: Retained<NSObject> = msg_send![class!(NSEvent), eventWithCGEvent: event];
            CFRelease(event.cast());
            let _: () = msg_send![&self.view, scrollWheel: &*native];
        }
    }

    // What an input method calls.

    pub fn set_marked_text(&self, text: &str, selected: Range<usize>) {
        let text = NSString::from_str(text);
        unsafe {
            let _: () = msg_send![
                &self.view,
                setMarkedText: &*text,
                selectedRange: NSRange::from(selected),
                replacementRange: NSRange::new(isize::MAX as usize, 0)
            ];
        }
    }

    pub fn insert_text(&self, text: &str, replacing: Option<Range<usize>>) {
        let text = NSString::from_str(text);
        let range = replacing.map_or(NSRange::new(isize::MAX as usize, 0), NSRange::from);
        unsafe {
            let _: () = msg_send![&self.view, insertText: &*text, replacementRange: range];
        }
    }

    pub fn marked_range(&self) -> NSRange {
        unsafe { msg_send![&self.view, markedRange] }
    }

    /// Where a candidate window would go, from the window's top left: x, top and bottom.
    pub fn first_rect(&self, range: Range<usize>) -> (f64, f64, f64) {
        unsafe {
            let screen: NSRect = msg_send![
                &self.view,
                firstRectForCharacterRange: NSRange::from(range),
                actualRange: std::ptr::null_mut::<NSRange>()
            ];
            self.screen_to_window(screen)
        }
    }

    /// A box's x, top and bottom from the window's top left.
    fn screen_to_window(&self, screen: NSRect) -> (f64, f64, f64) {
        let rect: NSRect = unsafe { msg_send![&self.window, convertRectFromScreen: screen] };
        let bottom = self.height - rect.origin.y;
        (rect.origin.x, bottom - rect.size.height, bottom)
    }

    /// The keyboard layout or input method in use, such as `com.apple.keylayout.US`.
    pub fn input_source(&self) -> String {
        unsafe {
            let context: Option<Retained<NSObject>> = msg_send![&self.view, inputContext];
            let Some(context) = context else {
                return String::new();
            };
            let source: Option<Retained<NSString>> =
                msg_send![&context, selectedKeyboardInputSource];
            source.map(|s| s.to_string()).unwrap_or_default()
        }
    }
}

thread_local! {
    static MAY_QUIT: RefCell<Option<Box<dyn Fn() -> bool>>> = RefCell::default();
}

/// Calls `may_quit` whenever something asks the app to quit, and stays open if it says no.
///
/// GPUI has no hook for this, and quitting from the Dock or by logging out never reaches its
/// actions, so unsaved text would be lost without a word.
pub fn ask_before_quitting(may_quit: impl Fn() -> bool + 'static) {
    extern "C" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        // `NSTerminateNow` is 1 and `NSTerminateCancel` is 0.
        MAY_QUIT.with_borrow(|may_quit| may_quit.as_ref().is_none_or(|ask| ask()).into())
    }
    MAY_QUIT.set(Some(Box::new(may_quit)));
    // SAFETY: the function has the signature that the type string gives.
    unsafe {
        let app: Retained<NSObject> = msg_send![class!(NSApplication), sharedApplication];
        let delegate: Option<Retained<NSObject>> = msg_send![&app, delegate];
        let Some(delegate) = delegate else {
            return;
        };
        let class = std::ptr::from_ref(delegate.class()).cast_mut();
        let function: Imp = std::mem::transmute(should_terminate as extern "C" fn(_, _, _) -> _);
        let name = sel!(applicationShouldTerminate:);
        class_addMethod(class, name, function, c"Q@:@".as_ptr());
    }
}

/// Mouse and keyboard input from the person at the Mac, which would spoil a test.
///
/// The test's own events go straight to the window, so `NSApplication` never sees them. Anything it
/// does see came from outside.
pub struct RealInput {
    events: Rc<RefCell<Vec<String>>>,
    /// AppKit's handle for the monitor, which works for as long as the app runs.
    _monitor: Option<Retained<NSObject>>,
}

impl RealInput {
    /// Starts watching. Moving the pointer doesn't count, because the editor ignores it unless a
    /// button is down.
    pub fn watch() -> Self {
        const NAMES: [(usize, &str); 12] = [
            (1, "mouse button down"),
            (2, "mouse button up"),
            (3, "right button down"),
            (4, "right button up"),
            (6, "drag"),
            (7, "right drag"),
            (10, "key down"),
            (11, "key up"),
            (12, "modifier key"),
            (22, "scroll"),
            (25, "other button down"),
            (26, "other button up"),
        ];
        let mask = NAMES.iter().fold(0_u64, |mask, (kind, _)| mask | 1 << kind);
        let events: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = events.clone();
        let record = RcBlock::new(move |event: NonNull<NSObject>| -> *mut NSObject {
            // SAFETY: AppKit passes a live `NSEvent`, and wants it back to send it on.
            let (kind, at): (usize, NSPoint) = unsafe {
                let event = event.as_ref();
                (msg_send![event, type], msg_send![event, locationInWindow])
            };
            let name = NAMES.iter().find(|(known, _)| *known == kind);
            let name = name.map_or("input", |(_, name)| name);
            // Which key it was is nobody's business.
            seen.borrow_mut()
                .push(format!("{name} at ({:.0}, {:.0})", at.x, at.y));
            event.as_ptr()
        });
        // SAFETY: the block has the signature AppKit wants, and AppKit keeps its own copy.
        let monitor = unsafe {
            msg_send![
                class!(NSEvent),
                addLocalMonitorForEventsMatchingMask: mask,
                handler: &*record
            ]
        };
        Self {
            events,
            _monitor: monitor,
        }
    }

    /// Describes what arrived since the last call.
    pub fn take(&self) -> Option<String> {
        let events = self.events.take();
        let first = events.first()?;
        Some(match events.len() {
            1 => first.clone(),
            count => format!("{first} and {} more", count - 1),
        })
    }
}

/// What macOS hears when it asks the app to quit.
pub fn quit_is_allowed() -> bool {
    let answer: usize = unsafe {
        let app: Retained<NSObject> = msg_send![class!(NSApplication), sharedApplication];
        let delegate: Retained<NSObject> = msg_send![&app, delegate];
        msg_send![&delegate, applicationShouldTerminate: &*app]
    };
    answer != 0
}

/// Leads screen readers from the focused view to the text.
///
/// macOS asks the first responder, GPUI's view, which element has focus. AccessKit's answer is on
/// that view's superview, so without this the answer is the window
/// (zed-industries/gpui#201).
pub fn fix_accessibility_focus(window: &Window) {
    extern "C" fn focused(view: &AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: GPUI's view is an `NSView`. AccessKit has replaced this method on its superview.
        unsafe {
            let above: *mut AnyObject = msg_send![view, superview];
            if above.is_null() {
                return above;
            }
            msg_send![above, accessibilityFocusedUIElement]
        }
    }
    let Some(view) = View::new(window) else {
        return;
    };
    // SAFETY: the function has the signature that the type string gives: it returns an object and
    // takes the receiver and selector.
    unsafe {
        let class = std::ptr::from_ref(view.view.class()).cast_mut();
        let function: Imp = std::mem::transmute(focused as extern "C" fn(_, _) -> _);
        let name = sel!(accessibilityFocusedUIElement);
        // Does nothing if the class has the method already, which it will once GPUI fixes this.
        class_addMethod(class, name, function, c"@@:".as_ptr());
    }
}

/// An element as a screen reader sees it.
pub struct Element(Retained<NSObject>);

impl View {
    /// The text, found by looking through every element.
    pub fn text_element(&self) -> Option<Element> {
        fn search(element: &NSObject) -> Option<Element> {
            // SAFETY: everything under an accessibility element is one too.
            let children: Option<Retained<NSArray<NSObject>>> =
                unsafe { msg_send![element, accessibilityChildren] };
            children?.iter().find_map(|child| {
                let child = Element(child);
                if child.role() == "AXTextArea" {
                    return Some(child);
                }
                search(&child.0)
            })
        }
        let above: Retained<NSObject> = unsafe { msg_send![&self.view, superview] };
        search(&above)
    }

    /// The element a screen reader would land on, asked the way macOS asks.
    pub fn focused_element(&self) -> Option<Element> {
        // Asking for the children first is what turns AccessKit on.
        let element: Option<Retained<NSObject>> = unsafe {
            let above: Retained<NSObject> = msg_send![&self.view, superview];
            let _: Option<Retained<NSObject>> = msg_send![&above, accessibilityChildren];
            let responder: Retained<NSObject> = msg_send![&self.window, firstResponder];
            msg_send![&responder, accessibilityFocusedUIElement]
        };
        element.map(Element)
    }
}

impl Element {
    pub fn role(&self) -> String {
        let role: Option<Retained<NSString>> = unsafe { msg_send![&self.0, accessibilityRole] };
        role.map(|role| role.to_string()).unwrap_or_default()
    }

    pub fn length(&self) -> isize {
        unsafe { msg_send![&self.0, accessibilityNumberOfCharacters] }
    }

    pub fn selected_range(&self) -> NSRange {
        unsafe { msg_send![&self.0, accessibilitySelectedTextRange] }
    }

    pub fn select(&self, range: Range<usize>) {
        let range = NSRange::from(range);
        unsafe { msg_send![&self.0, setAccessibilitySelectedTextRange: range] }
    }

    pub fn string(&self, range: Range<usize>) -> String {
        let range = NSRange::from(range);
        let string: Option<Retained<NSString>> =
            unsafe { msg_send![&self.0, accessibilityStringForRange: range] };
        string.map(|string| string.to_string()).unwrap_or_default()
    }

    /// The range of the visual row that a character is on.
    pub fn row(&self, character: usize) -> NSRange {
        unsafe {
            let line: isize = msg_send![&self.0, accessibilityLineForIndex: character as isize];
            msg_send![&self.0, accessibilityRangeForLine: line]
        }
    }

    /// The x, top and bottom of a range, from the window's top left.
    pub fn frame(&self, range: Range<usize>, view: &View) -> (f64, f64, f64) {
        let range = NSRange::from(range);
        let screen: NSRect = unsafe { msg_send![&self.0, accessibilityFrameForRange: range] };
        view.screen_to_window(screen)
    }
}

fn uptime() -> f64 {
    unsafe {
        let info: Retained<NSObject> = msg_send![class!(NSProcessInfo), processInfo];
        msg_send![&info, systemUptime]
    }
}

/// When this process started, in seconds since 1970.
pub fn process_start() -> Option<f64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    let pid = std::process::id() as i32;
    // SAFETY: `info` is as large as `size` says.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (read == size).then(|| info.pbi_start_tvsec as f64 + info.pbi_start_tvusec as f64 / 1e6)
}

/// The memory macOS charges to this process, which Activity Monitor shows. In megabytes.
pub fn memory_mb() -> Option<f64> {
    let mut usage: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let pid = std::process::id() as i32;
    // SAFETY: `usage` is the struct that `RUSAGE_INFO_V4` asks for.
    let failed =
        unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut usage).cast()) };
    (failed == 0).then(|| usage.ri_phys_footprint as f64 / 1_048_576.0)
}
