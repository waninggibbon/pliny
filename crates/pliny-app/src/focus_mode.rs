use std::{
    mem,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, ClickEvent, Context, DispatchPhase, InteractiveElement as _, IntoElement,
    KeyBinding, ModifiersChangedEvent, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Role, StatefulInteractiveElement as _, Styled as _, Task,
    Window, accesskit::Toggled, actions, canvas, div, ease_in_out, prelude::FluentBuilder as _, px,
};
use pliny_editor::Reach;

use crate::{
    controls::{Icon, control, shortcut, tooltip, with_focus, with_pointer},
    draft_window::{DraftWindow, SidebarPlace},
    open_draft::log,
    view_options::BUTTON_KEY_CONTEXT,
};

/// The draft's side of the window has this in focus mode.
pub(crate) const KEY_CONTEXT: &str = "FocusMode";

actions!(focus_mode, [EnterOrLeaveFocusMode, LeaveFocusMode]);

/// Call this before the keys of the menus, the options and the selection bar are added, because
/// the later of two bindings wins, and Esc closes those first.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-shift-f", EnterOrLeaveFocusMode, None),
        KeyBinding::new("escape", LeaveFocusMode, Some("FocusMode > Editor")),
    ]);
}

/// Whether the window shows only the text, and what brings its tools back.
pub(crate) struct FocusMode {
    /// Nothing outside focus mode.
    tools: Option<FadingTools>,
    /// Hides the tools once nothing has used them for a while.
    idling: Option<Task<()>>,
    /// Shows the tools once a modifier key has been down for a while without another key.
    waiting: Option<Task<()>>,
    /// Where the mouse is, as long as it has moved in focus mode and hasn't left the window.
    pointer: Option<Point<Pixels>>,
    /// Where the mouse was when it last counted as moved. Every key press starts this again, so
    /// that a desk that shakes a little never adds up to a movement.
    resting_place: Option<Point<Pixels>>,
    /// Whether the editor is about to say that a tool changed the text, which isn't typing.
    pub is_using_tool: bool,
    has_system_buttons: bool,
}

struct FadingTools {
    are_shown: bool,
    /// How opaque they were when they started to come or go.
    from: f32,
    since: Instant,
    last_use: Instant,
}

impl FadingTools {
    fn opacity(&self, fade: Duration, cx: &App) -> f32 {
        let to = if self.are_shown { 1. } else { 0. };
        if !self.is_fading(fade, cx) {
            return to;
        }
        let elapsed = cx.background_executor().now() - self.since;
        let part = elapsed.as_secs_f32() / fade.as_secs_f32();
        self.from + (to - self.from) * ease_in_out(part)
    }

    fn is_fading(&self, fade: Duration, cx: &App) -> bool {
        !cx.reduce_motion() && cx.background_executor().now() - self.since < fade
    }
}

impl FocusMode {
    pub fn new() -> Self {
        Self {
            tools: None,
            idling: None,
            waiting: None,
            pointer: None,
            resting_place: None,
            is_using_tool: false,
            has_system_buttons: true,
        }
    }

    pub fn is_on(&self) -> bool {
        self.tools.is_some()
    }

    pub fn key_pressed(&mut self) {
        self.waiting = None;
        self.resting_place = None;
        self.is_using_tool = false;
    }
}

impl DraftWindow {
    pub fn enter_or_leave_focus_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.focus_editor(window, cx);
        if self.focus_mode.is_on() {
            self.leave_focus_mode(cx);
            return;
        }
        self.hold_row(cx);
        let now = cx.background_executor().now();
        self.focus_mode.tools = Some(FadingTools {
            are_shown: true,
            from: 1.,
            since: now,
            last_use: now,
        });
        self.focus_mode.pointer = None;
        self.focus_mode.resting_place = None;
        self.show_tools(window, cx);
        cx.notify();
    }

    pub fn leave_focus_mode(&mut self, cx: &mut Context<Self>) {
        self.hold_row(cx);
        self.focus_mode.tools = None;
        self.focus_mode.idling = None;
        self.focus_mode.waiting = None;
        cx.notify();
    }

    pub fn leave_from_text(&mut self, _: &LeaveFocusMode, _: &mut Window, cx: &mut Context<Self>) {
        if self.editor(cx).read(cx).is_composing() {
            cx.propagate();
        } else {
            self.leave_focus_mode(cx);
        }
    }

    /// The text can wrap at other words once the sidebar comes or goes.
    fn hold_row(&self, cx: &mut Context<Self>) {
        self.editor(cx).update(cx, |editor, _| editor.hold_row());
    }

    /// How opaque the tools are, from 0 to 1.
    pub fn tools_opacity(&self, cx: &App) -> f32 {
        let tools = self.focus_mode.tools.as_ref();
        tools.map_or(1., |tools| tools.opacity(self.tokens.fade, cx))
    }

    /// Shows the tools in focus mode, until they aren't used for a while or the writer types.
    pub fn show_tools(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.fade_tools(true, cx);
        let Some(tools) = &mut self.focus_mode.tools else {
            return;
        };
        tools.last_use = cx.background_executor().now();
        if self.focus_mode.idling.is_some() {
            return;
        }
        let pause = self.tokens.tools_pause;
        self.focus_mode.idling = Some(cx.spawn_in(window, async move |this, cx| {
            let mut left = pause;
            while !left.is_zero() {
                cx.background_executor().timer(left).await;
                match this.update_in(cx, |this, window, cx| this.time_to_hide(window, cx)) {
                    Ok(time) => left = time,
                    Err(error) => return log(Err::<(), _>(error)),
                }
            }
        }));
    }

    /// How long the tools still show. If that's no time at all, this hides them.
    fn time_to_hide(&mut self, window: &Window, cx: &mut Context<Self>) -> Duration {
        let now = cx.background_executor().now();
        let are_in_use = self.are_tools_in_use(window, cx);
        let Some(tools) = &mut self.focus_mode.tools else {
            return Duration::ZERO;
        };
        if are_in_use {
            tools.last_use = now;
        }
        let left = self.tokens.tools_pause.saturating_sub(now - tools.last_use);
        if left.is_zero() {
            self.focus_mode.idling = None;
            self.fade_tools(false, cx);
        }
        left
    }

    /// With a screen reader, its own cursor can be on a tool, and nothing says so. Only typing
    /// hides the tools then.
    fn are_tools_in_use(&self, window: &Window, cx: &App) -> bool {
        let tokens = &self.tokens;
        let bottom = window.viewport_size().height - tokens.bottom_row_height;
        let is_over_tools =
            |place: Point<Pixels>| place.y < tokens.tools_height || place.y > bottom;
        self.tools.has_open_menu()
            || self.view_options.is_open()
            || !self.is_in_editor(window, cx)
            || self.focus_mode.pointer.is_some_and(is_over_tools)
            || window.is_a11y_active()
    }

    fn fade_tools(&mut self, are_shown: bool, cx: &mut Context<Self>) {
        let from = self.tools_opacity(cx);
        let now = cx.background_executor().now();
        if let Some(tools) = &mut self.focus_mode.tools
            && tools.are_shown != are_shown
        {
            *tools = FadingTools {
                are_shown,
                from,
                since: now,
                ..*tools
            };
            cx.notify();
        }
    }

    /// Hides the tools as soon as the writer types, wherever the mouse is. The system hides the
    /// mouse pointer then too.
    pub fn text_typed(&mut self, window: &Window, cx: &mut Context<Self>) {
        if mem::take(&mut self.focus_mode.is_using_tool) || !self.is_in_editor(window, cx) {
            return;
        }
        self.focus_mode.idling = None;
        self.fade_tools(false, cx);
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        self.focus_mode.pointer = Some(event.position);
        let resting_place = self.focus_mode.resting_place.get_or_insert(event.position);
        let distance = (event.position - *resting_place).magnitude() as f32;
        // The writer can be selecting text that the tools would cover.
        if distance > self.tokens.mouse_tolerance.as_f32() && event.pressed_button.is_none() {
            *resting_place = event.position;
            self.show_tools(window, cx);
        }
    }

    pub fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_mode.waiting = None;
        let keys = event.modifiers;
        if !self.focus_mode.is_on() || !(keys.platform || keys.control || keys.alt) {
            return;
        }
        let pause = self.tokens.modifier_pause;
        self.focus_mode.waiting = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(pause).await;
            log(this.update_in(cx, |this, window, cx| this.show_tools(window, cx)));
        }));
    }

    /// Listens to the mouse all over the window, also where something is in front of the text.
    pub fn mouse_listener(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        self.focus_mode.is_on().then(|| {
            let this = cx.weak_entity();
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    window.on_mouse_event({
                        let this = this.clone();
                        move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                log(this.update(cx, |this, cx| {
                                    this.mouse_moved(event, window, cx);
                                }));
                            }
                        }
                    });
                    window.on_mouse_event({
                        let this = this.clone();
                        move |_: &MouseExitEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                log(this.update(cx, |this, _| this.focus_mode.pointer = None));
                            }
                        }
                    });
                    window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            log(this.update(cx, |this, _| this.focus_mode.waiting = None));
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        })
    }

    /// Gets the editor and the system ready for how opaque the tools are in this frame.
    pub fn make_room_for_text(&mut self, opacity: f32, window: &Window, cx: &mut Context<Self>) {
        let tokens = &self.tokens;
        let height = |is_free: bool, height| if is_free { height } else { px(0.) };
        let has_conflict = self.draft.read(cx).conflict().is_some();
        let has_problem = self.shown_problem(cx).is_some();
        let reach = Reach {
            above: height(opacity < 1. && !has_conflict, tokens.tools_height),
            below: height(opacity < 1. && !has_problem, tokens.bottom_row_height),
        };
        self.editor(cx)
            .update(cx, |editor, _| editor.set_reach(reach));
        // The system has its own way to show these in full screen.
        let has_system_buttons = opacity > 0. || window.is_fullscreen();
        if has_system_buttons != self.focus_mode.has_system_buttons {
            self.focus_mode.has_system_buttons = has_system_buttons;
            window.set_native_titlebar_visibility(has_system_buttons);
        }
        let tools = self.focus_mode.tools.as_ref();
        if tools.is_some_and(|tools| tools.is_fading(self.tokens.fade, cx)) {
            window.request_animation_frame();
        }
    }

    pub fn focus_button(
        &self,
        has_name: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let is_on = self.focus_mode.is_on();
        let shortcut = shortcut(&EnterOrLeaveFocusMode, window, cx);
        let hint = if is_on {
            "Bring everything back"
        } else {
            "Hide everything but the text"
        };
        let button = control("focus", tokens)
            .debug_selector(|| "focus".into())
            .key_context(BUTTON_KEY_CONTEXT)
            .role(Role::Button)
            .aria_label("Focus mode")
            .aria_toggled(if is_on { Toggled::True } else { Toggled::False })
            .when_some(shortcut.clone(), |button, shortcut| {
                button.aria_keyshortcuts(shortcut)
            })
            .justify_center()
            .gap(tokens.button_icon_gap)
            .h(tokens.tool_size)
            .w(if has_name {
                tokens.focus_button_width
            } else {
                tokens.tool_size
            })
            .when(is_on, |button| button.bg(tokens.on))
            .text_color(tokens.text)
            .tooltip(tooltip(hint.into(), shortcut, tokens))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.enter_or_leave_focus_mode(window, cx);
            }))
            .child(Icon::Focus.draw(tokens).text_color(tokens.text))
            .children(has_name.then_some("Focus"));
        with_focus(
            with_pointer(button, tokens),
            &self.view_options.focus_button_focus,
            tokens,
        )
    }

    /// Everything around the text in focus mode, in front of it.
    pub fn tools_over_text(
        &self,
        opacity: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        (opacity > 0.).then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .occlude()
                .opacity(opacity)
                .child(self.top_row(window, cx))
                .child(self.toolbar(window, cx))
                .child(self.sidebar_button(SidebarPlace::Hidden, window, cx))
                .into_any_element()
        })
    }
}
