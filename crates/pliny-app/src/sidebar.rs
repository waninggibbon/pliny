use std::{
    collections::{HashMap, HashSet},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, EntityId, EventEmitter,
    FocusHandle, Hsla, InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListOffset,
    ListState, MouseButton, ParentElement as _, Pixels, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Task, Window, actions, div, list,
    prelude::FluentBuilder as _, px,
};
use pliny_core::{DraftList, FileAccess, FileError, FileVersion, count_words, list_drafts};
use pliny_doc::Outline;

use crate::{
    bars::{self, WindowTokens, WordCount, with_separators},
    controls::{
        Icon, IconButton, control, keep_focus, shortcut, shortcut_in, tooltip, with_focus,
        with_pointer,
    },
    launch::{AddFolder, NewDraft},
    mac_files::real_path,
    open_draft::log,
    planets,
    tab_row::draft_title,
    toolbar::step,
};

const KEY_CONTEXT: &str = "Sidebar";
const ROWS_KEY_CONTEXT: &str = "SidebarRows";

const ADD_FOLDER: &str = "Add Folder…";
const ADD_FOLDER_HINT: &str = "Add a folder to the sidebar";
const REMOVE_FOLDER: &str = "Remove from sidebar";
const NEW_DRAFT: &str = "New draft";
/// The text before the first heading.
const OPENING: &str = "Opening";

/// How many files are read before their word counts show.
const COUNTED_TOGETHER: usize = 50;

actions!(
    sidebar,
    [
        RowBelow,
        RowAbove,
        FirstRow,
        LastRow,
        /// Opens a closed row, or else goes to the one below.
        GoIn,
        /// Closes an open row, or else goes to the one that it's in.
        GoOut,
        ChooseRow,
        /// Takes the highlighted folder out of the sidebar, if it's one of the listed ones.
        RemoveFolder,
        NextControl,
        PreviousControl,
        LeaveSidebar,
    ]
);

/// Call this before the keys of menus are added, because the later of two bindings wins.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", RowBelow, Some(KEY_CONTEXT)),
        KeyBinding::new("up", RowAbove, Some(KEY_CONTEXT)),
        KeyBinding::new("home", FirstRow, Some(KEY_CONTEXT)),
        KeyBinding::new("end", LastRow, Some(KEY_CONTEXT)),
        KeyBinding::new("right", GoIn, Some(KEY_CONTEXT)),
        KeyBinding::new("left", GoOut, Some(KEY_CONTEXT)),
        KeyBinding::new("enter", ChooseRow, Some(ROWS_KEY_CONTEXT)),
        KeyBinding::new("delete", RemoveFolder, Some(ROWS_KEY_CONTEXT)),
        KeyBinding::new("backspace", RemoveFolder, Some(ROWS_KEY_CONTEXT)),
        KeyBinding::new("tab", NextControl, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousControl, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", LeaveSidebar, Some(KEY_CONTEXT)),
    ]);
}

/// The drafts of the listed folders and the sections of the draft that shows.
///
/// It only looks at files. The window tells it about the open drafts, and does what its events say.
/// It draws again only when something in it changes, and not at every key in the text.
pub(crate) struct Sidebar {
    files: Arc<dyn FileAccess>,
    tokens: WindowTokens,
    /// From the top down. None of them is inside another, so no draft shows twice.
    folders: Vec<Folder>,
    last_folder_id: u64,
    open: OpenDrafts,
    /// The listed folders and the groups that are closed.
    closed_groups: HashSet<Arc<Path>>,
    /// The drafts whose sections are hidden.
    closed_drafts: HashSet<EntityId>,
    /// The folder that the writer added last, with the id of the listed one that shows it. Its row
    /// can be missing until that one's drafts are listed, so it's highlighted again then.
    added: Option<(u64, PathBuf)>,

    rows: Vec<Row>,
    list: ListState,
    /// The row that the keys act on.
    highlighted: usize,
    /// Whether the next frame has to scroll to that row.
    is_highlighted_wanted: bool,
    is_choosing_planet: bool,
    planet_focus: FocusHandle,
    rows_focus: FocusHandle,
    new_focus: FocusHandle,
    /// Of the button that adds the first folder.
    folder_focus: FocusHandle,
    /// Of the button below the rows that adds another folder.
    another_focus: FocusHandle,
}

#[derive(Clone, Debug)]
pub(crate) enum SidebarEvent {
    Open(PathBuf),
    /// Goes to the text of the draft that shows.
    ShowCurrent,
    GoToPart {
        draft: EntityId,
        part: usize,
    },
    /// Opens the planets below their button.
    ChoosePlanet(ClickEvent),
    NewDraft,
    ChooseFolder,
    /// A folder was added or removed. This also follows one that was added again, because the
    /// writer wants everything about it read again.
    FoldersChanged,
    Leave,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

/// What the sidebar has to know about the drafts in tabs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpenDrafts {
    /// The words in the text of each draft that has a file.
    pub words: Vec<(PathBuf, usize)>,
    pub current: CurrentDraft,
}

/// The draft that shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CurrentDraft {
    pub id: EntityId,
    pub path: Option<PathBuf>,
    pub title: SharedString,
    pub words: Option<usize>,
    pub outline: Arc<Outline>,
    /// The part with the cursor.
    pub part: Option<usize>,
}

/// One of the folders that the writer put in the sidebar.
struct Folder {
    /// Stays the same for as long as the folder is listed.
    id: u64,
    /// As it's remembered. The groups and drafts in it have paths without links.
    path: Arc<Path>,
    content: Content,
    /// The words in files, and nothing for one that isn't text. They count for as long as the file
    /// has the same version.
    counted: HashMap<Arc<Path>, (FileVersion, Option<usize>)>,
    /// Lists the files and then counts their words.
    looking: Option<Task<()>>,
    /// Whether something can have changed since `looking` started.
    has_to_look_again: bool,
}

enum Content {
    /// Nobody has seen it yet.
    Unknown,
    Listed {
        groups: Vec<Group>,
        is_cut: bool,
    },
    Unreadable(FileError),
}

struct Group {
    folder: Arc<Path>,
    /// Nothing for the listed folder itself.
    name: Option<SharedString>,
    files: Vec<ListedFile>,
    is_unreadable: bool,
}

struct ListedFile {
    path: Arc<Path>,
    title: SharedString,
    version: Option<FileVersion>,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: RowId,
    name: SharedString,
    /// From 1 on.
    level: usize,
    /// Nothing if there's nothing in it.
    is_open: Option<bool>,
    is_current: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum RowId {
    /// One of the listed folders, by the path it's remembered with.
    Folder(Arc<Path>),
    Group(Arc<Path>),
    /// Nothing for the draft that shows if it isn't in the list of files.
    Draft(Option<Arc<Path>>),
    /// Of the draft that shows.
    Part(usize),
    /// Something to say about a listed folder or a group.
    Note(Arc<Path>, Note),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Note {
    Looking,
    Unreadable,
    Cut,
    Empty,
}

impl Folder {
    fn new(id: u64, path: Arc<Path>) -> Self {
        Self {
            id,
            path,
            content: Content::Unknown,
            counted: HashMap::new(),
            looking: None,
            has_to_look_again: false,
        }
    }

    fn groups(&self) -> &[Group] {
        match &self.content {
            Content::Listed { groups, .. } => groups,
            Content::Unknown | Content::Unreadable(_) => &[],
        }
    }

    fn is_readable(&self) -> bool {
        !matches!(self.content, Content::Unreadable(_))
    }

    /// Whether a path without links is this folder or in it, as far as its drafts are listed.
    fn has(&self, path: &Path) -> bool {
        let own = self
            .groups()
            .first()
            .map_or(&*self.path, |own| &*own.folder);
        path.starts_with(own)
    }

    /// The files whose words aren't known, in the order of the list.
    fn uncounted(&self) -> Vec<(Arc<Path>, FileVersion)> {
        let files = self.groups().iter().flat_map(|group| &group.files);
        let files = files.filter_map(|file| Some((file.path.clone(), file.version?)));
        let is_unknown = |(path, version): &(Arc<Path>, FileVersion)| {
            let counted = self.counted.get(path);
            counted.is_none_or(|(counted, _)| counted != version)
        };
        files.filter(is_unknown).collect()
    }

    fn name(&self) -> SharedString {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        name.to_string_lossy().into_owned().into()
    }

    /// What there is to say about the folder as a whole.
    fn note(&self) -> Option<(Note, SharedString)> {
        Some(match &self.content {
            Content::Unknown => (Note::Looking, "Looking for drafts…".into()),
            Content::Unreadable(error) => {
                let message = match error {
                    FileError::Gone => {
                        "This folder is gone. It was moved, renamed or deleted, or its disk \
                         isn't there."
                            .into()
                    }
                    FileError::NoPermission => "Your account can't read this folder.".into(),
                    error => format!("This folder can't be read: {error}").into(),
                };
                (Note::Unreadable, message)
            }
            Content::Listed { is_cut: true, .. } => (
                Note::Cut,
                "There's too much in this folder to show it all. The drafts deepest inside it \
                 are left out."
                    .into(),
            ),
            Content::Listed { groups, .. } => {
                let mut groups = groups.iter();
                let is_empty = groups.all(|group| group.files.is_empty() && !group.is_unreadable);
                if !is_empty {
                    return None;
                }
                (Note::Empty, "There are no drafts in this folder.".into())
            }
        })
    }
}

/// Makes what shows of a list. This can be long, so it isn't for the thread that draws the window.
fn groups(folder: &Path, list: DraftList) -> Vec<Group> {
    let groups = list.groups.into_iter().map(|group| {
        let inside = group.folder.strip_prefix(folder).unwrap_or(&group.folder);
        let name = inside.to_string_lossy().into_owned();
        let files = group.drafts.into_iter().map(|draft| ListedFile {
            title: draft_title(&draft.path).into(),
            path: draft.path.into(),
            version: draft.version,
        });
        Group {
            files: files.collect(),
            name: (!name.is_empty()).then(|| name.into()),
            is_unreadable: group.problem.is_some(),
            folder: group.folder.into(),
        }
    });
    groups.collect()
}

/// A path without links if the disk gives one, so that two spellings of a folder are the same.
fn real_or_same(path: &Path) -> PathBuf {
    real_path(path).unwrap_or_else(|_| path.into())
}

impl Sidebar {
    pub fn new(
        files: Arc<dyn FileAccess>,
        folders: Vec<PathBuf>,
        open: OpenDrafts,
        tokens: WindowTokens,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            files,
            tokens,
            folders: Vec::new(),
            last_folder_id: 0,
            open,
            closed_groups: HashSet::new(),
            closed_drafts: HashSet::new(),
            added: None,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(0.)),
            highlighted: 0,
            is_highlighted_wanted: false,
            is_choosing_planet: false,
            planet_focus: cx.focus_handle(),
            rows_focus: cx.focus_handle(),
            new_focus: cx.focus_handle(),
            folder_focus: cx.focus_handle(),
            another_focus: cx.focus_handle(),
        };
        for folder in folders {
            let id = this.next_folder_id();
            this.folders.push(Folder::new(id, folder.into()));
        }
        this.read_rows(cx);
        this.look(cx);
        this
    }

    fn next_folder_id(&mut self) -> u64 {
        self.last_folder_id += 1;
        self.last_folder_id
    }

    pub fn set_tokens(&mut self, tokens: WindowTokens, cx: &mut Context<Self>) {
        self.tokens = tokens;
        cx.notify();
    }

    /// Says whether the planets below their button are open.
    pub fn planets_opened(&mut self, is_open: bool, cx: &mut Context<Self>) {
        if self.is_choosing_planet != is_open {
            self.is_choosing_planet = is_open;
            cx.notify();
        }
    }

    /// The listed folders from the top down, as they're to be remembered.
    pub fn folders(&self) -> Vec<PathBuf> {
        let folders = self.folders.iter();
        folders.map(|folder| folder.path.to_path_buf()).collect()
    }

    /// Where the writer most likely wants a draft that has no file yet: in the folder of the
    /// highlighted row, or else in the first listed one that can be read.
    pub fn folder_for_new_file(&self) -> Option<&Path> {
        let highlighted = self.rows.get(self.highlighted);
        let highlighted = highlighted.and_then(|row| match &row.id {
            RowId::Folder(path) | RowId::Group(path) | RowId::Note(path, _) => Some(&**path),
            RowId::Draft(path) => path.as_deref()?.parent(),
            RowId::Part(_) => None,
        });
        let is_readable = |path: &Path| {
            let mut folders = self.folders.iter();
            folders
                .any(|folder| folder.is_readable() && (*folder.path == *path || folder.has(path)))
        };
        let mut readable = self.folders.iter().filter(|folder| folder.is_readable());
        highlighted
            .filter(|path| is_readable(path))
            .or_else(|| Some(&*readable.next()?.path))
    }

    /// Lists a folder below the others, unless its drafts show already. A folder inside a listed
    /// one only has its group opened, and one around listed ones takes their place. Then its row
    /// is highlighted, and `SidebarEvent::FoldersChanged` follows in every case.
    pub fn add_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let listed: Vec<Arc<Path>> = self.folders.iter().map(|it| it.path.clone()).collect();
        let resolving = cx.background_spawn(async move {
            let listed = listed.into_iter().map(|path| {
                let real = real_or_same(&path);
                (path, real)
            });
            (real_or_same(&path), listed.collect::<Vec<_>>())
        });
        cx.spawn(async move |this, cx| {
            let (path, listed) = resolving.await;
            log(this.update(cx, |this, cx| this.place_folder(path, &listed, cx)));
        })
        .detach();
    }

    /// `path` has no links. `listed` has the same for the folders that were listed when the writer
    /// chose it.
    fn place_folder(
        &mut self,
        path: PathBuf,
        listed: &[(Arc<Path>, PathBuf)],
        cx: &mut Context<Self>,
    ) {
        let real = |folder: &Folder| {
            let mut listed = listed.iter();
            let found = listed.find(|(listed, _)| *listed == folder.path);
            found.map_or_else(|| folder.path.to_path_buf(), |(_, real)| real.clone())
        };
        let around = self.folders.iter().find(|it| path.starts_with(real(it)));
        let id = if let Some(around) = around {
            let (id, around) = (around.id, around.path.clone());
            self.closed_groups.remove(&around);
            self.closed_groups.remove(path.as_path());
            id
        } else {
            let mut inside = self.folders.iter();
            let place = inside.position(|it| real(it).starts_with(&path));
            self.folders.retain(|it| !real(it).starts_with(&path));
            let id = self.next_folder_id();
            let place = place.unwrap_or(self.folders.len()).min(self.folders.len());
            self.folders
                .insert(place, Folder::new(id, path.as_path().into()));
            id
        };
        self.added = Some((id, path));
        self.read_rows(cx);
        self.highlight_added(cx);
        self.look_at(id, cx);
        cx.emit(SidebarEvent::FoldersChanged);
    }

    /// Highlights the row of the folder that was added last. For a listed one that's its own
    /// row. For one inside a listed folder it's the group that it shows as, or the first group
    /// inside it, or else the listed folder.
    fn highlight_added(&mut self, cx: &mut Context<Self>) {
        let Some((id, added)) = &self.added else {
            return;
        };
        let Some(around) = self.folders.iter().find(|folder| folder.id == *id) else {
            return;
        };
        let own = around
            .groups()
            .first()
            .map_or(&around.path, |own| &own.folder);
        let is_listed = **own == **added || *around.path == **added;
        let position = |is_wanted: &dyn Fn(&RowId) -> bool| {
            let mut rows = self.rows.iter();
            rows.position(|row| is_wanted(&row.id))
        };
        let group = || {
            position(&|id| matches!(id, RowId::Group(group) if **group == **added)).or_else(|| {
                position(&|id| matches!(id, RowId::Group(group) if group.starts_with(added)))
            })
        };
        let group = if is_listed { None } else { group() };
        let index = group.or_else(|| {
            position(&|id| matches!(id, RowId::Folder(folder) if *folder == around.path))
        });
        if let Some(index) = index {
            self.highlight(index, cx);
        }
    }

    /// Takes a listed folder out of the sidebar. Nothing on the disk changes, and its drafts stay
    /// open.
    pub fn remove_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(index) = self.folders.iter().position(|it| *it.path == *path) else {
            return;
        };
        let folder = self.folders.remove(index);
        self.closed_groups.remove(&folder.path);
        for group in folder.groups() {
            self.closed_groups.remove(&group.folder);
        }
        self.read_rows(cx);
        cx.emit(SidebarEvent::FoldersChanged);
    }

    fn remove_highlighted(&mut self, cx: &mut Context<Self>) {
        let row = self.rows.get(self.highlighted);
        if let Some(RowId::Folder(path)) = row.map(|row| row.id.clone()) {
            self.remove_folder(&path, cx);
        }
    }

    /// Finds out what's in the folders now. Files that haven't changed aren't read again.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.folders.iter().map(|folder| folder.id).collect();
        for id in ids {
            self.look_at(id, cx);
        }
    }

    fn folder_mut(&mut self, id: u64) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|folder| folder.id == id)
    }

    /// Looks through one folder on another thread, so that a slow one holds up nothing else.
    fn look_at(&mut self, id: u64, cx: &mut Context<Self>) {
        let files = self.files.clone();
        let Some(folder) = self.folder_mut(id) else {
            return;
        };
        if folder.looking.is_some() {
            folder.has_to_look_again = true;
            return;
        }
        folder.has_to_look_again = false;
        let path = folder.path.clone();
        let listing = cx.background_spawn({
            let files = files.clone();
            async move {
                // Open drafts have paths like this too.
                let folder = real_path(&path)?;
                let list = list_drafts(&*files, &folder)?;
                let is_cut = list.is_cut;
                Ok((groups(&folder, list), is_cut))
            }
        });
        // This goes with the folder, so what it finds can't end up in another one.
        folder.looking = Some(cx.spawn(async move |this, cx| {
            let listed = listing.await;
            let uncounted = this.update(cx, |this, cx| this.listed(id, listed, cx));
            let uncounted = match uncounted {
                Ok(uncounted) => uncounted,
                Err(error) => return log(Err(error)),
            };
            for some in uncounted.chunks(COUNTED_TOGETHER) {
                let counting = cx.background_spawn({
                    let (some, files) = (some.to_vec(), files.clone());
                    async move {
                        let counted = some.into_iter().filter_map(|(path, version)| {
                            let words = match count_words(&*files, &path) {
                                Ok(words) => Some(words),
                                Err(FileError::NotText) => None,
                                // Another look can have more luck with the same version.
                                Err(_) => return None,
                            };
                            Some((path, (version, words)))
                        });
                        counted.collect::<Vec<_>>()
                    }
                });
                let counted = counting.await;
                let shown = this.update(cx, |this, cx| {
                    if let Some(folder) = this.folder_mut(id) {
                        folder.counted.extend(counted);
                    }
                    cx.notify();
                });
                if shown.is_err() {
                    return log(shown);
                }
            }
            log(this.update(cx, |this, cx| {
                let Some(folder) = this.folder_mut(id) else {
                    return;
                };
                folder.looking = None;
                if folder.has_to_look_again {
                    this.look_at(id, cx);
                }
            }));
        }));
    }

    /// Returns the files whose words have to be counted.
    fn listed(
        &mut self,
        id: u64,
        listed: Result<(Vec<Group>, bool), FileError>,
        cx: &mut Context<Self>,
    ) -> Vec<(Arc<Path>, FileVersion)> {
        let Some(folder) = self.folder_mut(id) else {
            return Vec::new();
        };
        folder.content = match listed {
            Ok((groups, is_cut)) => Content::Listed { groups, is_cut },
            Err(error) => Content::Unreadable(error),
        };
        if let Content::Listed { groups, .. } = &folder.content {
            let files = groups.iter().flat_map(|group| &group.files);
            let paths: HashSet<&Arc<Path>> = files.map(|file| &file.path).collect();
            folder.counted.retain(|path, _| paths.contains(path));
        }
        let uncounted = folder.uncounted();
        self.read_rows(cx);
        if self.added.as_ref().is_some_and(|(added, _)| *added == id) {
            self.highlight_added(cx);
            self.added = None;
        }
        uncounted
    }

    /// Takes in what changed about the open drafts.
    pub fn show_drafts(&mut self, open: OpenDrafts, cx: &mut Context<Self>) {
        if self.open == open {
            return;
        }
        let before = mem::replace(&mut self.open, open).current;
        let current = &self.open.current;
        let is_other = (before.id, &before.path) != (current.id, &current.path);
        let has_other_rows = before.title != current.title || before.outline != current.outline;
        if is_other && let Some((folder, group)) = self.current_group() {
            self.closed_groups.remove(&folder);
            self.closed_groups.remove(&group);
        }
        if is_other || has_other_rows {
            self.read_rows(cx);
        }
        if is_other && let Some(index) = self.rows.iter().position(|row| row.is_current) {
            self.highlighted = index;
            self.is_highlighted_wanted = true;
        }
        cx.notify();
    }

    /// The listed folder that has the draft that shows, and the folder in it that the draft is
    /// right inside.
    fn current_group(&self) -> Option<(Arc<Path>, Arc<Path>)> {
        let current = self.open.current.path.as_deref()?;
        self.folders.iter().find_map(|folder| {
            let has_current =
                |group: &&Group| group.files.iter().any(|file| *file.path == *current);
            let group = folder.groups().iter().find(has_current)?;
            Some((folder.path.clone(), group.folder.clone()))
        })
    }

    /// Works out the rows again. This has to follow every change to which ones there are.
    fn read_rows(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        if self.current_group().is_none() {
            self.add_current(None, 1, &mut rows);
        }
        for folder in &self.folders {
            let is_open = !self.closed_groups.contains(&folder.path);
            rows.push(Row {
                id: RowId::Folder(folder.path.clone()),
                name: folder.name(),
                level: 1,
                is_open: Some(is_open),
                is_current: false,
            });
            if is_open {
                self.add_folder_rows(folder, &mut rows);
            }
        }
        self.set_rows(rows);
        cx.notify();
    }

    /// Adds what's below the row of a listed folder.
    fn add_folder_rows(&self, folder: &Folder, rows: &mut Vec<Row>) {
        let note = |path: &Arc<Path>, note: Note, name: SharedString, level: usize| Row {
            id: RowId::Note(path.clone(), note),
            name,
            level,
            is_open: None,
            is_current: false,
        };
        if let Some((kind, message)) = folder.note() {
            rows.push(note(&folder.path, kind, message, 2));
        }
        for group in folder.groups() {
            let mut level = 2;
            if let Some(name) = &group.name {
                level = 3;
                let is_open = !self.closed_groups.contains(&group.folder);
                rows.push(Row {
                    id: RowId::Group(group.folder.clone()),
                    name: name.clone(),
                    level: 2,
                    is_open: Some(is_open),
                    is_current: false,
                });
                if !is_open {
                    continue;
                }
            }
            if group.is_unreadable {
                let message = "Pliny can't read this folder.".into();
                rows.push(note(&group.folder, Note::Unreadable, message, level));
            }
            for file in &group.files {
                if self.open.current.path.as_deref() == Some(&*file.path) {
                    self.add_current(Some(file.path.clone()), level, rows);
                } else {
                    rows.push(Row {
                        id: RowId::Draft(Some(file.path.clone())),
                        name: file.title.clone(),
                        level,
                        is_open: None,
                        is_current: false,
                    });
                }
            }
        }
    }

    fn add_current(&self, path: Option<Arc<Path>>, level: usize, rows: &mut Vec<Row>) {
        let current = &self.open.current;
        let parts = current.outline.parts();
        let is_open = !self.closed_drafts.contains(&current.id);
        rows.push(Row {
            id: RowId::Draft(path),
            name: current.title.clone(),
            level,
            is_open: (!parts.is_empty()).then_some(is_open),
            is_current: true,
        });
        if is_open {
            rows.extend(parts.iter().enumerate().map(|(index, part)| Row {
                id: RowId::Part(index),
                name: part.title.clone().map_or(OPENING.into(), Into::into),
                level: level + 1 + part.depth,
                is_open: None,
                is_current: false,
            }));
        }
    }

    /// The same rows stay highlighted and at the top, if they're still there.
    fn set_rows(&mut self, rows: Vec<Row>) {
        if rows == self.rows {
            return;
        }
        let before = mem::replace(&mut self.rows, rows);
        let place = |row: &Row| self.rows.iter().position(|it| it.id == row.id);
        let highlighted = before.get(self.highlighted).and_then(place);
        let top = self.list.logical_scroll_top();
        let is_scrolled = top.item_ix > 0 || top.offset_in_item > px(0.);
        let mut below = before.iter().skip(top.item_ix);
        let new_top = below.find_map(place).filter(|_| is_scrolled);
        self.highlighted = highlighted
            .unwrap_or(self.highlighted)
            .min(self.rows.len().saturating_sub(1));
        self.list.reset(self.rows.len());
        if let Some(item_ix) = new_top {
            self.list.scroll_to(ListOffset { item_ix, ..top });
        }
    }

    /// Scrolls to the highlighted row, unless it's on screen. The list knows the height of a row only
    /// once it has drawn it, so this doesn't ask it.
    fn reveal_highlighted(&mut self, window: &Window) {
        if !mem::take(&mut self.is_highlighted_wanted) {
            return;
        }
        let height = |index| {
            let row = self.rows.get(index);
            row.map_or(px(0.), |row| self.greatest_height(row))
        };
        let tokens = &self.tokens;
        let mut space = self.list.viewport_bounds().size.height;
        if space == px(0.) {
            // The list hasn't been drawn. This leaves room for the button that adds a folder.
            space = window.viewport_size().height - tokens.top_row_height * 2.;
        }
        space -= tokens.bar_padding + tokens.side_padding;
        let index = self.highlighted;
        let top = self.list.logical_scroll_top();
        let mut item_ix = index;
        let mut taken = height(index);
        while item_ix > top.item_ix && taken + height(item_ix - 1) <= space {
            item_ix -= 1;
            taken += height(item_ix);
        }
        if item_ix > top.item_ix || index <= top.item_ix {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
    }

    fn greatest_height(&self, row: &Row) -> Pixels {
        let tokens = &self.tokens;
        match row.id {
            RowId::Folder(_) => tokens.sidebar_group_gap + tokens.sidebar_row_height,
            RowId::Group(_) => tokens.sidebar_group_gap + tokens.sidebar_group_height,
            RowId::Draft(_) if row.is_current => {
                tokens.sidebar_row_height + tokens.sidebar_line_height
            }
            RowId::Draft(_) => tokens.sidebar_row_height,
            // The longest note takes four lines.
            RowId::Note(..) => tokens.sidebar_row_height + tokens.sidebar_line_height * 3.,
            RowId::Part(_) => tokens.sidebar_part_height + tokens.sidebar_parts_margin,
        }
    }

    fn words(&self, row: &Row) -> Option<usize> {
        match &row.id {
            RowId::Draft(_) if row.is_current => self.open.current.words,
            RowId::Draft(path) => {
                let path = path.as_ref()?;
                let mut open = self.open.words.iter();
                let open = open.find(|(open, _)| *open == **path);
                let mut folders = self.folders.iter();
                open.map(|(_, words)| *words)
                    .or_else(|| folders.find_map(|folder| folder.counted.get(path))?.1)
            }
            RowId::Part(index) => {
                let part = self.open.current.outline.parts().get(*index)?;
                Some(part.words)
            }
            RowId::Folder(_) | RowId::Group(_) | RowId::Note(..) => None,
        }
    }

    /// Every row with its count. `>` is a closed row, `*` the draft that shows and `|` the section
    /// with the cursor.
    #[cfg(test)]
    pub fn described(&self) -> Vec<String> {
        let rows = self.rows.iter().map(|row| {
            let indent = "  ".repeat(row.level - 1);
            let closed = if row.is_open == Some(false) { "> " } else { "" };
            let words = self.words(row).map(|words| format!(" {words}"));
            let is_here = self.open.current.part.map(RowId::Part) == Some(row.id.clone());
            let marker = match (row.is_current, is_here) {
                (true, _) => " *",
                (_, true) => " |",
                _ => "",
            };
            let words = words.unwrap_or_default();
            format!("{indent}{closed}{}{words}{marker}", row.name)
        });
        rows.collect()
    }

    #[cfg(test)]
    pub fn highlighted_name(&self) -> &str {
        &self.rows[self.highlighted].name
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_highlighted_wanted = true;
        cx.notify();
        window.focus(&self.rows_focus, cx);
    }

    /// Whether the button that had the focus went away.
    pub fn has_lost_focus(&self, window: &Window) -> bool {
        !self.asks_for_folder() && self.folder_focus.is_focused(window)
    }

    pub fn has_focus(&self, window: &Window) -> bool {
        let mut focuses = [
            &self.planet_focus,
            &self.rows_focus,
            &self.new_focus,
            &self.folder_focus,
            &self.another_focus,
        ]
        .into_iter();
        focuses.any(|focus| focus.is_focused(window))
    }

    /// Whether no listed folder can be read, so that the button to add one shows.
    fn asks_for_folder(&self) -> bool {
        !self.folders.iter().any(Folder::is_readable)
    }

    fn step_control(&mut self, is_next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.asks_for_folder();
        let focuses = [
            Some(&self.planet_focus),
            Some(&self.new_focus),
            asks.then_some(&self.folder_focus),
            Some(&self.rows_focus),
            (!asks).then_some(&self.another_focus),
        ];
        let focuses: Vec<&FocusHandle> = focuses.into_iter().flatten().collect();
        let current = focuses.iter().position(|focus| focus.is_focused(window));
        let next = step(current.unwrap_or(0), focuses.len(), is_next);
        if let Some(focus) = focuses.get(next) {
            window.focus(focus, cx);
        }
    }

    fn highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        self.highlighted = index.min(self.rows.len().saturating_sub(1));
        self.is_highlighted_wanted = true;
        cx.notify();
    }

    fn go_in(&mut self, cx: &mut Context<Self>) {
        match self.rows.get(self.highlighted).and_then(|row| row.is_open) {
            Some(false) => self.open_or_close(self.highlighted, cx),
            Some(true) => self.highlight(self.highlighted + 1, cx),
            None => {}
        }
    }

    fn go_out(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.highlighted) else {
            return;
        };
        if row.is_open == Some(true) {
            self.open_or_close(self.highlighted, cx);
            return;
        }
        let mut above = self.rows.iter().take(self.highlighted);
        if let Some(index) = above.rposition(|above| above.level < row.level) {
            self.highlight(index, cx);
        }
    }

    /// Does nothing to a row with nothing in it.
    fn open_or_close(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        match (row.is_open, &row.id) {
            (Some(true), RowId::Folder(group) | RowId::Group(group)) => {
                self.closed_groups.insert(group.clone());
            }
            (Some(false), RowId::Folder(group) | RowId::Group(group)) => {
                self.closed_groups.remove(&group.clone());
            }
            (Some(true), _) => {
                self.closed_drafts.insert(self.open.current.id);
            }
            (Some(false), _) => {
                self.closed_drafts.remove(&self.open.current.id);
            }
            (None, _) => return,
        }
        self.highlighted = index;
        self.read_rows(cx);
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        self.highlighted = index;
        match &row.id {
            RowId::Folder(_) | RowId::Group(_) => self.open_or_close(index, cx),
            RowId::Draft(Some(path)) if !row.is_current => {
                cx.emit(SidebarEvent::Open(path.to_path_buf()));
            }
            RowId::Draft(_) => cx.emit(SidebarEvent::ShowCurrent),
            RowId::Part(part) => cx.emit(SidebarEvent::GoToPart {
                draft: self.open.current.id,
                part: *part,
            }),
            RowId::Note(..) => {}
        }
        cx.notify();
    }
}

impl Sidebar {
    fn head(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let new = IconButton {
            id: "new draft".into(),
            icon: Icon::Plus,
            name: NEW_DRAFT,
            shortcut: shortcut(&NewDraft, window, cx),
            is_on: None,
            is_dimmed: false,
        };
        let new = with_focus(new.draw(tokens), &self.new_focus, tokens)
            .debug_selector(|| "new draft".into())
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SidebarEvent::NewDraft)));
        bars::window_handle("sidebar head")
            .flex()
            .flex_none()
            .items_center()
            .gap(tokens.gap)
            .h(tokens.top_row_height)
            .pl(bars::after_sidebar_button(window.is_fullscreen(), tokens))
            .pr(tokens.side_padding)
            .child(self.planet_button(cx))
            .child(div().flex_1())
            .child(new)
    }

    fn planet_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tokens = &self.tokens;
        let button = control("planet", tokens)
            .debug_selector(|| "planet".into())
            .role(Role::Button)
            .aria_label("Planet")
            .aria_value(tokens.planet.name())
            .aria_expanded(self.is_choosing_planet)
            .justify_center()
            .when(self.is_choosing_planet, |button| button.bg(tokens.on))
            .tooltip(tooltip("Choose a planet".into(), None, tokens))
            .on_click(cx.listener(|_, event: &ClickEvent, _, cx| {
                cx.emit(SidebarEvent::ChoosePlanet(event.clone()));
            }))
            .child(planets::icon(tokens.planet, tokens));
        with_focus(with_pointer(button, tokens), &self.planet_focus, tokens)
    }

    /// Shows while there's no folder whose drafts can be listed.
    fn folder_button(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let tokens = &self.tokens;
        self.asks_for_folder().then(|| {
            let button = control("add folder", tokens)
                .debug_selector(|| "add folder".into())
                .role(Role::Button)
                .aria_label(ADD_FOLDER)
                .justify_center()
                .h(tokens.tool_size)
                .bg(tokens.control)
                .border_color(tokens.separator_line)
                .hover(|style| style.border_color(tokens.control_line))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(SidebarEvent::ChooseFolder);
                }))
                .child(ADD_FOLDER);
            div()
                .flex()
                .flex_none()
                .flex_col()
                .px(tokens.sidebar_text_margin)
                .py(tokens.gap)
                .child(with_focus(button, &self.folder_focus, tokens))
        })
    }

    /// Shows below the rows whenever `folder_button` doesn't show, so that a folder can always be
    /// added from the sidebar.
    fn another_folder_button(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let tokens = &self.tokens;
        let shortcut = shortcut(&AddFolder, window, cx);
        (!self.asks_for_folder()).then(|| {
            let button = with_pointer(control("add another folder", tokens), tokens)
                .debug_selector(|| "add another folder".into())
                .role(Role::Button)
                .aria_label(ADD_FOLDER)
                .when_some(shortcut.clone(), |button, shortcut| {
                    button.aria_keyshortcuts(shortcut)
                })
                .gap(tokens.sidebar_gap)
                .h(tokens.tool_size)
                .text_size(tokens.small_text_size)
                .text_color(tokens.quiet_text)
                .tooltip(tooltip(ADD_FOLDER_HINT.into(), shortcut, tokens))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(SidebarEvent::ChooseFolder);
                }))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .justify_center()
                        .w(tokens.sidebar_twist_width)
                        .child(Icon::Plus.draw(tokens)),
                )
                .child(ADD_FOLDER);
            div()
                .flex()
                .flex_none()
                .flex_col()
                .px(tokens.sidebar_padding)
                .pb(tokens.gap)
                .child(with_focus(button, &self.another_focus, tokens))
        })
    }

    fn row(
        &self,
        index: usize,
        is_focused: bool,
        remove_shortcut: Option<SharedString>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let tokens = &self.tokens;
        let words = self.words(row);
        let is_highlighted = is_focused && index == self.highlighted;
        let line = if is_highlighted {
            tokens.focus_line
        } else {
            tokens.clear
        };
        let count_label = words.map(|all| {
            let selected = None;
            WordCount { all, selected }.to_string()
        });
        let is_here = matches!(row.id, RowId::Part(part) if self.open.current.part == Some(part));
        let here_label = is_here.then(|| "The cursor is here".to_string());
        let labels: Vec<String> = count_label.into_iter().chain(here_label).collect();
        let description = labels.join(". ");
        let content = match &row.id {
            RowId::Folder(path) => {
                let remove = self.remove_button(index, row, path, is_highlighted, cx);
                let hint = tooltip(REMOVE_FOLDER.into(), remove_shortcut, tokens);
                self.folder_row(index, row, cx).child(remove.tooltip(hint))
            }
            RowId::Group(_) => self.group_row(index, row, cx),
            RowId::Draft(_) => self.draft_row(index, row, cx),
            RowId::Part(part) => self.part_row(*part, row, is_here),
            RowId::Note(..) => self.note_row(index, row),
        };
        let is_choosable = !matches!(row.id, RowId::Note(..));
        let is_head = matches!(row.id, RowId::Folder(_) | RowId::Group(_));
        let content = content
            .debug_selector(|| format!("row {}", row.name))
            .role(Role::TreeItem)
            .aria_label(row.name.clone())
            .aria_level(row.level)
            .aria_selected(row.is_current)
            .when_some(row.is_open, |content, is_open| {
                content.aria_expanded(is_open)
            })
            .aria_description(description)
            .when(is_highlighted, |content| content.aria_active_descendant())
            .on_mouse_down(MouseButton::Left, keep_focus)
            .rounded(tokens.tool_corner)
            .border(tokens.line_width)
            .border_color(line)
            .when(is_choosable, |content| {
                content
                    .hover(|style| {
                        style.bg(if row.is_current {
                            tokens.on
                        } else {
                            tokens.hovered
                        })
                    })
                    .active(|style| style.bg(tokens.pressed))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.choose(index, cx);
                    }))
            })
            .children(words.map(|words| {
                let color = if row.is_current {
                    tokens.quiet_text
                } else {
                    tokens.quietest_text
                };
                count(words, color, tokens)
            }));
        let is_part = |index: usize| {
            let row = self.rows.get(index);
            row.is_some_and(|row| matches!(row.id, RowId::Part(_)))
        };
        div()
            .px(tokens.sidebar_padding)
            .when(is_head && index > 0, |place| {
                place.pt(tokens.sidebar_group_gap)
            })
            .when(is_part(index) && !is_part(index + 1), |place| {
                place.pb(tokens.sidebar_parts_margin)
            })
            .child(content)
            .into_any_element()
    }

    /// The head of a listed folder. Its button shows under the mouse and on the highlighted row.
    fn folder_row(&self, index: usize, row: &Row, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        self.line(("folder", index), tokens.sidebar_row_height)
            .group(folder_hover(index))
            .text_size(tokens.sidebar_title_size)
            .font_weight(tokens.strong_weight)
            .child(self.twist(index, row, cx))
            .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
    }

    fn remove_button(
        &self,
        index: usize,
        row: &Row,
        folder: &Arc<Path>,
        is_highlighted: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tokens = &self.tokens;
        with_pointer(control(("remove folder", index), tokens), tokens)
            .debug_selector(|| format!("remove {}", row.name))
            .role(Role::Button)
            .aria_label(format!("Remove {} from the sidebar", row.name))
            .justify_center()
            .size(tokens.sidebar_line_height)
            .when(!is_highlighted, |remove| {
                remove
                    .opacity(0.)
                    .group_hover(folder_hover(index), |style| style.opacity(1.))
            })
            .on_click(cx.listener({
                let folder = folder.clone();
                move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.remove_folder(&folder, cx);
                }
            }))
            .child(Icon::Close.draw(tokens))
    }

    fn group_row(&self, index: usize, row: &Row, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        self.line(("group", index), tokens.sidebar_group_height)
            .text_size(tokens.small_text_size)
            .font_weight(tokens.title_weight)
            .text_color(tokens.quietest_text)
            .child(self.twist(index, row, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .child(row.name.clone()),
            )
    }

    fn draft_row(&self, index: usize, row: &Row, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        let name = div().flex_1().min_w_0().child(row.name.clone());
        let name = if row.is_current {
            name.font_weight(tokens.strong_weight)
                .line_clamp(2)
                .text_ellipsis()
        } else {
            name.truncate()
        };
        self.line(("draft", index), tokens.sidebar_row_height)
            .when(row.is_current, |line| line.bg(tokens.on))
            .child(self.twist(index, row, cx))
            .child(name)
    }

    fn part_row(&self, part: usize, row: &Row, is_here: bool) -> Stateful<Div> {
        let tokens = &self.tokens;
        let parts = self.open.current.outline.parts();
        let depth = parts.get(part).map_or(0, |part| part.depth) as f32;
        let marker = is_here.then(|| {
            div()
                .debug_selector(|| "current section".into())
                .size(tokens.sidebar_marker_size)
                .bg(tokens.writer)
        });
        let color = if is_here {
            tokens.text
        } else {
            tokens.quiet_text
        };
        self.line(("part", part), tokens.sidebar_part_height)
            .text_color(color)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(tokens.sidebar_twist_width)
                    .h(tokens.sidebar_line_height)
                    .children(marker),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(tokens.sidebar_part_indent * depth)
                    .truncate()
                    .child(row.name.clone()),
            )
    }

    /// Its text takes as many lines as it needs.
    fn note_row(&self, index: usize, row: &Row) -> Stateful<Div> {
        let tokens = &self.tokens;
        self.line(("note", index), tokens.sidebar_row_height)
            .pl(tokens.sidebar_twist_width + tokens.sidebar_gap)
            .text_size(tokens.small_text_size)
            .text_color(tokens.quietest_text)
            .child(div().flex_1().min_w_0().child(row.name.clone()))
    }

    /// A row that's one line high if its text is.
    fn line(&self, id: impl Into<gpui::ElementId>, height: Pixels) -> Stateful<Div> {
        let tokens = &self.tokens;
        let space = (height - tokens.sidebar_line_height) / 2. - tokens.line_width;
        div()
            .id(id)
            .flex()
            .items_start()
            .gap(tokens.sidebar_gap)
            .py(space)
            .pr(tokens.sidebar_text_margin - tokens.line_width)
            .line_height(tokens.sidebar_line_height)
    }

    /// The arrow that opens and closes a row, or the space for one.
    fn twist(&self, index: usize, row: &Row, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        let twist = div()
            .id("twist")
            .debug_selector(|| format!("twist {}", row.name))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(tokens.sidebar_twist_width)
            .h(tokens.sidebar_line_height);
        let Some(is_open) = row.is_open else {
            return twist;
        };
        let icon = if is_open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        twist
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.open_or_close(index, cx);
            }))
            .child(icon.draw(tokens).text_color(tokens.quietest_text))
    }
}

/// The name that ties the button of a listed folder to the mouse over its row.
fn folder_hover(index: usize) -> SharedString {
    format!("sidebar folder {index}").into()
}

fn count(words: usize, color: Hsla, tokens: &WindowTokens) -> Div {
    div()
        .flex_none()
        .text_size(tokens.small_text_size)
        .text_color(color)
        .child(with_separators(words))
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reveal_highlighted(window);
        let tokens = &self.tokens;
        let is_focused = self.rows_focus.is_focused(window);
        let remove_shortcut = shortcut_in(ROWS_KEY_CONTEXT, &RemoveFolder, window, cx);
        let rows = list(
            self.list.clone(),
            cx.processor(move |this, index, _, cx| {
                this.row(index, is_focused, remove_shortcut.clone(), cx)
            }),
        );
        let rows = div()
            .id("sidebar rows")
            .debug_selector(|| "sidebar rows".into())
            .role(Role::Tree)
            .aria_label("Drafts")
            .key_context(ROWS_KEY_CONTEXT)
            .track_focus(&self.rows_focus)
            .on_action(cx.listener(|this, _: &ChooseRow, _, cx| this.choose(this.highlighted, cx)))
            .on_action(cx.listener(|this, _: &RemoveFolder, _, cx| this.remove_highlighted(cx)))
            .flex_1()
            .min_h_0()
            .child(
                rows.size_full()
                    .pt(tokens.bar_padding)
                    .pb(tokens.side_padding),
            );
        div()
            .id("sidebar")
            .role(Role::Navigation)
            .aria_label("Sidebar")
            .key_context(KEY_CONTEXT)
            .on_mouse_down(MouseButton::Left, keep_focus)
            .on_action(cx.listener(|this, _: &RowBelow, _, cx| {
                this.highlight(this.highlighted + 1, cx);
            }))
            .on_action(cx.listener(|this, _: &RowAbove, _, cx| {
                this.highlight(this.highlighted.saturating_sub(1), cx);
            }))
            .on_action(cx.listener(|this, _: &FirstRow, _, cx| this.highlight(0, cx)))
            .on_action(cx.listener(|this, _: &LastRow, _, cx| this.highlight(usize::MAX, cx)))
            .on_action(cx.listener(|this, _: &GoIn, _, cx| this.go_in(cx)))
            .on_action(cx.listener(|this, _: &GoOut, _, cx| this.go_out(cx)))
            .on_action(cx.listener(|this, _: &NextControl, window, cx| {
                this.step_control(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousControl, window, cx| {
                this.step_control(false, window, cx);
            }))
            .on_action(cx.listener(|_, _: &LeaveSidebar, _, cx| cx.emit(SidebarEvent::Leave)))
            .flex()
            .flex_col()
            .size_full()
            .bg(tokens.surface)
            .border_r(tokens.line_width)
            .border_color(tokens.line)
            .font_family(tokens.font.clone())
            .text_size(tokens.text_size)
            .text_color(tokens.text)
            .child(self.head(window, cx))
            .children(self.folder_button(cx))
            .child(rows)
            .children(self.another_folder_button(window, cx))
    }
}
