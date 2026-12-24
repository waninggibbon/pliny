//! Lets UIKit compare GPUI's text positions and ranges.
//!
//! UIKit compares them with `isEqual:`, and GPUI 0.3.0's classes don't implement it, so two
//! objects for the same place never match. After an autocorrection, UIKit looks for the end of the
//! corrected word that way. It misses it, walks to the end of the document and underlines
//! everything it passes. In a 10,000-word draft that froze the app for about six seconds.

use std::cell::RefCell;

use objc2::ffi::class_addMethod;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{msg_send, sel};
use objc2_ui_kit::{UITextPosition, UITextRange, UIView};

thread_local! {
    /// Only the view that made a position can read it.
    static INPUT: RefCell<Option<Weak<UIView>>> = const { RefCell::new(None) };
}

/// Adds `isEqual:` and `hash` to the classes that `input` uses for positions and ranges.
pub fn install(input: &UIView) {
    INPUT.set(Some(Weak::new(input)));
    // SAFETY: GPUI's view implements `UITextInput`, which has these methods.
    let (position, range) = unsafe {
        let start: Retained<UITextPosition> = msg_send![input, beginningOfDocument];
        let range: Option<Retained<UITextRange>> =
            msg_send![input, textRangeFromPosition: &*start, toPosition: &*start];
        (start, range)
    };
    add_methods(position.class(), same_place, offset);
    if let Some(range) = range {
        add_methods(range.class(), same_range, start_offset);
    }
}

fn input() -> Option<Retained<UIView>> {
    INPUT.with_borrow(|input| input.as_ref()?.load())
}

type IsEqual = extern "C" fn(&AnyObject, Sel, *const AnyObject) -> Bool;
type Hash = extern "C" fn(&AnyObject, Sel) -> usize;

fn add_methods(class: &AnyClass, is_equal: IsEqual, hash: Hash) {
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: the functions have the signatures that the type strings give. Nothing happens if
    // the class already has the methods, which it will once GPUI adds them.
    unsafe {
        let is_equal: Imp = std::mem::transmute(is_equal);
        class_addMethod(class, sel!(isEqual:), is_equal, c"B@:@".as_ptr());
        let hash: Imp = std::mem::transmute(hash);
        class_addMethod(class, sel!(hash), hash, c"Q@:".as_ptr());
    }
}

extern "C" fn same_place(this: &AnyObject, _: Sel, other: *const AnyObject) -> Bool {
    // SAFETY: UIKit passes an object or null.
    let other = unsafe { other.as_ref() };
    let same = other.is_some_and(|other| {
        std::ptr::eq(this, other)
            || (this.class() == other.class() && distance(this, other) == Some(0))
    });
    same.into()
}

/// How far apart two positions are, or `None` if either is out of date.
fn distance(from: &AnyObject, to: &AnyObject) -> Option<isize> {
    let input = input()?;
    // SAFETY: GPUI's view implements `UITextInput`, which has these methods. It gives no range for
    // positions that it doesn't recognise.
    unsafe {
        let range: Option<Retained<UITextRange>> =
            msg_send![&input, textRangeFromPosition: from, toPosition: to];
        range.map(|_| msg_send![&input, offsetFromPosition: from, toPosition: to])
    }
}

extern "C" fn offset(this: &AnyObject, _: Sel) -> usize {
    let Some(input) = input() else {
        return 0;
    };
    // SAFETY: as in `distance`.
    let start: Retained<UITextPosition> = unsafe { msg_send![&input, beginningOfDocument] };
    let offset = distance((*start).as_ref(), this).unwrap_or(0);
    offset.unsigned_abs()
}

extern "C" fn same_range(this: &AnyObject, name: Sel, other: *const AnyObject) -> Bool {
    // SAFETY: UIKit passes an object or null.
    let Some(other) = (unsafe { other.as_ref() }) else {
        return Bool::NO;
    };
    if std::ptr::eq(this, other) {
        return Bool::YES;
    }
    if this.class() != other.class() {
        return Bool::NO;
    }
    let ((start, end), (other_start, other_end)) = (ends(this), ends(other));
    let same = same_place(&start, name, &raw const *other_start).as_bool()
        && same_place(&end, name, &raw const *other_end).as_bool();
    same.into()
}

extern "C" fn start_offset(this: &AnyObject, name: Sel) -> usize {
    offset(&ends(this).0, name)
}

fn ends(range: &AnyObject) -> (Retained<AnyObject>, Retained<AnyObject>) {
    // SAFETY: only called on `UITextRange` objects, which have these methods.
    unsafe { (msg_send![range, start], msg_send![range, end]) }
}
