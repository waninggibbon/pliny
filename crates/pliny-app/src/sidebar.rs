use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher as _},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable as _, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyBinding, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, MouseUpEvent,
    ParentElement as _, Pixels, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, actions, div, list,
    prelude::FluentBuilder as _, px,
};
use pliny_core::{
    DraftList, FileAccess, FileError, FileVersion, count_words, list_drafts, moved_path,
    name_to_edit, new_name,
};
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
    text_field::{Changed, TextField},
    toolbar::step,
};

const KEY_CONTEXT: &str = "Sidebar";
const ROWS_KEY_CONTEXT: &str = "SidebarRows";

const ADD_FOLDER: &str = "Add Folder…";
const ADD_FOLDER_HINT: &str = "Add a folder to the sidebar";
const REMOVE_FOLDER: &str = "Remove from sidebar";
const RENAME: &str = "Rename";
const NEW_FOLDER: &str = "New Folder";
const FIELD_KEY_CONTEXT: &str = "SidebarRows > TextField";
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
        /// Puts a field in place of the name of the highlighted draft or folder.
        RenameRow,
        /// Puts a field for the name of a new folder inside the highlighted one.
        NewFolder,
        /// Gives the draft or folder the name in the field, or creates the folder with that name.
        ApplyRename,
        CancelRename,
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
        KeyBinding::new("f2", RenameRow, Some(ROWS_KEY_CONTEXT)),
        KeyBinding::new("cmd-shift-n", NewFolder, Some(ROWS_KEY_CONTEXT)),
        KeyBinding::new("enter", ApplyRename, Some(FIELD_KEY_CONTEXT)),
        KeyBinding::new("escape", CancelRename, Some(FIELD_KEY_CONTEXT)),
        KeyBinding::new("tab", NextControl, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousControl, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", LeaveSidebar, Some(KEY_CONTEXT)),
    ]);
}

/// The drafts of the listed folders and the sections of the draft that shows.
///
/// It looks at files and creates folders, and asks the window to rename a file or a folder. The
/// window tells it about the open drafts, and does what its events say.
/// It draws again only when something in it changes, and not at every key in the text.
pub(crate) struct Sidebar {
    files: Arc<dyn FileAccess>,
    tokens: WindowTokens,
    /// From the top down. None of them is inside another, so no draft shows twice.
    folders: Vec<Folder>,
    last_folder_id: u64,
    open: OpenDrafts,
    /// The folders that are closed: listed ones as they're remembered, and the ones inside them by
    /// their paths without links. What's closed inside a closed folder stays in here, so it's
    /// still closed when that one opens.
    closed_groups: HashSet<Arc<Path>>,
    /// The drafts whose sections are hidden.
    closed_drafts: HashSet<EntityId>,
    /// The folder that the writer added last, with the id of the listed one that shows it. Its row
    /// can be missing until that one's drafts are listed, so it's highlighted again then.
    added: Option<(u64, PathBuf)>,
    renaming: Option<Renaming>,
    last_rename: u64,
    /// Whether the mouse button that went down last in the sidebar did so in the field for a name.
    is_field_clicked: bool,
    /// The row under the mouse, which shows its buttons.
    pointed: Option<RowId>,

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
    /// Answer it with `Sidebar::renamed`.
    Rename(RenameRequest),
    /// Something to tell the writer that has no place in the sidebar any more.
    Problem(SharedString),
    Leave,
}

/// A draft or a folder that the writer gave another name in the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RenameRequest {
    /// Tells it apart from the ones before.
    pub number: u64,
    /// A listed folder as it's remembered, or else a path without links.
    pub from: PathBuf,
    /// The whole new name.
    pub name: String,
    pub is_listed_folder: bool,
}

/// What a rename did.
#[derive(Clone, Debug)]
pub(crate) struct Moved {
    /// The path that the draft or folder has now.
    pub to: PathBuf,
    /// The old and the new path without links, which is what the paths of drafts and groups
    /// start with. There are none if a link got the name, because then nothing else has another
    /// path.
    pub unlinked: Option<(PathBuf, PathBuf)>,
}

/// The row whose name is a field: one that gets another name, or one for a folder that isn't
/// created yet.
struct Renaming {
    row: RowId,
    /// What gets the name, or the folder that the new one is created in.
    from: PathBuf,
    /// The whole name, with the ending that the field leaves out. A new folder has none.
    old_name: String,
    is_draft: bool,
    field: Entity<TextField>,
    /// Why the name in the field can't be used.
    problem: Option<SharedString>,
    /// The number of the request that has no answer yet, from the window for a rename and from
    /// the disk for a new folder. Until it has one, the field stays as it is.
    asked: Option<u64>,
    _field_events: [Subscription; 2],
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

/// A folder with the drafts right inside it. A listed folder has its own first, and each of the
/// others comes after the one that it's in and before the next one beside that.
struct Group {
    folder: Arc<Path>,
    /// Nothing for the listed folder itself.
    name: Option<SharedString>,
    /// How many folders it is inside the listed one, which is 0 for that one itself.
    depth: usize,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RowId {
    /// One of the listed folders, by the path it's remembered with.
    Folder(Arc<Path>),
    /// A folder inside a listed one.
    Group(Arc<Path>),
    /// The field for a folder that isn't created yet, by the folder that it will be in.
    NewFolder(Arc<Path>),
    /// Nothing for the draft that shows if it isn't in the list of files.
    Draft(Option<Arc<Path>>),
    /// Of the draft that shows.
    Part(usize),
    /// Something to say about a listed folder or a group.
    Note(Arc<Path>, Note),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

    /// The folder's path without links, once its drafts are listed.
    fn own(&self) -> &Path {
        let own = self.groups().first();
        own.map_or(&*self.path, |own| &*own.folder)
    }

    /// Whether a path without links is this folder or in it, as far as its drafts are listed.
    fn has(&self, path: &Path) -> bool {
        path.starts_with(self.own())
    }

    fn group(&self, folder: &Path) -> Option<&Group> {
        self.groups().iter().find(|group| *group.folder == *folder)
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
        folder_name(&self.path)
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
                let has_rows = |group: &Group| !group.files.is_empty() || group.name.is_some();
                if groups.iter().any(has_rows) {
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
        let depth = inside.components().count();
        let files = group.drafts.into_iter().map(|draft| ListedFile {
            title: draft_title(&draft.path).into(),
            path: draft.path.into(),
            version: draft.version,
        });
        Group {
            files: files.collect(),
            name: (depth > 0).then(|| folder_name(&group.folder)),
            depth,
            is_unreadable: group.problem.is_some(),
            folder: group.folder.into(),
        }
    });
    groups.collect()
}

fn folder_name(folder: &Path) -> SharedString {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    name.to_string_lossy().into_owned().into()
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
            renaming: None,
            last_rename: 0,
            is_field_clicked: false,
            pointed: None,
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
        if let Some(renaming) = &self.renaming {
            let tokens = self.tokens.clone();
            renaming
                .field
                .update(cx, |field, cx| field.set_tokens(tokens, cx));
        }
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
            RowId::Folder(path)
            | RowId::Group(path)
            | RowId::NewFolder(path)
            | RowId::Note(path, _) => Some(&**path),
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

    /// Lists a folder below the others, unless it shows already. For a folder inside a listed one,
    /// only the folders that it's in are opened, and one around listed ones takes their place.
    /// Then its row is highlighted, and `SidebarEvent::FoldersChanged` follows in every case.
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
            let (id, own) = (around.id, real(around));
            self.open_down_to(id, &own, &path);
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

    /// Opens a listed folder and every folder in it that's around `folder` or is `folder`. `own`
    /// is the listed folder's path without links, and so is `folder`.
    fn open_down_to(&mut self, id: u64, own: &Path, folder: &Path) {
        if let Some(listed) = self.folders.iter().find(|listed| listed.id == id) {
            self.closed_groups.remove(&listed.path);
        }
        let inside = folder.ancestors().take_while(|path| path.starts_with(own));
        for path in inside {
            self.closed_groups.remove(path);
        }
    }

    /// The row of a folder by its path without links, or else of the nearest folder around it
    /// that has a row. That's the listed folder's own row at the least.
    fn row_of_folder(&self, id: u64, folder: &Path) -> Option<usize> {
        let listed = self.folders.iter().find(|listed| listed.id == id)?;
        let position = |wanted: &dyn Fn(&RowId) -> bool| {
            let mut rows = self.rows.iter();
            rows.position(|row| wanted(&row.id))
        };
        let inside = folder
            .ancestors()
            .take_while(|path| path.starts_with(listed.own()) && *path != listed.own());
        let mut groups = inside.filter_map(|path| {
            position(&|id| matches!(id, RowId::Group(group) if **group == *path))
        });
        groups
            .next()
            .or_else(|| position(&|id| matches!(id, RowId::Folder(path) if *path == listed.path)))
    }

    /// Highlights the row of the folder that was added last, or of the nearest one around it if
    /// it has none.
    fn highlight_added(&mut self, cx: &mut Context<Self>) {
        let Some((id, added)) = &self.added else {
            return;
        };
        if let Some(index) = self.row_of_folder(*id, added) {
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
        if is_other {
            self.open_to_current();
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
    fn current_group(&self) -> Option<(&Folder, &Group)> {
        let current = self.open.current.path.as_deref()?;
        self.folders.iter().find_map(|folder| {
            let has_current =
                |group: &&Group| group.files.iter().any(|file| *file.path == *current);
            let group = folder.groups().iter().find(has_current)?;
            Some((folder, group))
        })
    }

    /// Opens every folder around the draft that shows, if it's in a listed one.
    fn open_to_current(&mut self) {
        let Some((folder, group)) = self.current_group() else {
            return;
        };
        let (id, own, group) = (folder.id, folder.own().to_path_buf(), group.folder.clone());
        self.open_down_to(id, &own, &group);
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

    /// The folder that the field for a new folder is in.
    fn new_folder_parent(&self) -> Option<&Arc<Path>> {
        match &self.renaming.as_ref()?.row {
            RowId::NewFolder(parent) => Some(parent),
            _ => None,
        }
    }

    /// Adds what's below the row of a listed folder: for each folder its drafts and then the
    /// folders inside it.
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
        let new_parent = self.new_folder_parent();
        let groups = folder.groups();
        let mut closed_depth = None;
        for (index, group) in groups.iter().enumerate() {
            if closed_depth.is_some_and(|closed| group.depth > closed) {
                continue;
            }
            closed_depth = None;
            let has_new = new_parent == Some(&group.folder);
            let level = group.depth + 2;
            if let Some(name) = &group.name {
                let next = groups.get(index + 1);
                let has_folders = next.is_some_and(|next| next.depth > group.depth);
                let has_rows =
                    has_folders || has_new || group.is_unreadable || !group.files.is_empty();
                let is_open = !self.closed_groups.contains(&group.folder);
                rows.push(Row {
                    id: RowId::Group(group.folder.clone()),
                    name: name.clone(),
                    level: level - 1,
                    is_open: has_rows.then_some(is_open),
                    is_current: false,
                });
                if !is_open {
                    closed_depth = Some(group.depth);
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
            if has_new {
                rows.push(Row {
                    id: RowId::NewFolder(group.folder.clone()),
                    name: NEW_FOLDER.into(),
                    level,
                    is_open: None,
                    is_current: false,
                });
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
            RowId::Group(_) | RowId::NewFolder(_) => {
                tokens.sidebar_group_gap + tokens.sidebar_group_height
            }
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
            RowId::Folder(_) | RowId::Group(_) | RowId::NewFolder(_) | RowId::Note(..) => None,
        }
    }

    /// Every row with its count, two spaces in for each folder or draft that it's in. `>` is a
    /// closed row, `*` the draft that shows and `|` the section with the cursor. A name that's a
    /// field is in brackets, with its problem after it.
    #[cfg(test)]
    pub fn described(&self, cx: &App) -> Vec<String> {
        let rows = self.rows.iter().map(|row| {
            let renaming = self.renaming.as_ref().filter(|it| it.row == row.id);
            let name = renaming.map_or(row.name.to_string(), |renaming| {
                let problem = renaming.problem.as_ref();
                let problem = problem.map(|problem| format!(" ({problem})"));
                let text = renaming.field.read(cx).text();
                format!("[{text}]{}", problem.unwrap_or_default())
            });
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
            format!("{indent}{closed}{name}{words}{marker}")
        });
        rows.collect()
    }

    #[cfg(test)]
    pub fn field(&self) -> Option<Entity<TextField>> {
        Some(self.renaming.as_ref()?.field.clone())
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

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        let mut focuses = [
            &self.planet_focus,
            &self.rows_focus,
            &self.new_focus,
            &self.folder_focus,
            &self.another_focus,
        ]
        .into_iter();
        focuses.any(|focus| focus.is_focused(window)) || self.is_in_field(window, cx)
    }

    fn is_in_field(&self, window: &Window, cx: &App) -> bool {
        let renaming = self.renaming.as_ref();
        renaming.is_some_and(|it| it.field.focus_handle(cx).is_focused(window))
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
            RowId::NewFolder(_) | RowId::Note(..) => {}
        }
        cx.notify();
    }
}

impl Sidebar {
    /// The file or folder of a row that can get another name. A draft without a file has none,
    /// and neither has a section or a note.
    fn path_to_rename<'a>(&'a self, row: &'a Row) -> Option<&'a Path> {
        match &row.id {
            RowId::Folder(path) | RowId::Group(path) | RowId::Draft(Some(path)) => Some(path),
            RowId::Draft(None) => self.open.current.path.as_deref(),
            RowId::Part(_) | RowId::NewFolder(_) | RowId::Note(..) => None,
        }
    }

    /// Closes the field that's open, which renames or creates if it can, and returns the place
    /// that the row at `index` has then. There's none if the field has to stay or the row is gone.
    fn leave_field_for(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let id = self.rows.get(index)?.id.clone();
        self.apply_rename(false, window, cx);
        if self.renaming.is_some() {
            return None;
        }
        self.index_of(&id)
    }

    fn index_of(&self, id: &RowId) -> Option<usize> {
        self.rows.iter().position(|row| row.id == *id)
    }

    /// Puts a field in place of a row's name, with all of the name selected. One that's open for
    /// another row closes first, and renames that one if it can.
    fn start_rename(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.leave_field_for(index, window, cx) else {
            return;
        };
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let Some(from) = self.path_to_rename(row) else {
            return;
        };
        let Some(old_name) = from.file_name().and_then(|name| name.to_str()) else {
            return;
        };
        let is_draft = matches!(row.id, RowId::Draft(_));
        let (row, from, old_name) = (row.id.clone(), from.to_path_buf(), old_name.to_string());
        self.open_field(row, from, old_name, is_draft, window, cx);
        self.highlight(index, cx);
    }

    /// The folder that a new one would be created in from a row, with the id of the listed folder
    /// that shows it. Only the row of a folder that could be read has one.
    fn folder_to_fill(&self, row: &Row) -> Option<(u64, Arc<Path>)> {
        self.folders.iter().find_map(|folder| {
            let group = match &row.id {
                RowId::Folder(path) if *path == folder.path => folder.groups().first()?,
                RowId::Group(path) => folder.group(path)?,
                _ => return None,
            };
            (!group.is_unreadable).then(|| (folder.id, group.folder.clone()))
        })
    }

    /// Opens a folder and puts a row with an empty field for a name below its drafts. One that's
    /// open for another row closes first.
    fn start_new_folder(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.leave_field_for(index, window, cx) else {
            return;
        };
        let row = self.rows.get(index);
        let Some((id, parent)) = row.and_then(|row| self.folder_to_fill(row)) else {
            return;
        };
        let listed = self.folders.iter().find(|listed| listed.id == id);
        let Some(own) = listed.map(|listed| listed.own().to_path_buf()) else {
            return;
        };
        self.open_down_to(id, &own, &parent);
        let row = RowId::NewFolder(parent.clone());
        let from = parent.to_path_buf();
        self.open_field(row.clone(), from, String::new(), false, window, cx);
        self.read_rows(cx);
        if let Some(index) = self.index_of(&row) {
            self.highlight(index, cx);
        }
    }

    /// Makes the field for a row's name and gives it the keys. It holds the part of `old_name`
    /// that the writer changes.
    fn open_field(
        &mut self,
        row: RowId,
        from: PathBuf,
        old_name: String,
        is_draft: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = match row {
            RowId::NewFolder(_) => "Name of the new folder",
            _ => "Name",
        };
        let field = cx.new(|cx| {
            let mut field = TextField::in_row(label, self.tokens.clone(), cx);
            field.set_text(name_to_edit(&old_name, is_draft), cx);
            field
        });
        let focus = field.focus_handle(cx);
        let events = [
            cx.on_blur(&focus, window, |this, window, cx| {
                // The writer can be fetching the name from another app.
                if window.is_window_active() {
                    this.apply_rename(false, window, cx);
                }
            }),
            cx.subscribe(&field, |this, _, _: &Changed, cx| {
                if let Some(renaming) = &mut this.renaming {
                    renaming.problem = None;
                    cx.notify();
                }
            }),
        ];
        self.renaming = Some(Renaming {
            row,
            from,
            old_name,
            is_draft,
            field,
            problem: None,
            asked: None,
            _field_events: events,
        });
        window.focus(&focus, cx);
    }

    /// Opens the field for the name of the draft that shows, if it has a file.
    pub fn rename_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_to_current();
        self.read_rows(cx);
        if let Some(index) = self.rows.iter().position(|row| row.is_current) {
            self.start_rename(index, window, cx);
        }
    }

    /// Asks for the name in the field, or creates the folder with it. With a name that can't be
    /// one, the field stays and says why if the writer is still in it, and otherwise closes as it
    /// does for the name that the row has.
    fn apply_rename(&mut self, stays_in_field: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = &self.renaming else {
            return;
        };
        if renaming.asked.is_some() {
            return;
        }
        let mut rows = self.rows.iter();
        let row = rows.find(|row| row.id == renaming.row);
        let path = row.and_then(|row| match &row.id {
            RowId::NewFolder(parent) => Some(&**parent),
            _ => self.path_to_rename(row),
        });
        if path != Some(renaming.from.as_path()) {
            // The row is gone, or stands for another file than when the field opened.
            self.close_field(window, cx);
            return;
        }
        let Some(renaming) = &mut self.renaming else {
            return;
        };
        let typed = renaming.field.read(cx).text().to_string();
        match new_name(&typed, &renaming.old_name, renaming.is_draft) {
            Ok(Some(name)) => {
                self.last_rename += 1;
                let number = self.last_rename;
                renaming.asked = Some(number);
                let from = renaming.from.clone();
                if matches!(renaming.row, RowId::NewFolder(_)) {
                    self.create_folder(number, from, name, window, cx);
                } else {
                    cx.emit(SidebarEvent::Rename(RenameRequest {
                        number,
                        from,
                        name,
                        is_listed_folder: matches!(renaming.row, RowId::Folder(_)),
                    }));
                }
            }
            Err(problem) if stays_in_field => {
                renaming.problem = Some(format!("{problem}.").into());
                cx.notify();
            }
            Ok(None) | Err(_) => self.close_field(window, cx),
        }
    }

    /// Takes the field away. The keys go to the rows again if they went to the field. The row
    /// for a new folder goes with its field, and the highlight to the folder that it was in.
    fn close_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_in_field(window, cx) {
            window.focus(&self.rows_focus, cx);
        }
        let closed = self.renaming.take();
        if let Some(RowId::NewFolder(parent)) = closed.map(|closed| closed.row) {
            let mut listed = self.folders.iter();
            let id = listed.find_map(|listed| listed.group(&parent).map(|_| listed.id));
            self.read_rows(cx);
            if let Some(index) = id.and_then(|id| self.row_of_folder(id, &parent)) {
                self.highlighted = index;
            }
        }
        self.is_highlighted_wanted = true;
        cx.notify();
    }

    /// Creates the folder on another thread, and then takes in how that went.
    fn create_folder(
        &mut self,
        number: u64,
        parent: PathBuf,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let creating = cx.background_spawn({
            let (files, parent, name) = (self.files.clone(), parent.clone(), name.clone());
            async move { files.create_folder(&parent, &name) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = creating.await;
            log(this.update_in(cx, |this, window, cx| {
                this.folder_created(number, &parent.join(name), result, window, cx);
            }));
        })
        .detach();
    }

    /// After a folder was created, its row is where the field was until the folder around it is
    /// looked through again, and it's highlighted if the field is still the one that asked. A
    /// folder that couldn't be created leaves the field with the reason if the writer is still in
    /// it.
    fn folder_created(
        &mut self,
        number: u64,
        folder: &Path,
        result: Result<(), FileError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_answered = |renaming: &mut Renaming| renaming.asked == Some(number);
        let renaming = self.renaming.take_if(is_answered);
        let was_in_field = renaming
            .as_ref()
            .is_some_and(|it| it.field.focus_handle(cx).is_focused(window));
        if let Err(error) = result {
            let problem: SharedString = match error {
                FileError::AlreadyExists => "That name is taken.".into(),
                error => format!("Pliny can't make the folder: {error}.").into(),
            };
            match renaming {
                Some(mut renaming) if was_in_field => {
                    renaming.asked = None;
                    renaming.problem = Some(problem);
                    self.renaming = Some(renaming);
                }
                _ => cx.emit(SidebarEvent::Problem(problem)),
            }
            self.read_rows(cx);
            return;
        }
        if was_in_field {
            window.focus(&self.rows_focus, cx);
        }
        let mut shown = None;
        for listed in &mut self.folders {
            let Content::Listed { groups, .. } = &mut listed.content else {
                continue;
            };
            let around = |group: &Group| Some(&*group.folder) == folder.parent();
            let Some(index) = groups.iter().position(around) else {
                continue;
            };
            if !groups.iter().any(|group| *group.folder == *folder) {
                let depth = groups.get(index).map_or(0, |around| around.depth) + 1;
                groups.insert(
                    (index + 1).min(groups.len()),
                    Group {
                        folder: folder.into(),
                        name: Some(folder_name(folder)),
                        depth,
                        files: Vec::new(),
                        is_unreadable: false,
                    },
                );
            }
            // What it finds can be from before the folder was there.
            listed.looking = None;
            listed.has_to_look_again = false;
            shown = Some(listed.id);
        }
        self.read_rows(cx);
        let row = RowId::Group(folder.into());
        if renaming.is_some()
            && let Some(index) = self.index_of(&row)
        {
            self.highlight(index, cx);
        }
        if let Some(id) = shown {
            self.look_at(id, cx);
        }
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_asked = |renaming: &Renaming| renaming.asked.is_some();
        if !self.renaming.as_ref().is_some_and(is_asked) {
            self.close_field(window, cx);
        }
    }

    /// A mouse button that went down in the sidebar came up there. The rows keep the focus where
    /// it is, so nothing else says that the writer left the field.
    ///
    /// The field closes only once the button is up and the click has done its work. What closing
    /// it does moves rows, and a click counts only if the button comes up on the row where it
    /// went down.
    fn mouse_went_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.as_ref().filter(|_| !self.is_field_clicked) else {
            return;
        };
        let field = renaming.field.entity_id();
        let this = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            log(this.update(cx, |this, cx| {
                let is_same = |renaming: &Renaming| renaming.field.entity_id() == field;
                let is_open = this.renaming.as_ref().is_some_and(is_same);
                if is_open && this.is_in_field(window, cx) {
                    window.focus(&this.rows_focus, cx);
                    this.apply_rename(false, window, cx);
                }
            }));
        });
    }

    /// The window's answer to `SidebarEvent::Rename`. After a rename that worked, everything here
    /// that had the old path has the new one, and `open` has the drafts as they're called now.
    /// The row is highlighted wherever it is then, if the field is still the one that asked.
    pub fn renamed(
        &mut self,
        request: &RenameRequest,
        result: Result<Moved, SharedString>,
        open: OpenDrafts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_answered = |renaming: &mut Renaming| renaming.asked == Some(request.number);
        let renaming = self.renaming.take_if(is_answered);
        let was_in_field = renaming
            .as_ref()
            .is_some_and(|it| it.field.focus_handle(cx).is_focused(window));
        let moved = match result {
            Ok(moved) => moved,
            Err(problem) => {
                match renaming {
                    Some(mut renaming) if was_in_field => {
                        renaming.asked = None;
                        renaming.problem = Some(problem);
                        self.renaming = Some(renaming);
                    }
                    _ => cx.emit(SidebarEvent::Problem(problem)),
                }
                cx.notify();
                return;
            }
        };
        if was_in_field {
            window.focus(&self.rows_focus, cx);
        }
        self.open = open;
        self.follow_rename(&request.from, &moved, cx);
        let unlinked = |path: &Arc<Path>| {
            let (from, to) = moved.unlinked.as_ref()?;
            Some(Arc::from(moved_path(path, from, to)?))
        };
        let row = renaming.and_then(|renaming| match renaming.row {
            RowId::Folder(_) => Some(RowId::Folder(moved.to.as_path().into())),
            RowId::Group(path) => unlinked(&path).map(RowId::Group),
            RowId::Draft(Some(path)) => Some(RowId::Draft(Some(unlinked(&path)?))),
            row => Some(row),
        });
        let index = row.and_then(|row| self.rows.iter().position(|it| it.id == row));
        if let Some(index) = index {
            self.highlight(index, cx);
        }
        if request.is_listed_folder {
            cx.emit(SidebarEvent::FoldersChanged);
        }
    }

    /// Gives everything that has the old path of a renamed draft or folder the new one, so that
    /// the rows have the new name before the folder is looked through again.
    fn follow_rename(&mut self, from: &Path, moved: &Moved, cx: &mut Context<Self>) {
        let unlinked = |path: &Path| {
            let (from, to) = moved.unlinked.as_ref()?;
            moved_path(path, from, to)
        };
        let mut changed = Vec::new();
        for folder in &mut self.folders {
            let mut has_changed = *folder.path == *from;
            if has_changed {
                folder.path = moved.to.as_path().into();
            }
            if let Content::Listed { groups, .. } = &mut folder.content {
                for group in groups.iter_mut() {
                    if let Some(path) = unlinked(&group.folder) {
                        group.folder = path.into();
                        has_changed = true;
                    }
                    for file in &mut group.files {
                        if let Some(path) = unlinked(&file.path) {
                            file.title = draft_title(&path).into();
                            file.path = path.into();
                            has_changed = true;
                        }
                    }
                }
                for group in groups.iter_mut().filter(|group| group.name.is_some()) {
                    group.name = Some(folder_name(&group.folder));
                }
            }
            let counted = mem::take(&mut folder.counted).into_iter();
            folder.counted = counted
                .map(|(path, count)| (unlinked(&path).map_or(path, Into::into), count))
                .collect();
            if has_changed {
                // What it finds can have the old name still.
                folder.looking = None;
                folder.has_to_look_again = false;
                changed.push(folder.id);
            }
        }
        let closed = mem::take(&mut self.closed_groups).into_iter();
        self.closed_groups = closed
            .map(|path| {
                if *path == *from {
                    moved.to.as_path().into()
                } else {
                    unlinked(&path).map_or(path, Into::into)
                }
            })
            .collect();
        self.read_rows(cx);
        for id in changed {
            self.look_at(id, cx);
        }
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

    fn row(&self, index: usize, is_focused: bool, hints: &Hints, cx: &Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let tokens = &self.tokens;
        let words = self.words(row);
        let is_highlighted = is_focused && index == self.highlighted;
        let renaming = self.renaming.as_ref().filter(|it| it.row == row.id);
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
        let field = renaming.map(|renaming| self.name_field(renaming, cx));
        let has_field = field.is_some();
        let can_rename = !has_field && self.path_to_rename(row).is_some();
        let shows_buttons = is_highlighted || self.pointed.as_ref() == Some(&row.id);
        let rename = (can_rename && shows_buttons).then(|| {
            let hint = tooltip(RENAME.into(), hints.rename.clone(), tokens);
            self.rename_button(row, cx).tooltip(hint)
        });
        let can_add = !has_field && shows_buttons && self.folder_to_fill(row).is_some();
        let add = can_add.then(|| {
            let hint = tooltip(NEW_FOLDER.into(), hints.new_folder.clone(), tokens);
            self.new_folder_button(row, hints.new_folder.clone(), cx)
                .tooltip(hint)
        });
        let content = match &row.id {
            RowId::Folder(path) => {
                let remove = (!has_field).then(|| {
                    let hint = tooltip(REMOVE_FOLDER.into(), hints.remove.clone(), tokens);
                    self.remove_button(index, row, path, is_highlighted, cx)
                        .tooltip(hint)
                });
                self.folder_row(index, row, field, cx)
                    .children(add)
                    .children(rename)
                    .children(remove)
            }
            RowId::Group(_) | RowId::NewFolder(_) => self
                .group_row(row, field, cx)
                .children(add)
                .children(rename),
            RowId::Draft(_) => self.draft_row(row, field, cx).children(rename),
            RowId::Part(part) => self.part_row(*part, row, is_here),
            RowId::Note(..) => self.note_row(row),
        };
        let is_choosable = !has_field && !matches!(row.id, RowId::Note(..) | RowId::NewFolder(_));
        // Only the folders right inside a listed one stand apart, so that what's in each of them
        // stays together.
        let is_head = match row.id {
            RowId::Folder(_) => true,
            RowId::Group(_) | RowId::NewFolder(_) => row.level == 2,
            _ => false,
        };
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
            .when(can_rename, |content| {
                let id = row.id.clone();
                content.on_hover(cx.listener(move |this, is_pointed: &bool, _, cx| {
                    if *is_pointed {
                        this.pointed = Some(id.clone());
                    } else if this.pointed.as_ref() == Some(&id) {
                        this.pointed = None;
                    }
                    cx.notify();
                }))
            })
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
                    .on_click(self.on_row_click(row, cx, |this, index, _, cx| {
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

    /// What a click on a row does. The rows can change between the frame that was clicked and the
    /// click, so this finds the row again and does nothing if it's gone.
    fn on_row_click(
        &self,
        row: &Row,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let id = row.id.clone();
        cx.listener(move |this, _: &ClickEvent, window, cx| {
            if let Some(index) = this.index_of(&id) {
                act(this, index, window, cx);
            }
        })
    }

    /// The same for a button in a row, whose click isn't one on the row.
    fn on_button_click(
        &self,
        row: &Row,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        self.on_row_click(row, cx, move |this, index, window, cx| {
            cx.stop_propagation();
            act(this, index, window, cx);
        })
    }

    /// The field for a row's new name, with why the name can't be used below it.
    fn name_field(&self, renaming: &Renaming, cx: &Context<Self>) -> AnyElement {
        let tokens = &self.tokens;
        let problem = renaming.problem.clone().map(|problem| {
            div()
                .id("name problem")
                .debug_selector(|| "name problem".into())
                .role(Role::Status)
                .aria_label(problem.clone())
                .pt(tokens.sidebar_gap)
                .text_size(tokens.small_text_size)
                .font_weight(FontWeight::NORMAL)
                .text_color(tokens.text)
                .whitespace_normal()
                .child(problem)
        });
        div()
            .flex_1()
            .min_w_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, _| this.is_field_clicked = true),
            )
            .text_color(tokens.text)
            .child(renaming.field.clone())
            .children(problem)
            .into_any_element()
    }

    /// The head of a listed folder. Its buttons show under the mouse and on the highlighted row.
    /// The one that removes it always has its place, and the others take some from the name.
    fn folder_row(
        &self,
        index: usize,
        row: &Row,
        field: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tokens = &self.tokens;
        let name = || {
            let name = div().flex_1().min_w_0().truncate();
            name.child(row.name.clone()).into_any_element()
        };
        self.line(row, tokens.sidebar_row_height)
            .group(folder_hover(index))
            .text_size(tokens.sidebar_title_size)
            .font_weight(tokens.strong_weight)
            .child(self.twist(row, cx))
            .child(field.unwrap_or_else(name))
    }

    /// Only the row under the mouse and the highlighted row have one, so that it takes no room
    /// from the names of the others.
    fn rename_button(&self, row: &Row, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        with_pointer(control("rename", tokens), tokens)
            .debug_selector(|| format!("rename {}", row.name))
            .role(Role::Button)
            .aria_label(format!("Rename {}", row.name))
            .justify_center()
            .size(tokens.sidebar_line_height)
            .on_click(self.on_button_click(row, cx, Self::start_rename))
            .child(Icon::Italic.draw(tokens))
    }

    /// For the row of a folder that can be read, under the mouse or highlighted.
    fn new_folder_button(
        &self,
        row: &Row,
        shortcut: Option<SharedString>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tokens = &self.tokens;
        with_pointer(control("new folder", tokens), tokens)
            .debug_selector(|| format!("new folder in {}", row.name))
            .role(Role::Button)
            .aria_label(format!("New folder in {}", row.name))
            .when_some(shortcut, |button, shortcut| {
                button.aria_keyshortcuts(shortcut)
            })
            .justify_center()
            .size(tokens.sidebar_line_height)
            .on_click(self.on_button_click(row, cx, Self::start_new_folder))
            .child(Icon::Plus.draw(tokens))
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

    /// A folder inside a listed one, or the field for a new one.
    fn group_row(&self, row: &Row, field: Option<AnyElement>, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        let name = || {
            let name = div().flex_1().min_w_0().truncate();
            name.child(row.name.clone()).into_any_element()
        };
        self.line(row, tokens.sidebar_group_height)
            .text_size(tokens.small_text_size)
            .font_weight(tokens.title_weight)
            .text_color(tokens.quietest_text)
            .child(self.twist(row, cx))
            .child(field.unwrap_or_else(name))
    }

    fn draft_row(&self, row: &Row, field: Option<AnyElement>, cx: &Context<Self>) -> Stateful<Div> {
        let tokens = &self.tokens;
        let name = || {
            let name = div().flex_1().min_w_0().child(row.name.clone());
            let name = if row.is_current {
                name.font_weight(tokens.strong_weight)
                    .line_clamp(2)
                    .text_ellipsis()
            } else {
                name.truncate()
            };
            name.into_any_element()
        };
        self.line(row, tokens.sidebar_row_height)
            .when(row.is_current, |line| line.bg(tokens.on))
            .child(self.twist(row, cx))
            .child(field.unwrap_or_else(name))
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
        self.line(row, tokens.sidebar_part_height)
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
    fn note_row(&self, row: &Row) -> Stateful<Div> {
        let tokens = &self.tokens;
        self.line(row, tokens.sidebar_row_height)
            .pl(self.indent(row) + tokens.sidebar_twist_width + tokens.sidebar_gap)
            .text_size(tokens.small_text_size)
            .text_color(tokens.quietest_text)
            .child(div().flex_1().min_w_0().child(row.name.clone()))
    }

    /// How far in a row starts: one step for each folder around it inside a listed one. A
    /// section starts where its draft does.
    fn indent(&self, row: &Row) -> Pixels {
        let level = match row.id {
            RowId::Part(part) => {
                let parts = self.open.current.outline.parts();
                let depth = parts.get(part).map_or(0, |part| part.depth);
                row.level.saturating_sub(depth + 1)
            }
            _ => row.level,
        };
        self.tokens.sidebar_part_indent * level.saturating_sub(2) as f32
    }

    /// A row that's one line high if its text is. It keeps what it knows about the mouse when
    /// other rows come and go above it, because its id is made from what it stands for.
    fn line(&self, row: &Row, height: Pixels) -> Stateful<Div> {
        let tokens = &self.tokens;
        let space = (height - tokens.sidebar_line_height) / 2. - tokens.line_width;
        let mut hasher = DefaultHasher::new();
        row.id.hash(&mut hasher);
        div()
            .id(("row", hasher.finish()))
            .flex()
            .items_start()
            .gap(tokens.sidebar_gap)
            .pl(self.indent(row))
            .py(space)
            .pr(tokens.sidebar_text_margin - tokens.line_width)
            .line_height(tokens.sidebar_line_height)
    }

    /// The arrow that opens and closes a row, or the space for one.
    fn twist(&self, row: &Row, cx: &Context<Self>) -> Stateful<Div> {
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
            .on_click(self.on_button_click(row, cx, |this, index, _, cx| {
                this.open_or_close(index, cx);
            }))
            .child(icon.draw(tokens).text_color(tokens.quietest_text))
    }
}

/// The name that ties the button of a listed folder to the mouse over its row.
fn folder_hover(index: usize) -> SharedString {
    format!("sidebar folder {index}").into()
}

/// The keys that the tooltips of a row's buttons name.
struct Hints {
    remove: Option<SharedString>,
    rename: Option<SharedString>,
    new_folder: Option<SharedString>,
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
        let hints = Hints {
            remove: shortcut_in(ROWS_KEY_CONTEXT, &RemoveFolder, window, cx),
            rename: shortcut_in(ROWS_KEY_CONTEXT, &RenameRow, window, cx),
            new_folder: shortcut_in(ROWS_KEY_CONTEXT, &NewFolder, window, cx),
        };
        let rows = list(
            self.list.clone(),
            cx.processor(move |this, index, _, cx| this.row(index, is_focused, &hints, cx)),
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
            .on_action(cx.listener(|this, _: &RenameRow, window, cx| {
                if this.renaming.is_none() {
                    this.start_rename(this.highlighted, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| {
                if this.renaming.is_none() {
                    this.start_new_folder(this.highlighted, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ApplyRename, window, cx| {
                this.apply_rename(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CancelRename, window, cx| {
                this.cancel_rename(window, cx);
            }))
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
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| {
                this.is_field_clicked = false;
            }))
            .capture_any_mouse_up(cx.listener(|this, _: &MouseUpEvent, window, cx| {
                this.mouse_went_up(window, cx);
            }))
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
