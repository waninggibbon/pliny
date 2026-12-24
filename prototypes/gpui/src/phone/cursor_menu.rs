//! Opens the edit menu on the cursor when UIKit doesn't.
//!
//! In Apple's text views, tapping the cursor opens a menu with Paste. In GPUI's, UIKit looks for
//! other spellings of a tapped word first and opens nothing if there are none. So after each tap
//! that left the cursor where it was, this waits to see whether UIKit is opening its menu, and
//! opens one with the same commands if not.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::{MainThreadOnly, msg_send};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::NSObject;
use objc2_ui_kit::{UIEditMenuConfiguration, UIEditMenuInteraction, UIView};

use super::native::TextArea;

/// UIKit reports one tap as up to three interactions in a row.
const SAME_TOUCH: Duration = Duration::from_millis(400);
/// Leaves time for a second tap, and for UIKit to ask what its own menu can show.
const PATIENCE: Duration = Duration::from_millis(450);

thread_local! {
    /// When UIKit last asked whether it can offer to paste, which it does to fill a menu.
    static ASKED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Call when UIKit asks whether the text can take a paste.
pub fn asked_to_paste() {
    ASKED.set(Some(Instant::now()));
}

pub struct CursorMenu {
    interaction: Retained<UIEditMenuInteraction>,
    /// The cursor before the touch, or nothing if there was a selection.
    before: RefCell<Option<Retained<NSObject>>>,
    began: Cell<Option<Instant>>,
    last: Cell<Option<Instant>>,
    dismissed: Cell<Option<Instant>>,
}

impl CursorMenu {
    pub fn new(interaction: Retained<UIEditMenuInteraction>) -> Self {
        Self {
            interaction,
            before: RefCell::default(),
            began: Cell::default(),
            last: Cell::default(),
            dismissed: Cell::default(),
        }
    }

    pub fn interaction(&self) -> &UIEditMenuInteraction {
        &self.interaction
    }

    /// Call when a touch begins, before it can move the cursor.
    pub fn touch_began(&self, input: &UIView) {
        let now = Instant::now();
        let last = self.last.replace(Some(now));
        if last.is_none_or(|last| now - last > SAME_TOUCH) {
            self.began.set(Some(now));
            self.before.replace(cursor(input));
        }
    }

    pub fn touch_ended(self: &Rc<Self>, input: &Retained<UIView>, area: &dyn TextArea) {
        let ended = Some(Instant::now());
        self.last.set(ended);
        let (this, input) = (self.clone(), input.clone());
        let open = move || {
            // Otherwise another touch has begun since.
            if this.last.get() == ended && !this.is_handled() {
                this.open(&input);
            }
        };
        area.later(PATIENCE, Box::new(open));
    }

    /// Whether UIKit is showing a menu for this touch, or the touch closed ours.
    fn is_handled(&self) -> bool {
        let began = self.began.get();
        ASKED.get() >= began || self.dismissed.get() >= began.map(|began| began - SAME_TOUCH)
    }

    fn open(&self, input: &UIView) {
        let Some(range) = cursor(input) else {
            return;
        };
        // SAFETY: GPUI's view implements `UITextInput`, which has these methods, and `range` came
        // from it. The configuration needs no identifier, and its point
        // goes unused because the delegate gives `cursor_box`.
        unsafe {
            let before = self.before.borrow();
            let is_same = before
                .as_ref()
                .is_some_and(|before| msg_send![before, isEqual: &*range]);
            if !is_same {
                return;
            }
            let configuration = UIEditMenuConfiguration::configurationWithIdentifier_sourcePoint(
                None,
                CGPoint::ZERO,
                input.mtm(),
            );
            super::native::trace(format_args!("opening our own menu"));
            self.interaction
                .presentEditMenuWithConfiguration(&configuration);
        }
    }

    /// What the menu goes above or below.
    pub fn cursor_box(&self, input: &UIView) -> Option<CGRect> {
        let range = cursor(input)?;
        // SAFETY: as in `open`.
        unsafe {
            let start: Retained<NSObject> = msg_send![&range, start];
            Some(msg_send![input, caretRectForPosition: &*start])
        }
    }

    pub fn was_dismissed(&self) {
        self.dismissed.set(Some(Instant::now()));
    }
}

/// The selected range if it is empty.
fn cursor(input: &UIView) -> Option<Retained<NSObject>> {
    // SAFETY: GPUI's view implements `UITextInput`, which has this method, and it returns a
    // `UITextRange`.
    unsafe {
        let range: Option<Retained<NSObject>> = msg_send![input, selectedTextRange];
        range.filter(|range| msg_send![range, isEmpty])
    }
}
