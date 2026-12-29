use std::{
    fmt,
    path::{Path, PathBuf},
};

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Div, Entity, InteractiveElement as _,
    IntoElement, MouseButton, MouseMoveEvent, ParentElement as _, Pixels, Render, Role,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, relative,
};

use crate::{
    bars::{self, WindowTokens},
    controls::{self, Icon, MenuRow, control, floating, keep_focus, tooltip, with_pointer},
    draft_window::{DraftWindow, SidebarPlace, file_name, untitled},
    open_draft::OpenDraft,
    toolbar::MenuKind,
};

const MENU_BUTTON: &str = "All tabs";

pub(crate) const KEY_CONTEXT: &str = "TabRow";

/// The tabs in the top row, apart from the drafts in them.
#[derive(Default)]
pub(crate) struct TabRow {
    scroll: ScrollHandle,
    menu_scroll: ScrollHandle,
}

impl TabRow {
    pub fn scroll_to(&self, index: usize) {
        self.scroll.scroll_to_item(index);
    }

    pub fn scroll_menu_to(&self, index: usize) {
        self.menu_scroll.scroll_to_item(index);
    }
}

struct DraggedTab {
    draft: Entity<OpenDraft>,
    name: SharedString,
}

struct DraggedLook {
    name: SharedString,
    tokens: WindowTokens,
}

impl Render for DraggedLook {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        floating("dragged tab", tokens)
            .flex()
            .items_center()
            .h(tokens.tab_height)
            .max_w(tokens.tab_greatest_width)
            .px(tokens.tab_padding)
            .child(div().min_w_0().truncate().child(self.name.clone()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TabName {
    title: SharedString,
    /// The folders that tell it from another one with the same title.
    folder: Option<SharedString>,
}

impl fmt::Display for TabName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.title)?;
        match &self.folder {
            Some(folder) => write!(formatter, " — {folder}"),
            None => Ok(()),
        }
    }
}

impl TabName {
    fn new(title: String, folder: Option<String>) -> Self {
        Self {
            title: title.into(),
            folder: folder.map(Into::into),
        }
    }

    /// A long title gets shorter before the folder does.
    fn draw(&self, tokens: &WindowTokens) -> Div {
        div()
            .flex()
            .min_w_0()
            .gap(tokens.gap)
            .child(div().min_w_0().truncate().child(self.title.clone()))
            .children(self.folder.clone().map(|folder| {
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .text_color(tokens.quietest_text)
                    .child(folder)
            }))
    }
}

struct TabLook {
    name: TabName,
    problem: Option<SharedString>,
    /// The whole path, which the name leaves out.
    path: Option<SharedString>,
}

/// Names each draft in as few words as tell it from the others. A draft without a file has the
/// number that it got when it was new.
pub(crate) fn tab_names(drafts: &[(Option<&Path>, usize)]) -> Vec<TabName> {
    let short = |(path, number): &(Option<&Path>, usize)| match path {
        Some(path) => draft_title(path),
        None => untitled(*number),
    };
    let names: Vec<String> = drafts.iter().map(short).collect();
    let mut told_apart = Vec::new();
    for (index, (draft, name)) in drafts.iter().zip(&names).enumerate() {
        let others = drafts.iter().zip(&names).enumerate();
        let rivals: Vec<Option<&Path>> = others
            .filter(|(other, (_, other_name))| *other != index && *other_name == name)
            .map(|(_, (rival, _))| rival.0)
            .collect();
        told_apart.push(match draft.0 {
            Some(path) if !rivals.is_empty() => tell_apart(path, name, &rivals),
            _ => TabName::new(name.clone(), None),
        });
    }
    told_apart
}

/// The name of a file as the window shows it.
pub(crate) fn draft_title(path: &Path) -> String {
    let name = file_name(path);
    let title = name.strip_suffix(".md").filter(|title| !title.is_empty());
    title.map(Into::into).unwrap_or(name)
}

fn tell_apart(path: &Path, name: &str, rivals: &[Option<&Path>]) -> TabName {
    let full_name = file_name(path);
    if rivals
        .iter()
        .all(|rival| rival.is_some_and(|rival| file_name(rival) != full_name))
    {
        return TabName::new(full_name, None);
    }
    let deepest = path.components().count();
    let folder = (1..deepest)
        .map(|depth| last_folders(path, depth))
        .find(|folder| {
            let mut rivals = rivals.iter().flatten();
            let depth = Path::new(folder).components().count();
            rivals.all(|rival| last_folders(rival, depth) != *folder)
        });
    let folder = folder.unwrap_or_else(|| last_folders(path, deepest));
    TabName::new(name.into(), Some(folder))
}

fn last_folders(path: &Path, count: usize) -> String {
    let folders: Vec<_> = path
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .collect();
    let start = folders.len().saturating_sub(count);
    let last: PathBuf = folders.iter().skip(start).collect();
    last.to_string_lossy().into_owned()
}

impl DraftWindow {
    fn tab_looks(&self, cx: &Context<Self>) -> Vec<TabLook> {
        let drafts: Vec<_> = self
            .tabs
            .iter()
            .map(|tab| (tab.draft.read(cx).path(), tab.number))
            .collect();
        let names = tab_names(&drafts).into_iter().zip(&self.tabs);
        names
            .map(|(name, tab)| {
                let draft = tab.draft.read(cx);
                let conflict = draft.conflict().map(|_| bars::CONFLICT.into());
                TabLook {
                    name,
                    problem: draft.lasting_problem().or(conflict),
                    path: draft.path().map(|it| it.display().to_string().into()),
                }
            })
            .collect()
    }

    /// The row at the top, with the tabs. The rest of it moves the window.
    pub fn top_row(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let looks = self.tab_looks(cx);
        let start = if self.sidebar_place(window, cx) == SidebarPlace::Beside {
            tokens.side_padding
        } else {
            bars::after_sidebar_button(window.is_fullscreen(), tokens)
        };
        let row = bars::top_row(start, tokens).key_context(KEY_CONTEXT);
        let margins = start + tokens.side_padding;
        let left = self.draft_width(window, cx) - margins - tokens.window_handle_width;
        let menu_width = tokens.tab_gap + tokens.tool_size;
        let names_width = tokens.focus_button_width + tokens.view_button_width;
        let have_names = left - menu_width - names_width - tokens.tool_gap >= self.least_width(1);
        let buttons_width = if have_names {
            names_width
        } else {
            tokens.tool_size * 2.
        };
        let space = left - buttons_width - tokens.tool_gap;
        let has_menu = self.least_width(self.tabs.len()) > space;
        let has_only_active = has_menu && self.least_width(2) > space - menu_width;
        let menu = has_menu.then(|| self.tab_menu_control(&looks, window, cx));
        let active = self.active_index();
        let tabs = looks
            .iter()
            .enumerate()
            .filter(|(index, _)| !has_only_active || Some(*index) == active)
            .map(|(index, look)| self.tab(index, look, cx));
        row.child(
            div()
                .id("tabs")
                .debug_selector(|| "tabs".into())
                .role(Role::TabList)
                .aria_label("Open drafts")
                .flex()
                .min_w_0()
                .gap(tokens.tab_gap)
                .overflow_x_scroll()
                .track_scroll(&self.tab_row.scroll)
                .children(tabs),
        )
        .children(menu)
        .child(
            div()
                .debug_selector(|| "window handle".into())
                .flex_1()
                .flex_shrink_0()
                .h_full()
                .min_w(tokens.window_handle_width),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .gap(tokens.tool_gap)
                .child(self.focus_button(have_names, window, cx))
                .child(self.view_button(have_names, cx)),
        )
    }

    fn active_index(&self) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.draft == self.draft)
    }

    /// How wide this many tabs are when none of them can get narrower. One of them is active.
    fn least_width(&self, count: usize) -> Pixels {
        let tokens = &self.tokens;
        let others = count.saturating_sub(1) as f32;
        tokens.active_tab_least_width + (tokens.tab_least_width + tokens.tab_gap) * others
    }

    fn tab(&self, index: usize, look: &TabLook, cx: &Context<Self>) -> Stateful<Div> {
        let Some(tab) = self.tabs.get(index) else {
            return div().id("no tab");
        };
        let tokens = &self.tokens;
        let draft = tab.draft.clone();
        let id = draft.entity_id();
        let is_active = draft == self.draft;
        let group = SharedString::from(format!("tab {id}"));
        let name = SharedString::from(look.name.to_string());
        let hint = [Some(&name), look.path.as_ref(), look.problem.as_ref()];
        let hint: Vec<&str> = hint.into_iter().flatten().map(|it| it.as_ref()).collect();
        let hint = match look.path {
            Some(_) => hint.get(1..).unwrap_or_default().join(" · "),
            None => hint.join(" · "),
        };

        let title = div()
            .id(("tab", id))
            .debug_selector(|| format!("tab {index}"))
            .role(Role::Tab)
            .aria_label(name.clone())
            .aria_selected(is_active)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(self.tabs.len())
            .when_some(look.problem.clone(), |title, problem| {
                title.aria_description(problem)
            })
            .on_mouse_down(MouseButton::Left, keep_focus)
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .gap(tokens.tab_gap)
            .pl(tokens.tab_padding)
            .tooltip(tooltip(hint.into(), None, tokens))
            .on_click(cx.listener({
                let draft = draft.clone();
                move |this, _: &ClickEvent, window, cx| this.choose_tab(&draft, window, cx)
            }))
            .on_drag(
                DraggedTab {
                    draft: draft.clone(),
                    name: name.clone(),
                },
                {
                    let tokens = tokens.clone();
                    move |dragged, _, _, cx| {
                        let (name, tokens) = (dragged.name.clone(), tokens.clone());
                        cx.new(|_| DraggedLook { name, tokens })
                    }
                },
            )
            .children(look.problem.as_ref().map(|_| self.warning(index)))
            .child(look.name.draw(tokens));
        let close = with_pointer(control(("close tab", id), tokens), tokens)
            .debug_selector(|| format!("close tab {index}"))
            .role(Role::Button)
            .aria_label(format!("Close {name}"))
            .justify_center()
            .size(tokens.tab_close_size)
            .when(!is_active, |close| {
                close
                    .opacity(0.)
                    .group_hover(group.clone(), |style| style.opacity(1.))
            })
            .tooltip(tooltip("Close tab".into(), None, tokens))
            .on_click(cx.listener({
                let draft = draft.clone();
                move |this, _: &ClickEvent, window, cx| {
                    this.close_draft(draft.clone(), window, cx);
                }
            }))
            .child(Icon::Close.draw(tokens));
        div()
            .id(("tab place", id))
            .group(group)
            .flex()
            .items_center()
            .h(tokens.tab_height)
            .min_w(if is_active {
                tokens.active_tab_least_width
            } else {
                tokens.tab_least_width
            })
            .max_w(tokens.tab_greatest_width)
            .pr(tokens.tab_close_margin)
            .rounded(tokens.tool_corner)
            .map(|place| {
                if is_active {
                    place
                        .bg(tokens.on)
                        .text_color(tokens.text)
                        .font_weight(tokens.title_weight)
                } else {
                    place
                        .text_color(tokens.quiet_text)
                        .hover(|style| style.bg(tokens.hovered))
                }
            })
            .drag_over::<DraggedTab>({
                let color = tokens.pressed;
                move |style, _, _, _| style.bg(color)
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                this.move_tab(&dragged.draft, index, cx);
            }))
            .child(title)
            .child(close)
    }

    fn warning(&self, index: usize) -> impl IntoElement + use<> {
        div()
            .debug_selector(|| format!("tab problem {index}"))
            .flex_none()
            .child(
                Icon::Warning
                    .draw(&self.tokens)
                    .text_color(self.tokens.text),
            )
    }

    fn choose_tab(
        &mut self,
        draft: &Entity<OpenDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.draft == *draft) {
            self.show_tab(index, window, cx);
        }
    }

    /// The button beside tabs that don't all fit, and its menu while that's open.
    fn tab_menu_control(
        &self,
        looks: &[TabLook],
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let highlighted = self.tools.highlighted(MenuKind::Tabs);
        let button = control("all tabs", tokens)
            .debug_selector(|| "all tabs".into())
            .role(Role::Button)
            .aria_label(MENU_BUTTON)
            .aria_expanded(highlighted.is_some())
            .justify_center()
            .size(tokens.tool_size)
            .when(highlighted.is_some(), |button| button.bg(tokens.on))
            .tooltip(tooltip(MENU_BUTTON.into(), None, tokens))
            .on_click(cx.listener(|this, event, window, cx| {
                this.open_menu(MenuKind::Tabs, event, window, cx);
            }))
            .child(Icon::ChevronDown.draw(tokens));
        div()
            .relative()
            .flex_none()
            .ml(tokens.tab_gap)
            .child(with_pointer(button, tokens))
            .children(highlighted.map(|highlighted| {
                controls::below(self.tab_menu(highlighted, looks, window, cx), tokens)
            }))
    }

    fn tab_menu(
        &self,
        highlighted: usize,
        looks: &[TabLook],
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tokens = &self.tokens;
        let active = self.active_index();
        let rows = looks.iter().enumerate().map(|(index, look)| {
            let row = MenuRow {
                label: look.name.to_string().into(),
                is_chosen: Some(Some(index) == active),
                is_highlighted: index == highlighted,
                shortcut: None,
                content: self.tab_menu_name(look),
            };
            row.draw(("tab row", index), tokens)
                .debug_selector(|| format!("tab row {index}"))
                .when_some(look.problem.clone(), |row, problem| {
                    row.aria_description(problem)
                })
                .flex_none()
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.highlight(index, cx);
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.choose_row(index, window, cx);
                }))
        });
        floating("tab menu", tokens)
            .debug_selector(|| "tab menu".into())
            .role(Role::Menu)
            .aria_label(MENU_BUTTON)
            .track_focus(self.tools.menu_focus())
            .mt(tokens.tool_gap)
            .w(tokens.tab_menu_width)
            .max_h(window.viewport_size().height - tokens.top_row_height - tokens.floating_margin)
            .p(tokens.menu_padding)
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.tab_row.menu_scroll)
            .children(rows)
    }

    fn tab_menu_name(&self, look: &TabLook) -> AnyElement {
        let tokens = &self.tokens;
        let warning = look.problem.as_ref();
        div()
            .flex()
            .items_center()
            .gap(tokens.tab_gap)
            .children(warning.map(|_| Icon::Warning.draw(tokens).text_color(tokens.text)))
            .child(look.name.draw(tokens))
            .into_any_element()
    }
}
