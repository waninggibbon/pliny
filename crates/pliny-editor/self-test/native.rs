//! Sends the window AppKit events, and asks its view what input methods and screen readers ask.
//! It all stays inside this process, so macOS doesn't ask for permission and no other app sees it.

use std::{
    ops::Range,
    ptr::{self, NonNull},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow, bail};
use block2::RcBlock;
use gpui::Window;
use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, NSObject, Sel},
    sel,
};
use objc2_foundation::{NSArray, NSPoint, NSRange, NSRect, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const KEY_DOWN: usize = 10;
const KEY_UP: usize = 11;
/// What AppKit's `NSNotFound` is.
const NOT_FOUND: usize = isize::MAX as usize;

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    /// The time in seconds on the clock that `presentedTime` uses.
    safe fn CACurrentMediaTime() -> f64;
}

/// When each frame was started and when it was displayed.
static DISPLAYED: Mutex<Vec<(Instant, Instant)>> = Mutex::new(Vec::new());

fn displayed_frames() -> MutexGuard<'static, Vec<(Instant, Instant)>> {
    DISPLAYED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When the screen showed the frame that GPUI handed to macOS between these times. `None` if macOS
/// hasn't said that it did.
pub fn displayed((start, end): (Instant, Instant)) -> Option<Instant> {
    let frames = displayed_frames();
    let mut frames = frames.iter();
    let frame = frames.find(|(started, _)| (start..=end).contains(started));
    frame.map(|(_, displayed)| *displayed)
}

/// Turns a frame's `presentedTime` into an `Instant`, given what both clocks say now. macOS may
/// give a time that's still to come. It gives zero for a frame that was never displayed.
fn displayed_at(presented: f64, clock: f64, now: Instant) -> Option<Instant> {
    if presented <= 0. {
        return None;
    }
    let ago = clock - presented;
    let difference = Duration::try_from_secs_f64(ago.abs()).ok()?;
    if ago < 0. {
        now.checked_add(difference)
    } else {
        now.checked_sub(difference)
    }
}

/// Overrides `nextDrawable`, which GPUI's renderer calls once for each frame.
extern "C-unwind" fn next_drawable(layer: &AnyObject, _: Sel) -> *mut AnyObject {
    let started = Instant::now();
    // SAFETY: this method is only on the class that `note_displays` makes, whose superclass is a
    // `CAMetalLayer`. The types are those of `CAMetalLayer` and `MTLDrawable`.
    unsafe {
        let superclass = layer.class().superclass().unwrap_or(class!(CAMetalLayer));
        let drawable: *mut AnyObject = msg_send![super(layer, superclass), nextDrawable];
        if let Some(drawable) = drawable.as_ref() {
            let handler = RcBlock::new(move |drawable: NonNull<AnyObject>| {
                let time: f64 = msg_send![drawable.as_ref(), presentedTime];
                let displayed = displayed_at(time, CACurrentMediaTime(), Instant::now());
                displayed_frames().extend(displayed.map(|displayed| (started, displayed)));
            });
            let _: () = msg_send![drawable, addPresentedHandler: &*handler];
        }
        drawable
    }
}

/// GPUI's view, which receives every event and talks to input methods.
///
/// Its methods must be called on the main thread, and not while GPUI is updating something.
pub struct View {
    view: Retained<NSObject>,
    window: Retained<NSObject>,
    height: f64,
}

/// A box in the window, measured from its top left.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    pub left: f64,
    pub top: f64,
    pub bottom: f64,
}

impl View {
    pub fn new(window: &Window) -> anyhow::Result<Self> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow!("the window has no handle: {error}"))?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            bail!("the window isn't an AppKit window");
        };
        // SAFETY: GPUI's handle points to its live `NSView`, and this is the main thread.
        let (view, owner) = unsafe {
            let view = Retained::retain(handle.ns_view.as_ptr().cast::<NSObject>());
            let view = view.context("the window has no view")?;
            let owner: Option<Retained<NSObject>> = msg_send![&view, window];
            (view, owner)
        };
        Ok(Self {
            view,
            window: owner.context("the view has no window")?,
            height: f32::from(window.viewport_size().height).into(),
        })
    }

    /// Makes `displayed` work for this window. GPUI doesn't say when a frame is displayed, so this
    /// asks its Metal layer.
    pub fn note_displays(&self) -> anyhow::Result<()> {
        const NAME: &std::ffi::CStr = c"PlinySelfTestLayer";
        // SAFETY: the new class has the layout of the layer's own class, and `next_drawable` has the
        // type of the method it overrides. Only the main thread uses the layer.
        unsafe {
            let layer: Option<Retained<NSObject>> = msg_send![&self.view, layer];
            let layer = layer.context("the view has no layer")?;
            let is_metal: Bool = msg_send![&layer, isKindOfClass: class!(CAMetalLayer)];
            if !is_metal.as_bool() {
                bail!("the view's layer isn't a Metal layer");
            }
            let timed = AnyClass::get(NAME).or_else(|| {
                let mut timed = ClassBuilder::new(NAME, layer.class())?;
                timed.add_method(
                    sel!(nextDrawable),
                    next_drawable as extern "C-unwind" fn(_, _) -> _,
                );
                Some(timed.register())
            });
            AnyObject::set_class(&layer, timed.context("the class wasn't made")?);
        }
        Ok(())
    }

    /// How many times a second the window's screen can change.
    pub fn refresh_rate(&self) -> Option<isize> {
        // SAFETY: the types are those of `NSWindow` and `NSScreen`.
        unsafe {
            let screen: Option<Retained<NSObject>> = msg_send![&self.window, screen];
            Some(msg_send![&screen?, maximumFramesPerSecond])
        }
    }

    /// Presses a key that types `character`. Returns when the window was given the event.
    pub fn press(&self, character: char) -> Instant {
        self.send_key(KEY_DOWN, character)
    }

    pub fn release(&self, character: char) {
        self.send_key(KEY_UP, character);
    }

    fn send_key(&self, kind: usize, character: char) -> Instant {
        let characters = NSString::from_str(&character.to_string());
        // SAFETY: the types are those of `NSEvent` and `NSWindow`.
        unsafe {
            let process: Retained<NSObject> = msg_send![class!(NSProcessInfo), processInfo];
            let uptime: f64 = msg_send![&process, systemUptime];
            let number: isize = msg_send![&self.window, windowNumber];
            let event: Retained<NSObject> = msg_send![
                class!(NSEvent),
                keyEventWithType: kind,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: 0_usize,
                timestamp: uptime,
                windowNumber: number,
                context: ptr::null::<AnyObject>(),
                characters: &*characters,
                charactersIgnoringModifiers: &*characters,
                isARepeat: Bool::NO,
                keyCode: key_code(character)
            ];
            let sent = Instant::now();
            let _: () = msg_send![&self.window, sendEvent: &*event];
            sent
        }
    }

    pub fn set_marked_text(&self, text: &str, selected: Range<usize>) {
        let text = NSString::from_str(text);
        // SAFETY: the types are those of `NSTextInputClient`, as they are for the methods below.
        unsafe {
            msg_send![
                &self.view,
                setMarkedText: &*text,
                selectedRange: NSRange::from(selected),
                replacementRange: NSRange::new(NOT_FOUND, 0)
            ]
        }
    }

    pub fn insert_text(&self, text: &str, replaced: Option<Range<usize>>) {
        let text = NSString::from_str(text);
        let replaced = replaced.map_or(NSRange::new(NOT_FOUND, 0), NSRange::from);
        unsafe { msg_send![&self.view, insertText: &*text, replacementRange: replaced] }
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        let range: NSRange = unsafe { msg_send![&self.view, markedRange] };
        (range.location != NOT_FOUND).then(|| range.into())
    }

    pub fn selected_range(&self) -> Range<usize> {
        let range: NSRange = unsafe { msg_send![&self.view, selectedRange] };
        range.into()
    }

    /// Where an input method would put its list of choices for a range.
    pub fn first_rect(&self, range: Range<usize>) -> Place {
        let screen: NSRect = unsafe {
            msg_send![
                &self.view,
                firstRectForCharacterRange: NSRange::from(range),
                actualRange: ptr::null_mut::<NSRange>()
            ]
        };
        self.place(screen)
    }

    fn place(&self, screen: NSRect) -> Place {
        let rect: NSRect = unsafe { msg_send![&self.window, convertRectFromScreen: screen] };
        let bottom = self.height - rect.origin.y;
        Place {
            left: rect.origin.x,
            top: bottom - rect.size.height,
            bottom,
        }
    }

    /// The keyboard layout or input method in use, such as `com.apple.keylayout.US`.
    pub fn input_source(&self) -> Option<String> {
        unsafe {
            let context: Option<Retained<NSObject>> = msg_send![&self.view, inputContext];
            let source: Option<Retained<NSString>> =
                msg_send![&context?, selectedKeyboardInputSource];
            source.map(|source| source.to_string())
        }
    }

    /// The text as a screen reader finds it. Looking for it makes GPUI start to describe the
    /// window to screen readers.
    pub fn accessible_text(&self) -> Option<AccessibleText> {
        fn search(element: &NSObject) -> Option<AccessibleText> {
            // SAFETY: everything under an accessibility element is one too.
            unsafe {
                let children: Option<Retained<NSArray<NSObject>>> =
                    msg_send![element, accessibilityChildren];
                children?.iter().find_map(|child| {
                    let role: Option<Retained<NSString>> = msg_send![&child, accessibilityRole];
                    if role.is_some_and(|role| role.to_string() == "AXTextArea") {
                        return Some(AccessibleText(child));
                    }
                    search(&child)
                })
            }
        }
        // AccessKit answers on the view's superview.
        let above: Option<Retained<NSObject>> = unsafe { msg_send![&self.view, superview] };
        above.and_then(|above| search(&above))
    }
}

/// The text of the window as a screen reader sees it. Its offsets are in UTF-16 units.
pub struct AccessibleText(Retained<NSObject>);

impl AccessibleText {
    pub fn text(&self) -> String {
        unsafe {
            let length: isize = msg_send![&self.0, accessibilityNumberOfCharacters];
            self.string(0..length.unsigned_abs())
        }
    }

    pub fn string(&self, range: Range<usize>) -> String {
        let range = NSRange::from(range);
        let string: Option<Retained<NSString>> =
            unsafe { msg_send![&self.0, accessibilityStringForRange: range] };
        string.map(|string| string.to_string()).unwrap_or_default()
    }

    pub fn selected_range(&self) -> Range<usize> {
        let range: NSRange = unsafe { msg_send![&self.0, accessibilitySelectedTextRange] };
        range.into()
    }

    /// The row that a character is on.
    pub fn row(&self, character: usize) -> Range<usize> {
        let range: NSRange = unsafe {
            let line: isize =
                msg_send![&self.0, accessibilityLineForIndex: character.cast_signed()];
            msg_send![&self.0, accessibilityRangeForLine: line]
        };
        range.into()
    }

    pub fn place(&self, range: Range<usize>, view: &View) -> Place {
        let range = NSRange::from(range);
        let screen: NSRect = unsafe { msg_send![&self.0, accessibilityFrameForRange: range] };
        view.place(screen)
    }
}

/// Keeps macOS from slowing down this process's timers, which it does to an app whose windows are
/// covered. It lasts until the process ends or the result is dropped.
pub fn stay_awake() -> Retained<NSObject> {
    /// `NSActivityUserInitiatedAllowingIdleSystemSleep` and `NSActivityLatencyCritical`.
    const OPTIONS: u64 = 0x00EF_FFFF | 0xFF_0000_0000;
    let reason = NSString::from_str("Timing how soon typed letters appear");
    // SAFETY: the types are those of `NSProcessInfo`.
    unsafe {
        let process: Retained<NSObject> = msg_send![class!(NSProcessInfo), processInfo];
        msg_send![&process, beginActivityWithOptions: OPTIONS, reason: &*reason]
    }
}

/// The key that types a lowercase letter on a US keyboard, or the space bar.
fn key_code(character: char) -> u16 {
    const LETTERS: [u16; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const SPACE: u16 = 49;
    let index = u32::from(character).wrapping_sub('a'.into());
    let code = usize::try_from(index)
        .ok()
        .and_then(|index| LETTERS.get(index));
    code.copied().unwrap_or(SPACE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_time_can_be_before_or_after_now() {
        let now = Instant::now();
        let quarter = Duration::from_millis(250);
        assert_eq!(displayed_at(99.75, 100., now), Some(now - quarter));
        assert_eq!(displayed_at(100., 100., now), Some(now));
        assert_eq!(displayed_at(100.25, 100., now), Some(now + quarter));
    }

    #[test]
    fn a_frame_without_a_display_time_was_not_displayed() {
        for presented in [0., -1., f64::NAN, f64::INFINITY] {
            assert_eq!(displayed_at(presented, 100., Instant::now()), None);
        }
    }
}
