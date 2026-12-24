//! Connects Apple's text selection to GPUI's hidden text input view.
//!
//! GPUI 0.3.0 implements `UITextInput` on a private view called `GPUITextInputView`, which is
//! enough for the keyboard. It has no `UITextInteraction`, so there are no selection handles, no
//! magnifier and no edit menu. [`SystemText::attach`] finds that view and adds one.

use std::cell::{Cell, OnceCell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::Window;
use objc2::ffi::{class_addMethod, class_replaceMethod};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSObject;
use objc2_ui_kit::{
    UIColor, UIEditMenuConfiguration, UIEditMenuInteraction, UIEditMenuInteractionAnimating,
    UIEditMenuInteractionDelegate, UIGestureRecognizer, UIGestureRecognizerState, UIResponder,
    UITextInputDelegate, UITextInteraction, UITextInteractionDelegate, UITextInteractionMode,
    UITextSelectionDisplayInteraction, UIView,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::cursor_menu::CursorMenu;

/// What the edit menu can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditCommand {
    Cut,
    Copy,
    Paste,
    Select,
    SelectAll,
}

type SetSelection = unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject);
type Commands = Box<dyn Fn(EditCommand)>;

/// What the text interaction needs from the editor. UIKit calls these from its own event handling,
/// never during a GPUI update.
pub trait TextArea {
    /// Whether a point in the window is over the text.
    fn is_text(&self, x: f32, y: f32) -> bool;
    /// A touch on the text is about to do something there.
    fn will_touch(&self, x: f32, y: f32);
    fn run(&self, command: EditCommand);
    /// Where the finger on a selection handle is, or nothing once it has let go.
    fn handle_dragged(&self, finger: Option<(f32, f32)>);
    /// Runs something after a while, outside any GPUI update.
    fn later(&self, delay: Duration, run: Box<dyn FnOnce()>);
    /// The row of text on one side of a place. Offsets count UTF-16 units.
    fn row_beside(&self, offset: usize, before: bool) -> Option<Row>;
}

/// One row of text as wrapped on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Up to where the next row starts, so that rows leave no gaps.
    pub range: Range<usize>,
    /// Where the row's text ends, which is before its line break.
    pub text_end: usize,
}

struct DelegateState {
    area: Rc<dyn TextArea>,
    input: Retained<UIView>,
    /// Where the last gesture asked to begin.
    point: Cell<CGPoint>,
    menu: OnceCell<Rc<CursorMenu>>,
}

/// How long after a touch UIKit can still move the cursor because of it.
const SETTLES: Duration = Duration::from_millis(50);

thread_local! {
    /// Methods added to GPUI's class can't carry state of their own.
    static COMMANDS: RefCell<Option<Commands>> = RefCell::default();
    static SET_SELECTION: Cell<Option<SetSelection>> = const { Cell::new(None) };
    /// Whether a touch on the text is moving the selection. Handles have a gesture of their own.
    static TOUCHING: Cell<bool> = const { Cell::new(false) };
    static TOUCHES: Cell<usize> = const { Cell::new(0) };
    static HANDLES: RefCell<Option<Retained<UIGestureRecognizer>>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "PlinyTextInteractionDelegate"]
    #[ivars = DelegateState]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UITextInteractionDelegate for Delegate {
        #[unsafe(method(interactionShouldBegin:atPoint:))]
        fn should_begin(&self, _: &UITextInteraction, point: CGPoint) -> bool {
            let state = self.ivars();
            state.point.set(point);
            let begins = state.area.is_text(point.x as f32, point.y as f32);
            trace(format_args!(
                "interactionShouldBegin {:.0},{:.0}: {begins}",
                point.x, point.y
            ));
            begins
        }

        #[unsafe(method(interactionWillBegin:))]
        fn will_begin(&self, _: &UITextInteraction) {
            trace(format_args!("interactionWillBegin"));
            let state = self.ivars();
            if let Some(menu) = state.menu.get() {
                menu.touch_began(&state.input);
            }
            let point = state.point.get();
            state.area.will_touch(point.x as f32, point.y as f32);
            TOUCHING.set(true);
            TOUCHES.set(TOUCHES.get() + 1);
        }

        #[unsafe(method(interactionDidEnd:))]
        fn did_end(&self, _: &UITextInteraction) {
            trace(format_args!("interactionDidEnd"));
            let state = self.ivars();
            // UIKit may still move the cursor to the end of a tapped word.
            let touch = TOUCHES.get();
            let settle = move || {
                if TOUCHES.get() == touch {
                    TOUCHING.set(false);
                }
            };
            state.area.later(SETTLES, Box::new(settle));
            if let Some(menu) = state.menu.get() {
                menu.touch_ended(&state.input, &*state.area);
            }
        }
    }

    unsafe impl UIEditMenuInteractionDelegate for Delegate {
        #[unsafe(method(editMenuInteraction:targetRectForConfiguration:))]
        fn target(&self, _: &UIEditMenuInteraction, _: &UIEditMenuConfiguration) -> CGRect {
            let state = self.ivars();
            let menu = state.menu.get();
            menu.and_then(|menu| menu.cursor_box(&state.input))
                .unwrap_or_default()
        }

        #[unsafe(method(editMenuInteraction:willDismissMenuForConfiguration:animator:))]
        fn will_dismiss(
            &self,
            _: &UIEditMenuInteraction,
            _: &UIEditMenuConfiguration,
            _: &ProtocolObject<dyn UIEditMenuInteractionAnimating>,
        ) {
            if let Some(menu) = self.ivars().menu.get() {
                menu.was_dismissed();
            }
        }
    }

    impl Delegate {
        #[unsafe(method(handleDragged:))]
        fn handle_dragged(&self, gesture: &UIGestureRecognizer) {
            let state = self.ivars();
            let point = gesture.locationInView(Some(&state.input));
            let is_dragging = matches!(
                gesture.state(),
                UIGestureRecognizerState::Began | UIGestureRecognizerState::Changed
            );
            let finger = is_dragging.then_some((point.x as f32, point.y as f32));
            state.area.handle_dragged(finger);
        }
    }
);

/// Apple's selection handles, magnifier and edit menu, attached to one window.
pub struct SystemText {
    input: Retained<UIView>,
    /// Only the part of `input` that this covers is shown.
    mask: Retained<UIView>,
    /// UIKit holds its delegate weakly.
    delegate: Retained<Delegate>,
}

impl SystemText {
    pub fn attach(window: &Window, area: Rc<dyn TextArea>) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::UiKit(handle) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI's handle points to its live `UIView`, and we are on the main thread.
        let surface = unsafe { Retained::retain(handle.ui_view.as_ptr().cast::<UIView>())? };
        let input = surface
            .subviews()
            .iter()
            .find(|view| view.class().name() == c"GPUITextInputView")?;

        let commands = area.clone();
        COMMANDS.set(Some(Box::new(move |command| commands.run(command))));
        add_edit_commands(input.class());
        stand_for_itself(input.class());
        super::tokenizer::install(&input, area.clone());
        report_touch_selections(input.class());
        super::equality::install(&input);

        let delegate = Delegate::alloc(main_thread).set_ivars(DelegateState {
            area,
            input: input.clone(),
            point: Cell::new(CGPoint::ZERO),
            menu: OnceCell::new(),
        });
        // SAFETY: `NSObject`'s `init` has this signature.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        let menu = UIEditMenuInteraction::initWithDelegate(
            UIEditMenuInteraction::alloc(main_thread),
            Some(ProtocolObject::from_ref(&*delegate)),
        );
        delegate
            .ivars()
            .menu
            .get_or_init(|| Rc::new(CursorMenu::new(menu.clone())));
        let interaction =
            UITextInteraction::textInteractionForMode(UITextInteractionMode::Editable, main_thread);
        interaction.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let responder: &UIResponder = &input;
        // SAFETY: GPUI's view implements `UITextInput`.
        unsafe { interaction.setTextInput(Some(responder)) };
        // GPUI hides this view, one point in size and nearly transparent, and tells UIKit that the
        // text belongs to its parent. UIKit then puts the interaction on the parent, where it never
        // wakes up, because the parent never has the keyboard. So this view stands for itself and
        // covers the text; see `text_moved`. Touches that UIKit doesn't want still reach GPUI,
        // because the parent is this view's next responder.
        input.setClipsToBounds(true);
        let mask = UIView::new(main_thread);
        mask.setBackgroundColor(Some(&UIColor::blackColor()));
        input.setMaskView(Some(&mask));
        input.setAlpha(1.0);
        input.addInteraction(ProtocolObject::from_ref(&*interaction));
        input.addInteraction(ProtocolObject::from_ref(&*menu));
        // Without this, GPUI scrolls a little before UIKit claims a drag that starts on a handle.
        // UIKit gives its handle gesture this name but doesn't document it.
        for gesture in input.gestureRecognizers().iter().flatten() {
            let name = gesture.name().map(|name| name.to_string());
            if name.as_deref() == Some("UITextInteractionNameRangeAdjustment") {
                gesture.setDelaysTouchesBegan(true);
                // SAFETY: the delegate has this method, and `SystemText` keeps it alive.
                unsafe { gesture.addTarget_action(&delegate, sel!(handleDragged:)) };
                HANDLES.set(Some(gesture));
            }
        }
        Some(Self {
            input,
            mask,
            delegate,
        })
    }

    /// GPUI's view, for the self-test to call.
    pub fn input(&self) -> Retained<UIView> {
        self.input.clone()
    }

    pub fn has_keyboard(&self) -> bool {
        self.input.isFirstResponder()
    }

    /// Call when text on screen has moved without UIKit causing it. `area` is the part of the
    /// window that shows text, and `scrolled` is how far it went up. UIKit may ask for the new positions at once, and GPUI can't answer
    /// during an update, so don't call this from one.
    pub fn text_moved(&self, area: CGRect, scrolled: f64) {
        // The view starts at the window's corner, so that they share coordinates. UIKit keeps a
        // dragged handle inside the view as if its bounds started at zero, so they have to.
        let frame = CGRect::new(CGPoint::ZERO, CGSize::new(area.max().x, area.max().y));
        if self.input.frame() != frame {
            self.input.setFrame(frame);
        }
        // UIKit draws over everything of GPUI's. This keeps the handles off the bar at the top.
        if self.mask.frame() != area {
            self.mask.setFrame(area);
        }
        for interaction in self.input.interactions() {
            let interaction: &AnyObject = (*interaction).as_ref();
            if let Some(display) = interaction.downcast_ref::<UITextSelectionDisplayInteraction>() {
                // The touch that brings up the keyboard comes too early to do this itself.
                display.setActivated(self.has_keyboard());
                display.setNeedsSelectionUpdate();
            }
            // A scroll view would do this. The menu doesn't come back when scrolling stops.
            if scrolled != 0.0
                && let Some(menu) = interaction.downcast_ref::<UIEditMenuInteraction>()
            {
                menu.dismissMenu();
            }
        }
        if let Some(menu) = self.delegate.ivars().menu.get() {
            // UIKit does this for its own menu.
            menu.interaction().dismissMenu();
        }
        if scrolled != 0.0 {
            self.move_underlines(-scrolled);
        }
    }

    /// Moves the lines that UIKit draws under corrected words. It draws them once and expects a
    /// scroll view to carry them. The name of the view they are in isn't documented.
    fn move_underlines(&self, by: f64) {
        for view in self.input.subviews() {
            if view.class().name() != c"_UITextUnderlineView" {
                continue;
            }
            for line in view.subviews() {
                let mut center = line.center();
                center.y += by;
                line.setCenter(center);
            }
        }
    }
}

/// Makes `textInputView` return the view it is called on.
fn stand_for_itself(class: &AnyClass) {
    extern "C" fn text_input_view(view: &AnyObject, _: Sel) -> *const AnyObject {
        view
    }
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: the function has the signature that the type string gives, and the view that it
    // returns outlives the call.
    unsafe {
        let function: Imp = std::mem::transmute(text_input_view as extern "C" fn(_, _) -> _);
        class_replaceMethod(class, sel!(textInputView), function, c"@@:".as_ptr());
    }
}

/// Tells the keyboard before and after a touch moves the selection, or it goes on suggesting words
/// for the old place.
///
/// `UITextInteraction` leaves this to the view. GPUI only does it for its own changes, and sends
/// both messages after the change. That is too late, because the keyboard answers the first by
/// finishing the word being typed and collapsing the selection.
fn report_touch_selections(class: &AnyClass) {
    extern "C-unwind" fn set_selection(view: &AnyObject, name: Sel, range: *mut AnyObject) {
        let Some(original) = SET_SELECTION.get() else {
            return;
        };
        // The keyboard moves the selection too, and must not hear about that.
        let touching = TOUCHING.get()
            || HANDLES.with_borrow(|handles| {
                handles
                    .as_ref()
                    .is_some_and(|h| h.state() != UIGestureRecognizerState::Possible)
            });
        // SAFETY: the view is a `UITextInput`, so it has a delegate or nil that takes these
        // messages, and `original` came from this method.
        unsafe {
            let keyboard: Option<Retained<ProtocolObject<dyn UITextInputDelegate>>> =
                msg_send![view, inputDelegate];
            let keyboard = keyboard.filter(|_| touching);
            if let Some(keyboard) = &keyboard {
                // Its answer can move the selection, which comes back here.
                let handles = HANDLES.take();
                let touching = TOUCHING.replace(false);
                let _: () = msg_send![&**keyboard, selectionWillChange: view];
                TOUCHING.set(touching);
                HANDLES.set(handles);
            }
            original(view, name, range);
            if let Some(keyboard) = &keyboard {
                let _: () = msg_send![&**keyboard, selectionDidChange: view];
            }
        }
    }
    if SET_SELECTION.get().is_some() {
        return;
    }
    let name = sel!(setSelectedTextRange:);
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: both functions have the signature that the type string gives.
    unsafe {
        let function: Imp = std::mem::transmute(set_selection as SetSelection);
        let original = class_replaceMethod(class, name, function, c"v@:@".as_ptr());
        SET_SELECTION
            .set(original.map(|original| std::mem::transmute::<Imp, SetSelection>(original)));
    }
}

/// Gives GPUI's view the actions that UIKit's edit menu looks for along the responder chain.
fn add_edit_commands(class: &AnyClass) {
    fn run(command: EditCommand) {
        trace(format_args!("edit menu: {command:?}"));
        COMMANDS.with_borrow(|commands| {
            if let Some(run) = commands {
                run(command);
            }
        });
    }
    extern "C" fn cut(_: &AnyObject, _: Sel, _: *mut AnyObject) {
        run(EditCommand::Cut);
    }
    extern "C" fn copy(_: &AnyObject, _: Sel, _: *mut AnyObject) {
        run(EditCommand::Copy);
    }
    extern "C" fn paste(_: &AnyObject, _: Sel, _: *mut AnyObject) {
        run(EditCommand::Paste);
    }
    extern "C" fn select(_: &AnyObject, _: Sel, _: *mut AnyObject) {
        run(EditCommand::Select);
    }
    extern "C" fn select_all(_: &AnyObject, _: Sel, _: *mut AnyObject) {
        run(EditCommand::SelectAll);
    }
    extern "C" fn can_perform(
        view: &AnyObject,
        _: Sel,
        action: Sel,
        sender: *mut AnyObject,
    ) -> Bool {
        // SAFETY: GPUI's view implements `UITextInput`, which has both of these.
        let (has_selection, has_text) = unsafe {
            let range: Option<Retained<NSObject>> = msg_send![view, selectedTextRange];
            let is_empty = range.is_none_or(|range| msg_send![&range, isEmpty]);
            let has_text: bool = msg_send![view, hasText];
            (!is_empty, has_text)
        };
        let can = if action == sel!(cut:) || action == sel!(copy:) {
            has_selection
        } else if action == sel!(paste:) {
            super::cursor_menu::asked_to_paste();
            trace(format_args!("can paste?"));
            // SAFETY: a class method that takes nothing. `hasStrings` doesn't read the clipboard,
            // so iOS shows no paste notice.
            unsafe {
                let board: Retained<NSObject> =
                    msg_send![objc2::class!(UIPasteboard), generalPasteboard];
                msg_send![&board, hasStrings]
            }
        } else if action == sel!(select:) || action == sel!(selectAll:) {
            has_text && !has_selection
        } else {
            // Look Up, Translate, Share and the like belong to UIKit.
            // SAFETY: GPUI's view is a `UIView`, which has this method.
            unsafe {
                msg_send![
                    super(view, UIView::class()),
                    canPerformAction: action,
                    withSender: sender
                ]
            }
        };
        can.into()
    }

    type Action = extern "C" fn(&AnyObject, Sel, *mut AnyObject);
    let actions: [(Sel, Action); 5] = [
        (sel!(cut:), cut),
        (sel!(copy:), copy),
        (sel!(paste:), paste),
        (sel!(select:), select),
        (sel!(selectAll:), select_all),
    ];
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: each function has the signature that its type string gives. Nothing happens if the
    // class already has the method, which it will if GPUI adds an edit menu.
    unsafe {
        for (name, action) in actions {
            let action: Imp = std::mem::transmute(action);
            class_addMethod(class, name, action, c"v@:@".as_ptr());
        }
        let can_perform: Imp = std::mem::transmute(can_perform as extern "C" fn(_, _, _, _) -> _);
        let name = sel!(canPerformAction:withSender:);
        class_addMethod(class, name, can_perform, c"B@::@".as_ptr());
    }
}

/// Prints a line when the app was started with `PLINY_TRACE` set.
pub fn trace(message: std::fmt::Arguments) {
    thread_local! {
        static ENABLED: bool = std::env::var_os("PLINY_TRACE").is_some();
    }
    if ENABLED.with(|enabled| *enabled) {
        eprintln!("{message}");
    }
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        eprintln!("{}: {}", record.level(), record.args());
    }

    fn flush(&self) {}
}

/// Prints GPUI's own warnings along with [`trace`]'s lines.
pub fn start_log() {
    if std::env::var_os("PLINY_TRACE").is_some() && log::set_logger(&Logger).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}
