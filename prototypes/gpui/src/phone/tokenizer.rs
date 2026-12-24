//! Tells UIKit where rows of text start and end.
//!
//! GPUI gives UIKit a plain `UITextInputStringTokenizer`, which doesn't know how the text wraps.
//! Apple asks apps to subclass it for that. Without one, a tap past the end of a line puts the
//! cursor at the start of the next paragraph, because UIKit doesn't see that the line ends there.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::ffi::class_replaceMethod;
use objc2::rc::{Allocated, Retained, Weak};
use objc2::runtime::{AnyObject, Imp, NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_ui_kit::{
    UIResponder, UITextGranularity, UITextInputStringTokenizer, UITextInputTokenizer,
    UITextPosition, UITextRange, UITextStorageDirection, UIView,
};

use super::native::{Row, TextArea};

struct State {
    input: Weak<UIView>,
    area: Rc<dyn TextArea>,
}

thread_local! {
    static TOKENIZER: RefCell<Option<Retained<Tokenizer>>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: Apple documents this class as made for subclassing, and we don't implement `Drop`.
    #[unsafe(super = UITextInputStringTokenizer)]
    #[thread_kind = MainThreadOnly]
    #[name = "PlinyTokenizer"]
    #[ivars = State]
    struct Tokenizer;

    unsafe impl NSObjectProtocol for Tokenizer {}

    unsafe impl UITextInputTokenizer for Tokenizer {
        #[unsafe(method_id(rangeEnclosingPosition:withGranularity:inDirection:))]
        fn enclosing(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: isize,
        ) -> Option<Retained<UITextRange>> {
            self.range_enclosing(position, granularity, direction)
        }

        #[unsafe(method(isPosition:atBoundary:inDirection:))]
        fn at_boundary(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: isize,
        ) -> bool {
            if granularity != UITextGranularity::Line {
                // SAFETY: the superclass has this method.
                return unsafe {
                    msg_send![
                        super(self),
                        isPosition: position,
                        atBoundary: granularity,
                        inDirection: direction
                    ]
                };
            }
            let offset = self.offset(position);
            let area = &self.ivars().area;
            if is_backward(direction) {
                area.row_beside(offset, false)
                    .is_none_or(|row| row.range.start == offset)
            } else {
                area.row_beside(offset, true)
                    .is_some_and(|row| offset == row.range.end || offset == row.text_end)
                    || area
                        .row_beside(offset, false)
                        .is_none_or(|row| row.text_end == offset)
            }
        }

        #[unsafe(method_id(positionFromPosition:toBoundary:inDirection:))]
        fn to_boundary(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: isize,
        ) -> Option<Retained<UITextPosition>> {
            self.boundary_from(position, granularity, direction)
        }

        #[unsafe(method(isPosition:withinTextUnit:inDirection:))]
        fn within(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: isize,
        ) -> bool {
            if granularity != UITextGranularity::Line {
                // SAFETY: the superclass has this method.
                return unsafe {
                    msg_send![
                        super(self),
                        isPosition: position,
                        withinTextUnit: granularity,
                        inDirection: direction
                    ]
                };
            }
            self.row(position, direction).is_some()
        }
    }
);

impl Tokenizer {
    fn range_enclosing(
        &self,
        position: &UITextPosition,
        granularity: UITextGranularity,
        direction: isize,
    ) -> Option<Retained<UITextRange>> {
        if granularity != UITextGranularity::Line {
            // SAFETY: the superclass has this method.
            let range: Option<Retained<UITextRange>> = unsafe {
                msg_send![
                    super(self),
                    rangeEnclosingPosition: position,
                    withGranularity: granularity,
                    inDirection: direction
                ]
            };
            return range;
        }
        let row = self.row(position, direction)?;
        let (start, end) = (
            self.position(row.range.start)?,
            self.position(row.range.end)?,
        );
        let input = self.ivars().input.load()?;
        // SAFETY: GPUI's view implements `UITextInput`, which has this method.
        unsafe { msg_send![&input, textRangeFromPosition: &*start, toPosition: &*end] }
    }

    fn boundary_from(
        &self,
        position: &UITextPosition,
        granularity: UITextGranularity,
        direction: isize,
    ) -> Option<Retained<UITextPosition>> {
        if granularity != UITextGranularity::Line {
            // SAFETY: the superclass has this method.
            return unsafe {
                msg_send![
                    super(self),
                    positionFromPosition: position,
                    toBoundary: granularity,
                    inDirection: direction
                ]
            };
        }
        let row = self.row(position, direction)?;
        self.position(if is_backward(direction) {
            row.range.start
        } else {
            row.text_end
        })
    }

    fn offset(&self, position: &UITextPosition) -> usize {
        let Some(input) = self.ivars().input.load() else {
            return 0;
        };
        // SAFETY: GPUI's view implements `UITextInput`, which has these methods.
        let offset: isize = unsafe {
            let start: Retained<UITextPosition> = msg_send![&input, beginningOfDocument];
            msg_send![&input, offsetFromPosition: &*start, toPosition: position]
        };
        offset.try_into().unwrap_or(0)
    }

    fn position(&self, offset: usize) -> Option<Retained<UITextPosition>> {
        let input = self.ivars().input.load()?;
        let offset = isize::try_from(offset).ok()?;
        // SAFETY: as above.
        unsafe {
            let start: Retained<UITextPosition> = msg_send![&input, beginningOfDocument];
            msg_send![&input, positionFromPosition: &*start, offset: offset]
        }
    }

    fn row(&self, position: &UITextPosition, direction: isize) -> Option<Row> {
        let area = &self.ivars().area;
        area.row_beside(self.offset(position), is_backward(direction))
    }
}

fn is_backward(direction: isize) -> bool {
    // Left and up, from `UITextLayoutDirection`, share the parameter with storage directions.
    direction == UITextStorageDirection::Backward.0 || direction == 3 || direction == 4
}

/// Makes GPUI's view hand out a [`Tokenizer`].
pub fn install(input: &UIView, area: Rc<dyn TextArea>) {
    extern "C" fn tokenizer(_: &AnyObject, _: Sel) -> *const AnyObject {
        TOKENIZER.with_borrow(|tokenizer| {
            let tokenizer = tokenizer.as_ref();
            tokenizer.map_or(std::ptr::null(), |t| Retained::as_ptr(t).cast())
        })
    }
    let state = State {
        input: Weak::new(input),
        area,
    };
    let this: Allocated<Tokenizer> = Tokenizer::alloc(input.mtm());
    let this = this.set_ivars(state);
    let responder: &UIResponder = input;
    // SAFETY: GPUI's view implements `UITextInput`.
    let this = unsafe { msg_send![super(this), initWithTextInput: responder] };
    TOKENIZER.set(Some(this));
    let class = std::ptr::from_ref(input.class()).cast_mut();
    // SAFETY: the function has the signature that the type string gives, and the thread-local
    // keeps the tokenizer alive.
    unsafe {
        let function: Imp = std::mem::transmute(tokenizer as extern "C" fn(_, _) -> _);
        class_replaceMethod(class, sel!(tokenizer), function, c"@@:".as_ptr());
    }
}
