use std::{panic::Location, time::Duration};

use gpui::{
    Action, AnyElement, App, AvailableSpace, Bounds, ClickEvent, Context, Deferred, Div, Element,
    ElementId, Entity, FocusHandle, FontWeight, GlobalElementId, InspectorElementId,
    InteractiveElement as _, IntoElement, KeyBinding, LayoutId, MouseButton, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Role, SharedString, Size, Stateful,
    StatefulInteractiveElement as _, Style, Styled as _, Task, Window, actions, anchored, deferred,
    div, point, prelude::FluentBuilder as _,
};
use pliny_doc::{
    BlockFormat, Command, Document, Format, FormatState, Insertion, ParagraphStyle, Position,
    SelectedStyle, Selection,
};
use pliny_editor::{Editor, PassageLook, RunCommand};

use crate::{
    bars::WindowTokens,
    controls::{
        self, Icon, IconButton, MenuRow, control, floating, keep_focus, separator, shortcut,
        tooltip, with_focus, with_pointer,
    },
    draft_window::DraftWindow,
    link_field::ShowLink,
    open_draft::log,
    spelling::Misspelling,
};

const KEY_CONTEXT: &str = "Toolbar";
const STYLE_BUTTON: &str = "Paragraph style";
const INSERT_BUTTON: &str = "Insert";
const LEARN_SPELLING: &str = "Learn Spelling";
const IGNORE_SPELLING: &str = "Ignore Spelling";

/// The styles that are always in the menu.
const STYLES: [ParagraphStyle; 5] = [
    ParagraphStyle::Text,
    ParagraphStyle::Heading(1),
    ParagraphStyle::Heading(2),
    ParagraphStyle::Heading(3),
    ParagraphStyle::Quote,
];

/// How long the selection has to stay the same before its bar shows. It's longer than a Mac waits
/// to repeat a key that's held down, so the bar doesn't flash while Shift and an arrow select.
pub(crate) const SELECTION_PAUSE: Duration = Duration::from_millis(400);

actions!(
    toolbar,
    [
        NextTool,
        PreviousTool,
        LeaveToolbar,
        NextRow,
        PreviousRow,
        ChooseRow,
        CloseMenu,
        HideSelectionBar,
    ]
);

/// Call this after adding the keys of the editor and the sidebar, because the later of two bindings
/// wins.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NextTool, Some(KEY_CONTEXT)),
        KeyBinding::new("right", NextTool, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousTool, Some(KEY_CONTEXT)),
        KeyBinding::new("left", PreviousTool, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", LeaveToolbar, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", HideSelectionBar, Some("SelectionBar > Editor")),
    ]);
    for context in [
        "Menu > Editor",
        "Menu > Toolbar",
        "Menu > TabRow",
        "Menu > Sidebar",
    ] {
        cx.bind_keys([
            KeyBinding::new("down", NextRow, Some(context)),
            KeyBinding::new("up", PreviousRow, Some(context)),
            KeyBinding::new("enter", ChooseRow, Some(context)),
            KeyBinding::new("escape", CloseMenu, Some(context)),
            KeyBinding::new("tab", CloseMenu, Some(context)),
        ]);
    }
}

/// A button that runs one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Format(Format),
    /// Opens the field for the address.
    Link,
    List(BlockFormat),
    Undo,
    Redo,
}

const TOOLS: [Tool; 9] = [
    Tool::Format(Format::Bold),
    Tool::Format(Format::Italic),
    Tool::Format(Format::Strikethrough),
    Tool::Link,
    Tool::List(BlockFormat::BulletedList),
    Tool::List(BlockFormat::NumberedList),
    Tool::List(BlockFormat::TaskList),
    Tool::Undo,
    Tool::Redo,
];

/// What the Insert menu puts in, in order.
pub(crate) const INSERTIONS: [(Insertion, &str); 3] = [
    (Insertion::Footnote, "Footnote"),
    (Insertion::SceneBreak, "Scene Break"),
    (Insertion::CodeBlock, "Code Block"),
];

impl Tool {
    fn action(self) -> Box<dyn Action> {
        match self {
            Self::Format(format) => Box::new(RunCommand(Command::Format(format))),
            Self::Link => Box::new(ShowLink),
            Self::List(format) => Box::new(RunCommand(Command::Block(format))),
            Self::Undo => Box::new(RunCommand(Command::Undo)),
            Self::Redo => Box::new(RunCommand(Command::Redo)),
        }
    }

    fn look(self) -> (Icon, &'static str) {
        match self {
            Self::Format(Format::Bold) => (Icon::Bold, "Bold"),
            Self::Format(Format::Italic) => (Icon::Italic, "Italic"),
            Self::Format(_) => (Icon::Strikethrough, "Strikethrough"),
            Self::Link => (Icon::Link, "Link"),
            Self::List(BlockFormat::NumberedList) => (Icon::NumberedList, "Numbered list"),
            Self::List(BlockFormat::TaskList) => (Icon::TaskList, "Task list"),
            Self::List(_) => (Icon::BulletedList, "Bulleted list"),
            Self::Undo => (Icon::Undo, "Undo"),
            Self::Redo => (Icon::Redo, "Redo"),
        }
    }

    fn is_on(self, state: &FormatState) -> Option<bool> {
        match self {
            Self::Format(format) => Some(state.formats.contains(format)),
            Self::List(BlockFormat::NumberedList) => Some(state.is_numbered_list),
            Self::List(BlockFormat::TaskList) => Some(state.is_task_list),
            Self::List(_) => Some(state.is_bulleted_list && !state.is_task_list),
            Self::Link | Self::Undo | Self::Redo => None,
        }
    }

    fn is_dimmed(self, document: &Document) -> bool {
        match self {
            Self::Undo => !document.can_undo(),
            Self::Redo => !document.can_redo(),
            Self::Format(_) | Self::Link | Self::List(_) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuKind {
    Style,
    Insert,
    Tabs,
    Spelling,
}

struct OpenMenu {
    kind: MenuKind,
    /// The row that Enter chooses.
    highlighted: usize,
}

/// The menus, the toolbar and the bar on selected text, apart from the text they work on.
pub(crate) struct Tools {
    style_focus: FocusHandle,
    tool_focuses: [FocusHandle; TOOLS.len()],
    insert_focus: FocusHandle,
    menu_focus: FocusHandle,
    open_menu: Option<OpenMenu>,
    /// The misspelled word that the spelling menu is for, and where the mouse opened it.
    misspelling: Option<(Misspelling, Point<Pixels>)>,
    selection_bar: SelectionBarState,
}

/// Whether the bar can show, as long as there's a selection.
enum SelectionBarState {
    Hidden,
    /// Shows it once the selection has stayed the same for a while.
    Waiting(#[expect(dead_code, reason = "dropping it cancels it")] Task<()>),
    Settled,
}

impl Tools {
    pub fn new(cx: &App) -> Self {
        Self {
            style_focus: cx.focus_handle(),
            tool_focuses: [(); TOOLS.len()].map(|()| cx.focus_handle()),
            insert_focus: cx.focus_handle(),
            menu_focus: cx.focus_handle(),
            open_menu: None,
            misspelling: None,
            selection_bar: SelectionBarState::Hidden,
        }
    }

    /// The key context of everything in the window, for the keys that something open takes.
    pub fn key_context(&self, shows_selection_bar: bool) -> Option<&'static str> {
        if self.open_menu.is_some() {
            Some("Menu")
        } else {
            shows_selection_bar.then_some("SelectionBar")
        }
    }

    pub fn has_open_menu(&self) -> bool {
        self.open_menu.is_some()
    }

    pub fn menu_focus(&self) -> &FocusHandle {
        &self.menu_focus
    }

    /// The row that Enter chooses, if this menu is the one that's open.
    pub fn highlighted(&self, kind: MenuKind) -> Option<usize> {
        let menu = self.open_menu.as_ref().filter(|menu| menu.kind == kind)?;
        Some(menu.highlighted)
    }

    /// The buttons that aren't dimmed, in order.
    fn focuses(&self, document: &Document) -> Vec<&FocusHandle> {
        let tools = TOOLS.iter().zip(&self.tool_focuses);
        let tools = tools.filter(|(tool, _)| !tool.is_dimmed(document));
        let (history, formatting): (Vec<_>, Vec<_>) =
            tools.partition(|(tool, _)| matches!(tool, Tool::Undo | Tool::Redo));
        let formatting = formatting.into_iter().map(|(_, focus)| focus);
        let history = history.into_iter().map(|(_, focus)| focus);
        let insert = [&self.insert_focus];
        let style = [&self.style_focus];
        let focuses = style
            .into_iter()
            .chain(formatting)
            .chain(insert)
            .chain(history);
        focuses.collect()
    }
}

/// The styles in the menu. The smaller headings are there only for a paragraph that is one.
fn styles(state: &FormatState) -> Vec<ParagraphStyle> {
    let mut styles = STYLES.to_vec();
    if let SelectedStyle::Shared(style @ ParagraphStyle::Heading(4..)) = state.style {
        styles.push(style);
    }
    styles
}

fn style_name(state: &FormatState) -> &'static str {
    match state.style {
        SelectedStyle::Shared(style) => name(style),
        SelectedStyle::Mixed => "Mixed",
        SelectedStyle::Unavailable => "No style",
    }
}

fn name(style: ParagraphStyle) -> &'static str {
    match style {
        ParagraphStyle::Text => "Text",
        ParagraphStyle::Heading(0 | 1) => "Heading 1",
        ParagraphStyle::Heading(2) => "Heading 2",
        ParagraphStyle::Heading(3) => "Heading 3",
        ParagraphStyle::Heading(4) => "Heading 4",
        ParagraphStyle::Heading(5) => "Heading 5",
        ParagraphStyle::Heading(_) => "Heading 6",
        ParagraphStyle::Quote => "Quote",
    }
}

/// The command with the shortcut that a style's row shows.
fn command(style: ParagraphStyle) -> Command {
    Command::Block(match style {
        ParagraphStyle::Text => BlockFormat::Paragraph,
        ParagraphStyle::Heading(level) => BlockFormat::Heading(level),
        ParagraphStyle::Quote => BlockFormat::Quote,
    })
}

impl DraftWindow {
    fn formats<'a>(&self, cx: &'a App) -> &'a FormatState {
        self.draft.read(cx).formats()
    }

    pub fn selection_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.editor(cx).read(cx).viewpoint().selection();
        let is_word =
            |(misspelling, _): &(Misspelling, _)| spelling_selection(misspelling) == selection;
        // The spelling menu selects its word as it opens.
        if !self.tools.misspelling.as_ref().is_some_and(is_word) {
            self.close_menu(window, cx);
        }
        let is_cursor = selection.is_cursor();
        self.tools.selection_bar = if is_cursor {
            SelectionBarState::Hidden
        } else {
            SelectionBarState::Waiting(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SELECTION_PAUSE).await;
                log(this.update(cx, |this, cx| {
                    this.tools.selection_bar = SelectionBarState::Settled;
                    cx.notify();
                }));
            }))
        };
    }

    /// The bar stays after a change that leaves text selected, such as making it bold.
    pub fn text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.editor(cx).read(cx).viewpoint().selection().is_cursor() {
            self.tools.selection_bar = SelectionBarState::Hidden;
        }
    }

    pub fn shows_selection_bar(&self, window: &Window, cx: &App) -> bool {
        let editor = self.editor(cx).read(cx);
        matches!(self.tools.selection_bar, SelectionBarState::Settled)
            && self.tools.open_menu.is_none()
            && !self.link.is_open
            && !self.view_options.is_open()
            && !editor.viewpoint().selection().is_cursor()
            && !editor.is_dragging()
            && !editor.is_composing()
            && self.is_in_editor(window, cx)
    }

    fn hide_selection_bar(&mut self, _: &HideSelectionBar, _: &mut Window, cx: &mut Context<Self>) {
        self.tools.selection_bar = SelectionBarState::Hidden;
        cx.notify();
    }

    pub fn is_in_toolbar(&self, window: &Window) -> bool {
        let mut focuses = self.tools.tool_focuses.iter();
        self.tools.style_focus.is_focused(window) || focuses.any(|it| it.is_focused(window))
    }

    pub fn focus_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.tools.style_focus, cx);
    }

    fn step_tool(&mut self, is_next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let focuses = self.tools.focuses(self.editor(cx).read(cx).document());
        let current = focuses.iter().position(|focus| focus.is_focused(window));
        let next = step(current.unwrap_or(0), focuses.len(), is_next);
        if let Some(focus) = focuses.get(next).copied().cloned() {
            window.focus(&focus, cx);
        }
    }

    fn use_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        match tool {
            Tool::Format(format) => self.run(&Command::Format(format), window, cx),
            Tool::Link => {
                self.focus_mode.is_using_tool = true;
                self.show_link(&ShowLink, window, cx);
            }
            Tool::List(format) => self.run(&Command::Block(format), window, cx),
            Tool::Undo => self.run(&Command::Undo, window, cx),
            Tool::Redo => self.run(&Command::Redo, window, cx),
        }
    }

    fn run(&mut self, command: &Command, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_editor(window, cx);
        self.focus_mode.is_using_tool = true;
        self.editor(cx)
            .update(cx, |editor, cx| editor.run(command, cx));
    }

    /// With the keyboard, the menu takes the focus, so that a screen reader reads its rows.
    pub fn open_menu(
        &mut self,
        kind: MenuKind,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = match kind {
            MenuKind::Style => styles(self.formats(cx))
                .iter()
                .position(|style| self.formats(cx).style == SelectedStyle::Shared(*style)),
            MenuKind::Insert => None,
            MenuKind::Tabs => self.tabs.iter().position(|tab| tab.draft == self.draft),
            MenuKind::Spelling => None,
        };
        let highlighted = chosen.unwrap_or(0);
        self.tools.open_menu = Some(OpenMenu { kind, highlighted });
        if kind == MenuKind::Tabs {
            self.tab_row.scroll_menu_to(highlighted);
        }
        if matches!(event, ClickEvent::Keyboard(_)) {
            window.focus(&self.tools.menu_focus, cx);
        }
        cx.notify();
    }

    /// Closes the options too, so that only one thing is open at a time.
    pub fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_options(window, cx);
        self.tools.misspelling = None;
        let Some(menu) = self.tools.open_menu.take() else {
            return;
        };
        if self.tools.menu_focus.is_focused(window) {
            match menu.kind {
                MenuKind::Style => self.focus_toolbar(window, cx),
                MenuKind::Insert => window.focus(&self.tools.insert_focus, cx),
                MenuKind::Tabs | MenuKind::Spelling => self.focus_editor(window, cx),
            }
        }
        cx.notify();
    }

    /// Opens the spelling menu if the mouse is on a misspelled word. Anywhere else, nothing opens.
    pub fn open_spelling_menu(
        &mut self,
        place: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.editor(cx);
        let passage = editor.update(cx, |editor, _| editor.passage_at(place, PassageLook::Wavy));
        let Some(passage) = passage else {
            return;
        };
        let Some(misspelling) = self.draft.read(cx).misspelling(&passage, cx) else {
            return;
        };
        self.close_menu(window, cx);
        editor.update(cx, |editor, cx| {
            editor.select(spelling_selection(&misspelling), cx);
        });
        self.tools.misspelling = Some((misspelling, place));
        self.tools.open_menu = Some(OpenMenu {
            kind: MenuKind::Spelling,
            highlighted: 0,
        });
        cx.notify();
    }

    /// Closes the spelling menu if the text changed since it opened, because its word can have
    /// moved, or if unfinished text from an input method took the word's place.
    pub fn close_stale_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let version = self.draft.read(cx).spelling_version();
        let is_composing = self.editor(cx).read(cx).is_composing();
        let is_stale =
            |(misspelling, _): &(Misspelling, _)| is_composing || misspelling.version != version;
        if self.tools.misspelling.as_ref().is_some_and(is_stale) {
            self.close_menu(window, cx);
        }
    }

    fn step_row(&mut self, is_next: bool, cx: &mut Context<Self>) {
        let Some(menu) = &self.tools.open_menu else {
            return;
        };
        let count = match menu.kind {
            MenuKind::Style => styles(self.formats(cx)).len(),
            MenuKind::Insert => INSERTIONS.len(),
            MenuKind::Tabs => self.tabs.len(),
            MenuKind::Spelling => self.spelling_rows().len(),
        };
        let next = step(menu.highlighted, count, is_next);
        self.tab_row.scroll_menu_to(next);
        self.highlight(next, cx);
    }

    pub fn highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.tools.open_menu
            && menu.highlighted != index
        {
            menu.highlighted = index;
            cx.notify();
        }
    }

    pub fn choose_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.tools.open_menu.take() else {
            return;
        };
        let misspelling = self.tools.misspelling.take();
        self.focus_editor(window, cx);
        cx.notify();
        match menu.kind {
            MenuKind::Style => self.choose_style(index, cx),
            MenuKind::Insert => {
                if let Some((insertion, _)) = INSERTIONS.get(index) {
                    self.focus_mode.is_using_tool = true;
                    let command = Command::Insert(*insertion);
                    self.editor(cx)
                        .update(cx, |editor, cx| editor.run(&command, cx));
                }
            }
            MenuKind::Tabs => self.show_tab(index, window, cx),
            MenuKind::Spelling => {
                if let Some((misspelling, _)) = misspelling {
                    self.choose_spelling(&misspelling, index, cx);
                }
            }
        }
    }

    /// The names of the spelling menu's rows: the guesses, then learning and ignoring the word.
    pub fn spelling_rows(&self) -> Vec<SharedString> {
        let Some((misspelling, _)) = &self.tools.misspelling else {
            return Vec::new();
        };
        let guesses = misspelling.guesses.iter().cloned().map(SharedString::from);
        let others = [LEARN_SPELLING, IGNORE_SPELLING].map(SharedString::from);
        guesses.chain(others).collect()
    }

    fn choose_spelling(&mut self, misspelling: &Misspelling, index: usize, cx: &mut Context<Self>) {
        let word = misspelling.mark.word.as_str();
        let guesses = misspelling.guesses.len();
        self.draft
            .update(cx, |draft, cx| match index.checked_sub(guesses) {
                None => {
                    if let Some(guess) = misspelling.guesses.get(index) {
                        draft.correct_spelling(misspelling, guess, cx);
                    }
                }
                Some(0) => draft.learn_spelling(word, cx),
                Some(_) => draft.ignore_spelling(word, cx),
            });
        if guesses == index {
            for other in self.drafts().into_iter().filter(|it| *it != self.draft) {
                other.update(cx, |other, cx| other.forget_misspelling(word, cx));
            }
        }
    }

    fn choose_style(&mut self, index: usize, cx: &mut Context<Self>) {
        let style = styles(self.formats(cx)).get(index).copied();
        if let Some(style) = style {
            self.focus_mode.is_using_tool = true;
            self.editor(cx)
                .update(cx, |editor, cx| editor.choose_style(style, cx));
        }
    }
}

fn spelling_selection(misspelling: &Misspelling) -> Selection {
    let mark = &misspelling.mark;
    let position = |offset| Position {
        section: mark.section,
        offset,
    };
    Selection {
        anchor: position(mark.range.start),
        head: position(mark.range.end),
    }
}

/// The index after or before another one, going around at the ends.
pub(crate) fn step(index: usize, count: usize, is_next: bool) -> usize {
    let count = count.max(1);
    let distance = if is_next { 1 } else { count - 1 };
    (index + distance) % count
}

impl DraftWindow {
    /// `place` tells apart the buttons that are in both bars.
    fn tool_button(
        &self,
        tool: Tool,
        place: &'static str,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (icon, name) = tool.look();
        let is_dimmed = tool.is_dimmed(self.editor(cx).read(cx).document());
        let id = SharedString::from(format!("{place} {name}"));
        let button = IconButton {
            id: id.clone().into(),
            icon,
            name,
            shortcut: shortcut(tool.action().as_ref(), window, cx),
            is_on: tool.is_on(self.formats(cx)),
            is_dimmed,
        };
        button
            .draw(&self.tokens)
            .debug_selector(|| id.into())
            .when(!is_dimmed, |button| {
                button.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.use_tool(tool, window, cx);
                }))
            })
    }

    pub fn toolbar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        let tools = TOOLS.iter().zip(&self.tools.tool_focuses);
        let buttons = tools.map(|(tool, focus)| {
            let button = self.tool_button(*tool, "toolbar", window, cx);
            let button = if tool.is_dimmed(self.editor(cx).read(cx).document()) {
                button
            } else {
                with_focus(button, focus, tokens)
            };
            let before = match tool {
                Tool::Format(Format::Bold) | Tool::List(BlockFormat::BulletedList) => {
                    vec![separator(tokens).into_any_element()]
                }
                Tool::Undo => vec![
                    self.insert_control(window, cx).into_any_element(),
                    div().flex_1().into_any_element(),
                ],
                _ => Vec::new(),
            };
            before.into_iter().chain([button.into_any_element()])
        });
        let row = div()
            .debug_selector(|| "tools".into())
            .flex()
            .items_center()
            .gap(tokens.tool_gap)
            .w(tokens.column_width.max(tokens.toolbar_least_width))
            .max_w_full()
            .child(self.style_control(window, cx))
            .children(buttons.flatten());
        div()
            .id("toolbar")
            .role(Role::Toolbar)
            .aria_label("Formatting")
            .key_context(KEY_CONTEXT)
            .on_mouse_down(MouseButton::Left, keep_focus)
            .on_action(cx.listener(|this, _: &NextTool, window, cx| {
                this.step_tool(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousTool, window, cx| {
                this.step_tool(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &LeaveToolbar, window, cx| {
                this.focus_editor(window, cx);
            }))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(tokens.toolbar_height)
            .px(tokens.side_padding)
            .bg(tokens.page)
            .border_b(tokens.line_width)
            .border_color(tokens.line)
            .font_family(tokens.font.clone())
            .text_size(tokens.text_size)
            .text_color(tokens.text)
            .child(row)
    }

    /// The button that names the style, and its menu while that's open.
    fn style_control(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        let name = style_name(self.formats(cx));
        let highlighted = self.tools.highlighted(MenuKind::Style);
        let is_open = highlighted.is_some();
        let button = control("style", tokens)
            .debug_selector(|| "style".into())
            .role(Role::ComboBox)
            .aria_label(STYLE_BUTTON)
            .aria_value(name)
            .aria_expanded(is_open)
            .w(tokens.style_button_width)
            .h(tokens.tool_size)
            .pl(tokens.style_button_padding - tokens.line_width)
            .pr(tokens.tool_gap)
            .when(is_open, |button| button.bg(tokens.on))
            .tooltip(tooltip(STYLE_BUTTON.into(), None, tokens))
            .on_click(cx.listener(|this, event, window, cx| {
                this.open_menu(MenuKind::Style, event, window, cx);
            }))
            .child(div().flex_1().truncate().child(name))
            .child(Icon::ChevronDown.draw(tokens));
        let button = with_focus(
            with_pointer(button, tokens),
            &self.tools.style_focus,
            tokens,
        );
        div()
            .relative()
            .flex_none()
            .ml(-tokens.style_button_padding)
            .child(button)
            .children(highlighted.map(|highlighted| {
                controls::below(self.style_menu(highlighted, window, cx), tokens)
            }))
    }

    /// The button that opens the Insert menu, and the menu while that's open.
    fn insert_control(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        let highlighted = self.tools.highlighted(MenuKind::Insert);
        let is_open = highlighted.is_some();
        let button = control("insert", tokens)
            .debug_selector(|| "insert".into())
            .role(Role::Button)
            .aria_label(INSERT_BUTTON)
            .aria_expanded(is_open)
            .justify_center()
            .size(tokens.tool_size)
            .when(is_open, |button| button.bg(tokens.on))
            .tooltip(tooltip(INSERT_BUTTON.into(), None, tokens))
            .on_click(cx.listener(|this, event, window, cx| {
                this.open_menu(MenuKind::Insert, event, window, cx);
            }))
            .child(Icon::Plus.draw(tokens));
        let button = with_focus(
            with_pointer(button, tokens),
            &self.tools.insert_focus,
            tokens,
        );
        div().relative().flex_none().child(button).children(
            highlighted.map(|highlighted| {
                controls::below(self.insert_menu(highlighted, window, cx), tokens)
            }),
        )
    }

    fn insert_menu(
        &self,
        highlighted: usize,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tokens = &self.tokens;
        let rows = INSERTIONS
            .iter()
            .enumerate()
            .map(|(index, (insertion, label))| {
                let row = MenuRow {
                    label: (*label).into(),
                    is_chosen: None,
                    is_highlighted: index == highlighted,
                    shortcut: shortcut(&RunCommand(Command::Insert(*insertion)), window, cx),
                    content: div().truncate().child(*label).into_any_element(),
                };
                row.draw(*label, tokens)
                    .debug_selector(|| format!("insert {label}"))
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                        this.highlight(index, cx);
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.choose_row(index, window, cx);
                    }))
            });
        floating("insert menu", tokens)
            .debug_selector(|| "insert menu".into())
            .role(Role::Menu)
            .aria_label(INSERT_BUTTON)
            .track_focus(&self.tools.menu_focus)
            .mt(tokens.tool_gap)
            .min_w(tokens.spelling_menu_width)
            .p(tokens.menu_padding)
            .children(rows)
    }

    fn style_menu(&self, highlighted: usize, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        let styles = styles(self.formats(cx)).into_iter().enumerate();
        let rows = styles.map(|(index, style)| {
            let label = name(style);
            let row = MenuRow {
                label: label.into(),
                is_chosen: Some(self.formats(cx).style == SelectedStyle::Shared(style)),
                is_highlighted: index == highlighted,
                shortcut: shortcut(&RunCommand(command(style)), window, cx),
                content: style_sample(style, tokens),
            };
            row.draw(label, tokens)
                .debug_selector(|| format!("menu {label}"))
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.highlight(index, cx);
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.choose_row(index, window, cx);
                }))
        });
        floating("style menu", tokens)
            .debug_selector(|| "style menu".into())
            .role(Role::Menu)
            .aria_label(STYLE_BUTTON)
            .track_focus(&self.tools.menu_focus)
            .mt(tokens.tool_gap)
            .w(tokens.style_menu_width)
            .p(tokens.menu_padding)
            .children(rows)
    }

    /// The menu on a misspelled word, where the mouse opened it.
    pub fn spelling_menu(&self, cx: &Context<Self>) -> Option<Deferred> {
        let tokens = &self.tokens;
        let highlighted = self.tools.highlighted(MenuKind::Spelling)?;
        let (misspelling, place) = self.tools.misspelling.as_ref()?;
        let guesses = misspelling.guesses.len();
        let rows = self.spelling_rows().into_iter().enumerate();
        let rows = rows.map(|(index, label)| {
            let row = MenuRow {
                label: label.clone(),
                is_chosen: None,
                is_highlighted: index == highlighted,
                shortcut: None,
                content: div().truncate().child(label.clone()).into_any_element(),
            };
            let row = row
                .draw(("spelling row", index), tokens)
                .debug_selector(|| format!("spelling {label}"))
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.highlight(index, cx);
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.choose_row(index, window, cx);
                }));
            let line = (index == guesses && guesses > 0).then(|| {
                div()
                    .h(tokens.line_width)
                    .my(tokens.menu_padding)
                    .bg(tokens.separator_line)
            });
            line.map(IntoElement::into_any_element)
                .into_iter()
                .chain([row.into_any_element()])
        });
        let menu = floating("spelling menu", tokens)
            .debug_selector(|| "spelling menu".into())
            .role(Role::Menu)
            .aria_label(misspelling.mark.word.clone())
            .track_focus(&self.tools.menu_focus)
            .min_w(tokens.spelling_menu_width)
            .p(tokens.menu_padding)
            .children(rows.flatten());
        let menu = anchored()
            .position(*place)
            .snap_to_window_with_margin(tokens.floating_margin)
            .child(menu.occlude());
        Some(deferred(menu).with_priority(controls::MENU_PRIORITY))
    }

    /// What a menu puts over the rest of the window.
    pub fn menu_backdrop(&self, cx: &Context<Self>) -> Option<Deferred> {
        self.tools.open_menu.as_ref()?;
        Some(controls::backdrop(
            controls::MENU_PRIORITY - 1,
            cx.listener(|this, _, window, cx| this.close_menu(window, cx)),
        ))
    }

    /// Adds what the keys do while the menu or the selection bar is open.
    pub fn with_tool_keys(
        &self,
        window: Stateful<Div>,
        shows_selection_bar: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        window
            .when_some(
                self.tools.key_context(shows_selection_bar),
                |window, context| window.key_context(context),
            )
            .on_action(cx.listener(|this, _: &NextRow, _, cx| this.step_row(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousRow, _, cx| this.step_row(false, cx)))
            .on_action(cx.listener(|this, _: &ChooseRow, window, cx| {
                if let Some(menu) = &this.tools.open_menu {
                    this.choose_row(menu.highlighted, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseMenu, window, cx| this.close_menu(window, cx)))
            .on_action(cx.listener(Self::hide_selection_bar))
    }

    pub fn selection_bar(&self, window: &Window, cx: &Context<Self>) -> Deferred {
        let tokens = &self.tokens;
        let tools = [
            Tool::Format(Format::Bold),
            Tool::Format(Format::Italic),
            Tool::Link,
        ];
        let buttons = tools.map(|tool| self.tool_button(tool, "selection", window, cx));
        let bar = floating("selection bar", tokens)
            .debug_selector(|| "selection bar".into())
            .role(Role::Toolbar)
            .aria_label("Selected text")
            .block_mouse_except_scroll()
            .shadow(tokens.near_shadows.clone())
            .flex()
            .gap(tokens.tool_gap)
            .p(tokens.selection_bar_padding)
            .children(buttons);
        beside_selection(bar.into_any_element(), self.editor(cx), tokens)
    }
}

/// The name of a style, about how the draft shows it.
fn style_sample(style: ParagraphStyle, tokens: &WindowTokens) -> AnyElement {
    let heading = match style {
        ParagraphStyle::Heading(level) => {
            let index = usize::from(level.saturating_sub(1));
            tokens.style_menu_headings.get(index).copied()
        }
        ParagraphStyle::Text | ParagraphStyle::Quote => None,
    };
    let (size, weight) = heading.unwrap_or((tokens.style_menu_text_size, FontWeight::NORMAL));
    div()
        .font_family(tokens.reading_font.clone())
        .text_size(size)
        .font_weight(weight)
        .when(style == ParagraphStyle::Quote, |sample| {
            sample.italic().text_color(tokens.quiet_text)
        })
        .child(name(style))
        .into_any_element()
}

/// Puts something beside the selected text, or the cursor, as this frame shows it.
pub(crate) fn beside_selection(
    bar: AnyElement,
    editor: Entity<Editor>,
    tokens: &WindowTokens,
) -> Deferred {
    deferred(SelectionBar {
        bar,
        editor,
        distance: tokens.selection_bar_distance,
        margin: tokens.floating_margin,
        is_always_shown: false,
    })
}

/// Puts something beside the selected text or the cursor, or at the top of the page if there's no
/// room for it there.
pub(crate) fn always_beside_selection(
    bar: AnyElement,
    editor: Entity<Editor>,
    tokens: &WindowTokens,
) -> Deferred {
    deferred(SelectionBar {
        bar,
        editor,
        distance: tokens.selection_bar_distance,
        margin: tokens.floating_margin,
        is_always_shown: true,
    })
}

/// Puts the bar beside the selected text, or the cursor, as this frame shows it. The editor has to
/// come before it in the frame.
struct SelectionBar {
    bar: AnyElement,
    editor: Entity<Editor>,
    distance: Pixels,
    margin: Pixels,
    /// Whether it goes at the top of the page when there's no room beside the selection.
    is_always_shown: bool,
}

/// Where a bar goes that doesn't cover the rows of selected text: above them, or else below. There
/// is no such place if they fill the page.
pub(crate) fn place_beside(
    rows: &[Bounds<Pixels>],
    bar: Size<Pixels>,
    page: Bounds<Pixels>,
    distance: Pixels,
    margin: Pixels,
) -> Option<Point<Pixels>> {
    let left = |row: &Bounds<Pixels>| {
        let furthest = page.right() - margin - bar.width;
        let left = row.center().x - bar.width / 2.;
        left.min(furthest).max(page.left() + margin)
    };
    let top = rows.iter().map(Bounds::top).reduce(Pixels::min)?;
    let bottom = rows.iter().map(Bounds::bottom).reduce(Pixels::max)?;
    let above = top - distance - bar.height;
    let below = bottom + distance;
    if above >= page.top() {
        Some(point(left(rows.first()?), above))
    } else if below + bar.height <= page.bottom() {
        Some(point(left(rows.last()?), below))
    } else {
        None
    }
}

impl Element for SelectionBar {
    type RequestLayoutState = ();
    /// Whether there's a place for it.
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let (rows, page) = self.editor.update(cx, |editor, _| {
            let rows = editor.selection_boxes();
            let rows = if rows.is_empty() {
                editor.cursor_box().into_iter().collect()
            } else {
                rows
            };
            (rows, editor.bounds())
        });
        let size = self
            .bar
            .layout_as_root(AvailableSpace::min_size(), window, cx);
        let place = place_beside(&rows, size, page, self.distance, self.margin);
        let top_centre = point(page.center().x - size.width / 2., page.top() + self.margin);
        let place = place.or(self.is_always_shown.then_some(top_centre));
        if let Some(place) = place {
            self.bar.prepaint_at(place, window, cx);
        }
        place.is_some()
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        has_place: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *has_place {
            self.bar.paint(window, cx);
        }
    }
}
