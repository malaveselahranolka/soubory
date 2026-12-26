//! Application state, navigation and input handling. Painting lives in paint.rs, Win32 plumbing in
//! win.rs, shell integration in shell.rs.
use crate::fsys::{self, Entry, SortKey};
use crate::geom::Rect;
use crate::gfx::Gfx;
use crate::groups::{self, GroupKey, Spot};
use crate::icons::Icons;
use crate::keys;
use crate::layout::{self, Col, Layout, LayoutIn};
use crate::panes;
use crate::sel::{History, Selection, TypeSelect};
use crate::sidebar::{self, Row};
use crate::theme::Theme;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::*, UI::Input::KeyboardAndMouse::*};

mod input;

#[derive(Clone, Debug, PartialEq)]
pub enum Loc {
    Folder(PathBuf),
    Computer,
    Recents,
    Tag(usize),
    Search {
        text: String,
        scope: Option<PathBuf>,
    },
    /// A shell namespace folder that is not a plain folder (Recycle Bin, Network, a phone).
    Shell {
        id: crate::shellns::ShellId,
        name: String,
    },
    /// What takes up space in `dir` (usage.rs); `files`: the biggest files instead of its children.
    Usage { dir: PathBuf, files: bool },
    /// Files of the same contents under the folder, in groups (dups.rs).
    Duplicates(PathBuf),
    /// The shelf: what the user put aside, wherever it lies (shelf.rs).
    Shelf,
    /// „Domů“: folders and favourites, drives and recent files.
    Home,
}

impl Loc {
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Loc::Folder(p) => Some(p),
            _ => None,
        }
    }
    /// The same place with its folder written as lists have it (`fsys::named`). What is done in a place goes
    /// by that path, so every place a tab comes to goes through here, whoever wrote it.
    pub fn named(mut self) -> Loc {
        if let Loc::Folder(p) | Loc::Usage { dir: p, .. } | Loc::Duplicates(p) | Loc::Search { scope: Some(p), .. } = &mut self {
            *p = fsys::named(p);
        }
        self
    }
    pub fn title(&self) -> String {
        match self {
            Loc::Folder(p) => fsys::display_name(p),
            Loc::Computer => "Tento počítač".into(),
            Loc::Recents => "Nedávné".into(),
            Loc::Tag(i) => crate::theme::TAGS[*i].1.into(),
            Loc::Search { text, .. } => format!("Hledání „{text}“"),
            Loc::Shell { name, .. } => name.clone(),
            Loc::Usage { dir, .. } => crate::usage::title(dir),
            Loc::Duplicates(root) => format!("Duplicity: {}", fsys::display_name(root)),
            Loc::Shelf => "Polička".into(),
            Loc::Home => "Domů".into(),
        }
    }
    /// Lists in an order of their own until the user sorts them (Tab::ranked): the best matches
    /// first, or as the place has them.
    fn has_rank(&self) -> bool {
        matches!(self, Loc::Search { .. } | Loc::Duplicates(_) | Loc::Shelf | Loc::Home)
    }
    /// A list of items that lie anywhere: nothing watches them, so it lists again after operations.
    pub fn lists_paths(&self) -> bool {
        matches!(self, Loc::Recents | Loc::Tag(_) | Loc::Duplicates(_) | Loc::Shelf | Loc::Home)
    }
    /// The place only points at files that lie elsewhere: nothing in it is deleted, moved, renamed
    /// or changed. Whoever does that to a selection asks this first (App::refuses says why, too).
    pub fn only_shows(&self) -> bool {
        self.refusal().is_some()
    }
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Loc::Duplicates(_) => Some("Seznam na soubory jen odkazuje. Změnit je můžete v jejich umístění."),
            Loc::Home => Some("Domů na položky jen odkazuje. Smazat, přesunout nebo přejmenovat je můžete v jejich umístění."),
            _ => None,
        }
    }
    /// The place says itself which group its items are in (GroupKey::Given).
    pub fn gives_groups(&self) -> bool {
        matches!(self, Loc::Duplicates(_) | Loc::Home)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Icons,
    List,
    Columns,
    Gallery,
    /// Explorer's Tiles: a 48 px icon with name, kind and size beside it, in a grid.
    Tiles,
    /// Explorer's List: names in columns side by side (names.rs).
    Names,
}

impl View {
    /// Views laid out as a grid of tiles (icons, tiles).
    pub fn is_grid(self) -> bool {
        matches!(self, View::Icons | View::Tiles)
    }
    /// Views that show Group by headers.
    pub fn shows_groups(self) -> bool {
        matches!(self, View::Icons | View::List | View::Tiles | View::Names)
    }
    /// Views whose items go on to the right: `Tab::scroll` is sideways there.
    pub fn sideways(self) -> bool {
        matches!(self, View::Gallery | View::Names)
    }
}

/// The short message over the bottom of the list (paint.rs `note`), until its timer or a click.
#[derive(Clone, PartialEq)]
pub struct Note {
    pub text: String,
    pub bad: bool,
    pub at: Instant,
    /// Something the user has to read: no time takes it away, only a click or Esc.
    pub kept: bool,
}

/// The longest time that a timer takes: weeks.
const KEPT: u32 = i32::MAX as u32;

/// A place in a tab's history, as it was left.
#[derive(Clone)]
pub struct Step {
    pub loc: Loc,
    pub at: At,
    /// How it was shown, where the place itself opens otherwise: walked to in Columns, sorted results.
    look: Option<crate::viewstore::Look>,
    by_rank: bool,
    closed: std::collections::HashSet<String>,
    /// The filter of its column headers.
    picks: crate::sieve::Picks,
    /// The columns to the left of it.
    pub chain: Vec<PathBuf>,
}

/// Where in a list the user was. Set back once the list is there (App::come_back).
#[derive(Clone, Default)]
pub struct At {
    /// The focused item: names repeat in search results and in the Recycle Bin.
    pub item: Option<(Option<crate::shellns::ShellId>, std::ffi::OsString)>,
    scroll: f32,
}

impl At {
    pub fn find(&self, v: &[Entry]) -> Option<usize> {
        let (shell, id) = self.item.as_ref()?;
        v.iter().position(|e| e.shell == *shell && e.id() == id).or_else(|| v.iter().position(|e| e.id() == id))
    }
}

impl Step {
    pub fn of(t: &Tab) -> Step {
        let look = crate::viewstore::Look::of(t);
        // Left before its list came: what was to be set back in it still is.
        let at = t.back.clone().unwrap_or_else(|| At { item: t.sel.focus.and_then(|i| t.entries.get(i)).map(|e| (e.shell.clone(), e.id().to_os_string())), scroll: t.scroll });
        let chain = if t.cols_left.is_empty() { t.chain.clone() } else { crate::views::left_dirs(t) };
        Step { loc: t.loc.clone(), at, look: Some(look).filter(|l| *l != crate::viewstore::look(&t.loc)), by_rank: t.by_rank, closed: t.closed.clone(), picks: t.sieve.picks.clone(), chain }
    }

    pub fn look(&self) -> crate::viewstore::Look {
        self.look.clone().unwrap_or_else(|| crate::viewstore::look(&self.loc))
    }

    /// The tab is at `loc` again: as it was left.
    pub fn put(self, t: &mut Tab) {
        self.look().put(t);
        (t.by_rank, t.closed, t.chain, t.back) = (self.by_rank, self.closed, self.chain, Some(self.at));
        t.sieve.picks = self.picks;
    }
}

pub struct Tab {
    /// Its own number in this run of fm, also in another window: work that comes back later finds
    /// its tab by it, because a place can be open twice.
    pub id: u64,
    /// The right half of a divided card, whose left half is the tab before it (panes.rs).
    pub right: bool,
    /// On the left half: the right one was used last.
    pub right_on: bool,
    pub loc: Loc,
    pub entries: Vec<Entry>,
    /// What the column headers filter out of them.
    pub sieve: crate::sieve::Sieve,
    pub icon_idx: Vec<i32>,
    pub sel: Selection,
    pub scroll: f32,
    /// List view: sideways scroll when the columns are wider than the window.
    pub scroll_x: f32,
    pub hist: History<Step>,
    /// Where the user was in this list when they left it.
    pub back: Option<At>,
    pub view: View,
    /// The longest name's width, for the columns of names.rs.
    pub names_w: crate::names::Measured,
    pub sort: SortKey,
    pub asc: bool,
    pub icon: f32,
    /// The list's columns once the user changed them (columns.rs).
    pub cols: crate::columns::Set,
    pub error: Option<String>,
    pub loaded_at: Option<Instant>,
    /// Column view: folders to the left of the active column (each selects the next one).
    pub cols_left: Vec<crate::views::Pane>,
    /// Column view: contents of the folder selected in the active column.
    pub col_right: Option<crate::views::Pane>,
    /// The left columns to build when the place is next shown in Columns.
    pub chain: Vec<PathBuf>,
    /// The other columns' order, while the active one has its own (viewstore::own_order).
    pub shared: Option<(SortKey, bool)>,
    /// Column view: horizontal scroll.
    pub col_scroll: f32,
    /// Search results in relevance order until a column header is clicked; so every place with an
    /// order of its own (`ranked`).
    pub by_rank: bool,
    /// A slow location (network, device) is still being listed.
    pub loading: bool,
    /// Group by; `groups` partitions `entries` in the icon and list views (see groups.rs).
    pub group: GroupKey,
    /// The groups' direction, when the user picked one.
    pub group_asc: Option<bool>,
    /// Labels of the groups the user folded here.
    pub closed: std::collections::HashSet<String>,
    pub groups: Vec<groups::Group>,
    /// Whose they are, where the place makes them (GroupKey::Given).
    pub given: groups::Given,
    /// Bring the focus into view when the pending async list arrives (after a regroup).
    pub reveal_on_load: bool,
    /// Folder sizes arrived under a press, drag or rename: re-sort once it ends (flush_deferred).
    pub resort_pending: bool,
    /// List again when shown: tags changed or a shell listing landed while the tab was hidden.
    pub stale: bool,
    /// Folder whose `entries` are currently held, so a refresh keeps old rows while a new folder clears them.
    pub loaded_dir: Option<PathBuf>,
    /// Remembered `select` name while an async folder listing is in flight.
    pub pending_select: Option<String>,
    /// That item is renamed once it is listed (a new folder on a slow drive).
    pub rename_on_load: bool,
    /// The first item is selected once listed: the Right key went into a column still loading.
    pub first_on_load: bool,
    /// The listing under way for this tab; a reply to any other request is old news.
    pub req: Option<ListReq>,
    /// The same for a shell place (shellns.rs): the number of its newest listing.
    pub shell_req: u64,
    /// Something changed while `req` was running: list once more after it.
    pub again: bool,
    /// The drive or share is stuck with another reader; listed once it answers (roots_answered).
    pub waiting: bool,
    /// Since when nothing could be shown (what the empty view says depends on it).
    pub since: Option<Instant>,
    /// How long the last listing took, from the request to the rows in place.
    pub took: Duration,
    /// One-shot result handed back by `WM_APP_DIRLIST` for `reload` to consume.
    pub pending_list: Option<(PathBuf, std::io::Result<Vec<Entry>>)>,
    pub find: crate::search::Find,
    /// The order `pending_list` is already in, with its groups (listsort::away made both).
    pub pending_order: Option<(crate::listsort::Order, Vec<groups::Group>)>,
    /// Number of the last sort off the UI thread whose result this list shows.
    pub sorted_no: u64,
    /// What takes up space here (Loc::Usage).
    pub usage: crate::usage::State,
    /// Files of the same contents (Loc::Duplicates).
    pub dups: crate::dups::State,
    /// The folder changed on disk and was not listed since: when first, and when it will be
    /// (win/watch.rs).
    pub changed: Option<(Instant, Instant)>,
    /// One of two panes that are compared (compare/pair.rs).
    pub compare: Option<Box<crate::compare::Part>>,
}

/// A folder listing on its way. `id` 0: made before the window existed, never answered.
pub struct ListReq {
    pub id: u64,
    pub dir: PathBuf,
    pub hidden: bool,
}

/// What a place's list is kept under (Tab::loaded_dir): the folder, or a name for the lists fm
/// makes itself on a worker. None: always listed at once, or by its own module.
pub(crate) fn list_key(loc: &Loc) -> Option<PathBuf> {
    match loc {
        Loc::Folder(p) => Some(p.clone()),
        Loc::Recents => Some("::recents".into()),
        Loc::Tag(i) => Some(format!("::tag{i}").into()),
        Loc::Usage { dir, files } => Some(crate::usage::key(dir, *files)),
        Loc::Duplicates(root) => Some(format!("::duplicates{}", root.display()).into()),
        Loc::Shelf => Some("::shelf".into()),
        Loc::Home => Some("::home".into()),
        _ => None,
    }
}

impl Tab {
    pub fn new(loc: Loc, view: View) -> Tab {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Tab {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            right: false,
            right_on: false,
            loc: loc.named(),
            entries: Vec::new(),
            sieve: Default::default(),
            names_w: Default::default(),
            icon_idx: Vec::new(),
            sel: Selection::new(0),
            scroll: 0.0,
            scroll_x: 0.0,
            hist: History::default(),
            back: None,
            view,
            sort: SortKey::Name,
            asc: true,
            icon: 64.0,
            cols: Vec::new(),
            error: None,
            loaded_at: None,
            cols_left: Vec::new(),
            col_right: None,
            chain: Vec::new(),
            shared: None,
            col_scroll: 0.0,
            by_rank: true,
            loading: false,
            group: GroupKey::None,
            group_asc: None,
            closed: Default::default(),
            groups: Vec::new(),
            given: Default::default(),
            reveal_on_load: false,
            resort_pending: false,
            stale: false,
            loaded_dir: None,
            pending_select: None,
            rename_on_load: false,
            first_on_load: false,
            req: None,
            shell_req: 0,
            again: false,
            waiting: false,
            since: None,
            took: Duration::ZERO,
            pending_list: None,
            find: Default::default(),
            pending_order: None,
            sorted_no: 0,
            usage: Default::default(),
            dups: Default::default(),
            changed: None,
            compare: None,
        }
    }
    pub fn dir(&self) -> PathBuf {
        self.loc.folder().map(Path::to_path_buf).unwrap_or_default()
    }
    /// The list is in the place's own order, not sorted by a column.
    pub fn ranked(&self) -> bool {
        self.loc.has_rank() && self.by_rank
    }
    /// A drive or a phone, not a folder: all of "Tento počítač", some rows of „Domů“.
    pub fn is_drive(&self, e: &Entry) -> bool {
        match self.loc {
            Loc::Computer => true,
            Loc::Home => crate::home::is_drive(self, e),
            _ => false,
        }
    }
    pub fn path_of(&self, i: usize) -> PathBuf {
        self.entries[i].path_in(&self.dir())
    }
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.sel
            .indices()
            .into_iter()
            .filter(|&i| !self.bin_row(i) && !self.entries[i].id_only())
            .map(|i| self.path_of(i))
            .collect()
    }
    /// Sorts and groups the current entries again (folder sizes arrived, an item was renamed in
    /// place), keeping the selection, focus and anchor on the same items.
    pub fn resort(&mut self, folders_first: bool) {
        self.arrange(folders_first, true);
    }

    /// The same after the filter has changed (sieve.rs): the order stays.
    pub fn refilter(&mut self, folders_first: bool) {
        self.arrange(folders_first, false);
    }

    fn arrange(&mut self, folders_first: bool, sort: bool) {
        let (dir, own) = (self.dir(), crate::search::chosen(self));
        // Names repeat in the Recycle Bin, shell IDs do not.
        let id = |e: &Entry| (e.shell.clone(), e.id().to_os_string());
        let at = |t: &Tab, i: Option<usize>| i.and_then(|i| t.entries.get(i)).map(id);
        let selected: Vec<_> = self.sel.indices().into_iter().map(|i| id(&self.entries[i])).collect();
        let (focus, anchor) = (at(self, self.sel.focus), at(self, self.sel.anchor));
        crate::sieve::widen(self);
        // A relevance-ordered search keeps its own order; only the groups move.
        if sort && !self.ranked() {
            crate::listsort::Order::of(self, folders_first).sort(&mut self.entries, &dir);
        }
        crate::sieve::narrow(self);
        groups::apply(self, folders_first);
        let pos: std::collections::HashMap<_, usize> = self.entries.iter().enumerate().map(|(i, e)| (id(e), i)).collect();
        self.icon_idx = vec![i32::MIN; self.entries.len()];
        let mut sel = Selection::new(self.entries.len());
        sel.set_many(selected.iter().filter_map(|p| pos.get(p).copied()), &[]);
        sel.focus = focus.and_then(|p| pos.get(&p).copied());
        sel.anchor = anchor.and_then(|p| pos.get(&p).copied());
        self.sel = sel;
        self.deselect_folded();
        crate::search::still_chosen(self, own);
    }

    /// What a folded group hides is not selected either: a command must not reach what cannot be seen.
    pub fn deselect_folded(&mut self) {
        for g in self.groups.iter().filter(|g| g.closed) {
            self.sel.deselect(g.start..(g.start + g.len).min(self.entries.len()));
        }
    }

    /// Rows of a folder that stay on screen after the tab has left it.
    pub fn full_paths(&mut self) {
        let dir = self.dir();
        self.entries.iter_mut().filter(|e| e.shell.is_none()).for_each(|e| e.full = Some(e.path_in(&dir)));
    }

    pub fn focused_name(&self) -> Option<String> {
        self.sel
            .focus
            .and_then(|i| self.entries.get(i))
            .map(|e| e.name.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cap {
    Min,
    Max,
    Close,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Hit {
    #[default]
    None,
    Caption(Cap),
    Drag,
    SidebarBtn,
    Back,
    Fwd,
    /// The parent folder (Prefs::up_btn).
    Up,
    View(usize),
    /// The folded view buttons: a menu of the views.
    ViewMenu,
    More,
    Search,
    SideRow(usize),
    SideResize,
    Tab(usize),
    TabClose(usize),
    NewTab,
    /// The list of all tabs, when they do not fit.
    TabList,
    Header(Col),
    /// The box in the header that selects all (boxes.rs).
    CheckAll,
    /// The right edge of a column's header: drags its width.
    HeaderEdge(Col),
    /// The arrow at a header's right end: opens the list of its filter.
    HeaderMenu(Col),
    /// Row k of that list (sieve.rs).
    Sieve(usize),
    /// The count in the bottom bar while a filter is on: a click takes it off.
    SieveOff,
    Row(usize),
    Empty,
    Crumb(usize),
    /// The chevron after crumb k: a menu of that folder's subfolders (Explorer's address bar).
    CrumbMenu(usize),
    /// Before the first folder of the path when there is no room for those above it: a menu of them.
    PathMore,
    IconSlider,
    /// The empty part of the path bar: a click edits the path as text.
    PathBar,
    /// Row k of the list under a text field (suggest.rs).
    Suggest(usize),
    /// The short message; a click puts it away.
    Note,
    /// The strip of the running file operations, a button of its panel (operation, what it does),
    /// and the rest of that panel (progress/view.rs).
    Progress,
    ProgressBtn(u64, crate::progress::Do),
    ProgressCard,
    /// The shelf's bar (shelfbar.rs).
    Shelf(crate::shelfbar::Part),
    /// Column view: (column index, row) outside the active column.
    ColRow(usize, usize),
    /// Column view: empty space in a column.
    ColEmpty(usize),
    /// Search scope bar: pill k (search::pills).
    Scope(usize),
    /// Batch rename sheet controls (see batch.rs codes).
    Batch(u8),
    /// The resize sheet's controls (see resize.rs codes).
    Resize(u8),
    /// The merge sheet's (see actions/merge.rs codes).
    Merge(usize),
    /// Command palette: visible row k, or elsewhere on its card.
    Palette(usize),
    /// A group header (Group by): a click selects the group, as in Explorer.
    Group(usize),
    /// The arrow that folds a group.
    GroupFold(usize),
    PaletteCard,
    /// The settings sheet (settings.rs codes).
    Settings(u16),
    /// The picker's bottom bar (pick.rs codes).
    Pick(u8),
    /// A scroll bar, thumb or track.
    Scroll(crate::scroll::Area),
    /// The line between two panes.
    PaneResize,
    /// The button that closes the left (0) or the right pane.
    PaneClose(usize),
    /// The inside of the file in the preview pane, or a control in it.
    Preview(crate::preview::Part),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Focus {
    Content,
    /// A part of the window other than the list, by keyboard (focus.rs).
    Bar(Hit),
    Search,
}

pub enum Drag {
    None,
    Sidebar {
        start_x: f32,
        start_w: f32,
    },
    Band {
        origin: (f32, f32),
        now: (f32, f32),
        keep: Vec<usize>,
    },
    /// Pressed on an item: a drag starts past 4 px. The item is the focus, which every list
    /// replacement carries along (by path or shell ID), never a row number. Beside the name the
    /// drag is a rubber band that keeps the items of `band`.
    Pending {
        at: (f32, f32),
        band: Option<Vec<usize>>,
        up: Release,
    },
    /// Dragging items out (SHDoDragDrop's modal loop): the rows must not move under a drop
    /// back into this window.
    Out,
    Slider,
    /// Pressed in the preview pane, which knows on what.
    Preview,
    /// Pressed on tab `i`, `grab` from its left edge; `to`: the pointer, once it is a drag (then
    /// it is the current tab, which moves in the strip as it goes).
    Tab {
        i: usize,
        at: (f32, f32),
        grab: f32,
        to: Option<(f32, f32)>,
    },
    /// The line between two panes, held `grab` from its middle; the share it began with.
    Panes {
        grab: f32,
        was: f32,
    },
    ColWidth {
        col: Col,
        start_x: f32,
        start_w: f32,
        moved: bool,
    },
    ColMove {
        col: Col,
        start_x: f32,
        x: f32,
        moved: bool,
    },
    /// A scroll bar's thumb, held `grab` from its start.
    Scroll {
        area: crate::scroll::Area,
        grab: f32,
    },
    /// The track of a scroll bar held down: pages on until the thumb is under the pointer.
    Page {
        area: crate::scroll::Area,
        down: bool,
        next: Instant,
    },
}

/// What a press on an already selected item does to the selection once the button is up without a
/// drag: until then the whole selection may be dragged, also with Ctrl (copy) or Shift (move) held.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Release {
    Nothing,
    SelectOnly,
    Toggle,
    Extend { ctrl: bool },
}

/// The user's settings. One set for all windows ([`crate::prefs::change`]), except
/// the window's place.
#[derive(Clone, PartialEq)]
pub struct Prefs {
    pub show_hidden: bool,
    /// Windows' own hidden files too (fsys::left_out).
    pub show_protected: bool,
    pub folders_first: bool,
    /// File name extensions of ordinary files (shortcuts never show theirs).
    pub show_ext: bool,
    /// Ask before moving items to the Recycle Bin.
    pub ask_delete: bool,
    /// One click opens an item.
    pub single_click: bool,
    /// Which of layout::ROWS.
    pub rows: u8,
    /// Folders other apps open become a tab of the window in front instead of a new window.
    pub open_in_tab: bool,
    /// The last search scope picked was the open folder, not the whole computer.
    pub search_here: bool,
    /// Where a window without a given place starts (target::start_loc).
    pub start: String,
    /// Sidebar rows the user hid (sidebar::OPTIONAL keys).
    pub side_hidden: Vec<String>,
    /// Folders in the sidebar open in place (tree.rs).
    pub side_tree: bool,
    pub favorites: Vec<PathBuf>,
    /// Saved searches (Finder's smart folders): text and optional folder scope.
    pub saved: Vec<(String, Option<PathBuf>)>,
    pub style: crate::theme::Style,
    /// An Up arrow in the toolbar beside Back and Forward.
    pub up_btn: bool,
    /// The left one's part of the width of two panes.
    pub split: f32,
    /// Normal (restored) window rect in workspace pixels, and whether it was maximized.
    pub window: Option<([i32; 4], bool)>,
    /// How loud videos and sounds play, in percent, and whether they are silent (player.rs).
    pub volume: f32,
    pub muted: bool,
    /// Check boxes at the items (boxes.rs).
    pub boxes: bool,
    /// The tree opens the way to the open folder by itself.
    pub side_follow: bool,
    /// The window's title is the whole path.
    pub path_title: bool,
    /// Files show their icon, never a thumbnail (the preview still does).
    pub icons_only: bool,
    /// Names of compressed and encrypted files in colour.
    pub ntfs_colors: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            show_hidden: false,
            show_protected: false,
            folders_first: true,
            show_ext: true,
            ask_delete: false,
            single_click: false,
            rows: 1,
            open_in_tab: false,
            search_here: false,
            start: String::new(),
            side_hidden: Vec::new(),
            side_tree: false,
            favorites: Vec::new(),
            saved: Vec::new(),
            style: Default::default(),
            up_btn: false,
            split: 0.5,
            window: None,
            volume: 100.0,
            muted: false,
            boxes: false,
            side_follow: false,
            path_title: false,
            icons_only: false,
            ntfs_colors: false,
        }
    }
}

pub struct App {
    pub hwnd: HWND,
    pub gfx: Option<Gfx>,
    /// The renderer while a frame is being painted (`gfx` is moved out during that time).
    pub gfx_ref: Option<std::rc::Rc<Gfx>>,
    pub theme: Theme,
    pub icons: Icons,
    pub scale: f32,
    pub w: f32,
    pub h: f32,
    pub lay: Layout,
    pub tabs: Vec<Tab>,
    /// How far the strip is scrolled when the tabs do not fit (tabs.rs).
    pub tabs_scroll: f32,
    /// New tabs open behind the others (tabs::behind).
    pub behind: bool,
    /// The next search typed starts in the other scope than usual (keys::search_other).
    pub search_other: bool,
    /// Full screen, and what the window was before (win/full.rs).
    pub full: Option<crate::win::Full>,
    pub cur: usize,
    pub side_rows: Vec<Row>,
    pub side_scroll: f32,
    pub tree: crate::tree::Tree,
    /// The preview panel's scroll, and its content's height at the last paint. Its first
    /// `preview_top` show the inside of the file, which scrolls by itself.
    pub preview_scroll: f32,
    pub preview_top: f32,
    pub preview_h: f32,
    pub bars: crate::scroll::State,
    pub sidebar_w: f32,
    /// Width of Windows' caption buttons at the top right (DIPs), kept free of toolbar items.
    pub caption_w: f32,
    /// Maximized: the window's top frame is off screen and the client area starts there.
    pub top_inset: f32,
    /// The sidebar is shown now: `side_pref`, or `side_peek` in a window too narrow for both.
    pub sidebar_on: bool,
    /// The user's choice (saved).
    pub side_pref: bool,
    /// Asked for while the window is too narrow; over when the window grows.
    pub side_peek: bool,
    pub preview_on: bool,
    /// What the preview pane shows of the selected file.
    pub pane: crate::preview::Preview,
    pub hover: Hit,
    /// Drop target under a drag: the rect, and whether it is the whole folder view.
    pub drop_hl: Option<(Rect, bool)>,
    /// Open "Rename N items" sheet.
    pub batch: Option<crate::batch::Batch>,
    pub resize: Option<crate::resize::Resize>,
    pub merge: Option<crate::actions::merge::Merge>,
    /// Sheets whose merge is under way: one that fails comes back.
    pub merging: Vec<crate::actions::merge::Merge>,
    pub palette: Option<crate::palette::Palette>,
    pub settings: Option<crate::settings::Settings>,
    /// The click that just ran a palette row or sheet button: its double-click half is dropped.
    pub eat_dblclk: bool,
    /// The last button press was on an item row (a double-click needs both clicks there).
    pub down_on_row: bool,
    /// Scope pill rects from the last frame, for hit testing.
    pub scope_rects: std::cell::RefCell<Vec<Rect>>,
    pub pressed: Hit,
    pub focus: Focus,
    pub active: bool,
    pub kb: bool,
    pub maximized: bool,
    pub mica: bool,
    /// Glass look: the blurred desktop is behind this frame (else paint draws a ground).
    pub see_through: bool,
    pub prefs: Prefs,
    pub drag: Drag,
    pub tsel: TypeSelect,
    pub search_text: String,
    pub status_note: Option<Note>,
    /// One that is kept, while another one passes by over it.
    under_note: Option<Note>,
    /// The panel of running file operations is open.
    pub progress_open: bool,
    /// The selection's size as the status bar last added it up, and what for (paint.rs).
    pub picked_sum: std::cell::Cell<(u64, u64)>,
    /// Of the left (or only) and the right pane.
    pub reads: [crate::media::Reads; 2],
    pub last_click: Option<(Instant, usize)>,
    /// Set by `--render`: paint without a window.
    pub offscreen: bool,
    /// This window picks files for another app's Open dialog (pick.rs).
    pub pick: Option<crate::pick::Picker>,
    pub address: crate::address::State,
    pub suggest: Option<crate::suggest::List>,
    /// The open filter of a column.
    pub sieve: Option<crate::sieve::Menu>,
    pub children: crate::suggest::Children,
    /// What of all this belongs to the other pane on screen (panes.rs).
    pub side: panes::Side,
    /// The other pane is being served: it is `tab()`, and the fields above are its own.
    pub guest: bool,
    /// The two panes that are compared.
    pub compare: Option<Box<crate::compare::Pair>>,
}

pub const DEFAULT_SIDEBAR: f32 = 208.0;

impl App {
    pub fn new(start: Loc) -> App {
        let theme = Theme::of(Default::default());
        let prefs = Prefs::default();
        let mut app = App {
            hwnd: HWND::default(),
            gfx: Gfx::new().ok(),
            gfx_ref: None,
            theme,
            icons: Icons::new(),
            scale: 1.0,
            w: 1100.0,
            h: 700.0,
            lay: Layout::default(),
            tabs: vec![Tab::new(start, View::List)],
            tabs_scroll: 0.0,
            behind: false,
            search_other: false,
            full: None,
            cur: 0,
            side_rows: sidebar::build(&prefs),
            side_scroll: 0.0,
            tree: Default::default(),
            preview_scroll: 0.0,
            preview_top: 0.0,
            preview_h: 0.0,
            bars: Default::default(),
            sidebar_w: DEFAULT_SIDEBAR,
            caption_w: 3.0 * layout::CAPTION_W,
            top_inset: 0.0,
            sidebar_on: true,
            side_pref: true,
            side_peek: false,
            preview_on: false,
            pane: crate::preview::Preview::new(Default::default(), true, 0),
            hover: Hit::None,
            drop_hl: None,
            batch: None,
            resize: None,
            merge: None,
            merging: Vec::new(),
            palette: None,
            settings: None,
            eat_dblclk: false,
            down_on_row: false,
            scope_rects: std::cell::RefCell::new(Vec::new()),
            pressed: Hit::None,
            focus: Focus::Content,
            active: true,
            kb: false,
            maximized: false,
            mica: false,
            see_through: false,
            prefs,
            drag: Drag::None,
            tsel: TypeSelect::default(),
            search_text: String::new(),
            status_note: None,
            under_note: None,
            progress_open: false,
            picked_sum: Default::default(),
            reads: Default::default(),
            last_click: None,
            offscreen: false,
            pick: None,
            address: Default::default(),
            suggest: None,
            sieve: None,
            children: None,
            side: Default::default(),
            guest: false,
            compare: None,
        };
        crate::viewstore::enter(app.tab_mut(), false);
        app.reload(None);
        app.relayout();
        app
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.cur]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }

    pub fn relayout(&mut self) {
        debug_assert!(panes::sound(&self.tabs));
        layout::set_rows(self.prefs.rows);
        let narrow = self.w < layout::SIDE_FITS;
        self.side_peek &= narrow;
        self.sidebar_on = if narrow { self.side_peek } else { self.side_pref };
        let bars = |a: &App| {
            let t = a.tab();
            (crate::placebar::above(a).is_some(), matches!(t.view, View::List) || matches!(t.loc, Loc::Search { .. } | Loc::Recents))
        };
        let (cur, mine) = (self.cur, bars(self));
        let other = panes::other(self).map(|k| {
            self.cur = k;
            let its = bars(self);
            self.cur = cur;
            (k, its)
        });
        let i = LayoutIn {
            w: self.w,
            h: self.h,
            sidebar: self.sidebar_on.then(|| self.side_w()),
            search_open: self.focus == Focus::Search || crate::win::search_active(self),
            caption_w: self.caption_w,
            top: self.top_inset,
            tabs: panes::count(&self.tabs) > 1,
            scope: mine.0,
            header: mine.1,
            preview: (self.preview_on && self.w > 900.0).then_some(280.0),
            pick: self.pick.is_some(),
            shelf: crate::shelfbar::wanted(self),
            up: self.prefs.up_btn,
            glass: self.theme.glass.is_some(),
        };
        let two = other.and_then(|(k, its)| {
            let (l, r) = if k > cur { (mine, its) } else { (its, mine) };
            layout::compute_two(&LayoutIn { scope: l.0, header: l.1, ..i }, r, self.prefs.split)
        });
        match two {
            Some(halves) => panes::lay_out(self, halves),
            // The one being served has its place until the window is laid out itself.
            None if self.guest => return,
            None => {
                // Of two panes without room for both only one shows: the strip says that there are more.
                self.lay = layout::compute(&LayoutIn { tabs: i.tabs || other.is_some(), ..i });
                panes::alone(self);
            }
        }
        if self.lay.preview.is_none() {
            self.pane.clear();
        }
        self.clamp_scroll();
        if !self.guest {
            panes::beside(self, |a| a.clamp_scroll());
        }
        // A taller window may fit the whole sidebar again; Koš then goes back to the bottom.
        self.side_scroll = self.side_scroll.clamp(0.0, (crate::paint::sidebar_height(self) - self.lay.sidebar.h).max(0.0));
    }

    pub fn icon_size(&self) -> f32 {
        self.tab().icon
    }

    pub fn set_icon_size(&mut self, px: f32) {
        self.tab_mut().icon = px.clamp(32.0, 256.0);
        crate::viewstore::record(self);
    }

    /// The sidebar's width now: the content keeps its minimum in a narrow window.
    pub fn side_w(&self) -> f32 {
        self.sidebar_w.min((self.w - layout::CONTENT_MIN).max(layout::SIDEBAR_MIN))
    }

    pub fn toggle_sidebar(&mut self) {
        if self.w < layout::SIDE_FITS {
            self.side_peek = !self.sidebar_on;
        } else {
            self.side_pref = !self.sidebar_on;
        }
        self.relayout();
        self.invalidate();
    }

    pub fn invalidate(&self) {
        if !self.offscreen {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    // ---- loading and navigation --------------------------------------------------------------

    pub(crate) fn mark_dir_loading(&mut self, p: &Path, select: Option<&str>) {
        let t = self.tab_mut();
        t.loading = true;
        t.error = None;
        t.since.get_or_insert_with(Instant::now);
        // A plain refresh does not forget the item somebody asked to select here.
        if let Some(s) = select {
            t.pending_select = Some(s.to_string());
        }
        if t.loaded_dir.as_deref() != Some(p) {
            t.entries.clear();
            t.sel = Selection::new(0);
            t.groups.clear();
            t.icon_idx.clear();
            t.loaded_dir = None;
            t.col_right = None;
        }
        self.relayout();
        crate::win::arm_waiting(self);
    }

    /// F5: whatever failed, was missing or timed out before is asked again.
    pub fn ask_again(&mut self) {
        if let Some(p) = self.tab().loc.folder() {
            fsys::retry(p);
        }
        if self.tab().loc.lists_paths() {
            self.tab().entries.iter().filter_map(|e| e.full.as_ref()).for_each(|p| fsys::retry(p));
        }
        crate::usage::ask_again(self);
        crate::search::elsewhere::ask_again(self.tab_mut());
        crate::compare::again(self);
        crate::dups::ask_again(self);
        fsys::recheck_names();
        crate::cloudstate::anew();
        crate::views::refresh_columns(self);
    }

    /// (Re)loads the current tab's location, keeping selection by name.
    pub fn reload(&mut self, select: Option<&str>) {
        // Every caller set the place first: the title and the shell's window list follow it,
        // also for searches and shell places, which return early below.
        crate::win::set_title(self);
        crate::win::sync_search_field(self);
        crate::overlay::stale();
        // A shell or slow folder listing sets it again; any other place never waits.
        let t = self.tab_mut();
        t.loading = false;
        t.stale = false;
        t.waiting = false;
        if t.req.as_ref().is_some_and(|r| list_key(&t.loc).as_ref() != Some(&r.dir)) {
            t.req = None;
        }
        // Something changed while the listing now delivered was read: one more follows it.
        let again = t.req.is_none() && std::mem::take(&mut t.again);
        if matches!(self.tab().loc, Loc::Search { .. }) {
            let t = self.tab_mut();
            t.loaded_dir = None;
            t.pending_select = None;
            t.pending_list = None;
            // Results come from the index (async); the current ones stay until they arrive.
            crate::search::run(self);
            // The scope bar comes and goes with a search.
            self.relayout();
            return;
        }
        if matches!(self.tab().loc, Loc::Shell { .. }) {
            let t = self.tab_mut();
            t.loaded_dir = None;
            t.pending_select = select.map(str::to_string);
            t.pending_list = None;
            crate::shellns::start_list(self);
            return;
        }
        // Its rows come from a worker as a whole; the rest is as with any list.
        if matches!(self.tab().loc, Loc::Usage { .. }) && self.tab().pending_list.is_none() && !crate::usage::list(self, select) {
            return;
        }
        if matches!(self.tab().loc, Loc::Duplicates(_)) && self.tab().pending_list.is_none() && !crate::dups::list(self, select) {
            return;
        }
        let show_hidden = self.prefs.show_hidden;
        let folders_first = self.prefs.folders_first;
        let file_types = crate::pick::filter_of(self);
        let ready = self.tab_mut().pending_order.take().filter(|o| o.0 == crate::listsort::Order::of(self.tab(), folders_first)).map(|o| o.1);
        let started = Instant::now();
        let mut delivered = false;
        let listed: Option<std::io::Result<Vec<Entry>>> = if let Some(p) = list_key(&self.tab().loc) {
            let consumed = match self.tab_mut().pending_list.take() {
                Some((dir, res)) if dir == p => Some(res),
                _ => None,
            };
            match consumed {
                Some(res) => {
                    delivered = true;
                    Some(res)
                }
                // Known already, so it is there before the window is, as "Tento počítač".
                None if self.tab().loc == Loc::Home => Some(Ok(crate::home::list(self))),
                None if self.offscreen => Some(match self.tab().loc {
                    Loc::Recents => Ok(crate::shell::recent_items(200)),
                    Loc::Tag(i) => Ok(fsys::entries_of(crate::tags::items_with(i))),
                    Loc::Shelf => Ok(fsys::entries_kept(crate::shelf::paths())),
                    Loc::Duplicates(_) => Ok(Vec::new()),
                    _ => fsys::list_shown(&p, show_hidden),
                }),
                None if self.hwnd.is_invalid() => {
                    self.tab_mut().req = Some(ListReq { id: 0, dir: p.clone(), hidden: show_hidden });
                    self.mark_dir_loading(&p, select);
                    return;
                }
                None => {
                    // The same listing is under way already. It may have passed the place that
                    // changed since, so one more follows it, instead of a second one beside it.
                    let t = self.tab_mut();
                    if t.req.as_ref().is_some_and(|r| r.id != 0 && r.dir == p && r.hidden == show_hidden) {
                        t.again = true;
                        self.mark_dir_loading(&p, select);
                        return;
                    }
                    let id = fsys::next_request();
                    // Armed before the listing reads the folder: no change falls in between.
                    let armed = crate::win::watch_current(self);
                    // The rows shown stay until the new ones come: a refresh never waits for the
                    // disk. A new place waits a moment, so a quick one opens without an empty view.
                    let wait = select.is_some() || self.tab().loaded_dir.as_ref() != Some(&p);
                    let hwnd = self.hwnd.0 as usize;
                    let out = match self.tab().loc {
                        Loc::Recents => fsys::list_place(hwnd, id, wait, || crate::shell::recent_items(200)),
                        Loc::Tag(i) => fsys::list_place(hwnd, id, wait, move || fsys::entries_of(crate::tags::items_with(i))),
                        Loc::Shelf => {
                            let paths = crate::shelf::paths();
                            fsys::list_place(hwnd, id, wait, move || fsys::entries_kept(paths))
                        }
                        Loc::Duplicates(_) => fsys::ListOutcome::Ready(Ok(Vec::new())),
                        _ => fsys::list_dir_timed(&p, show_hidden, hwnd, id, wait, true, move || armed.wait()),
                    };
                    match out {
                        fsys::ListOutcome::Ready(res) => {
                            self.tab_mut().req = None;
                            Some(res)
                        }
                        late => {
                            let t = self.tab_mut();
                            t.waiting = matches!(late, fsys::ListOutcome::Waiting);
                            t.req = (!t.waiting).then(|| ListReq { id, dir: p.clone(), hidden: show_hidden });
                            self.mark_dir_loading(&p, select);
                            return;
                        }
                    }
                }
            }
        } else {
            let t = self.tab_mut();
            t.loaded_dir = None;
            t.pending_select = None;
            t.pending_list = None;
            None
        };
        let pending = self.tab_mut().pending_select.take();
        let select = select.or(pending.as_deref());
        // Only what was put in order for this very listing.
        let ready = ready.filter(|_| delivered);
        let listed = match listed {
            Some(Ok(v)) if v.len() >= crate::listsort::BIG && ready.is_none() && matches!(self.tab().loc, Loc::Folder(_)) && !self.offscreen && !self.hwnd.is_invalid() => {
                self.tab_mut().again = again;
                return crate::listsort::away(self, v, select);
            }
            r => r,
        };
        // By path: names repeat in tag places and Recents (two README.md from two folders).
        // Only in the same place: a folder walked to may have an item of the same name.
        let old = if self.tab().loaded_dir == list_key(&self.tab().loc) { std::mem::take(&mut self.tab_mut().entries) } else { Vec::new() };
        let at = |i: usize| old.get(i).map(Entry::id);
        let keep: std::collections::HashSet<&std::ffi::OsStr> = self.tab().sel.indices().into_iter().filter_map(at).collect();
        let focus_id = self.tab().sel.focus.and_then(at);
        let was = self.tab().sel.focus.filter(|_| focus_id.is_some() && select.is_none());
        let t = &mut self.tabs[self.cur];
        t.error = None;
        t.since = None;
        t.resort_pending = false;
        let res: std::io::Result<Vec<Entry>> = match &t.loc {
            Loc::Folder(_) | Loc::Recents | Loc::Tag(_) | Loc::Usage { .. } | Loc::Duplicates(_) | Loc::Shelf | Loc::Home => listed.unwrap(),
            Loc::Computer => Ok(fsys::volumes()
                .into_iter()
                .inspect(|v| {
                    if v.total > 0 {
                        crate::facts::set_space(&v.root, v.total, v.free);
                    }
                })
                .map(|v| crate::home::drive(v.label, v.root))
                .chain(crate::devices::entries())
                .collect()),
            Loc::Search { .. } | Loc::Shell { .. } => Ok(Vec::new()),
        };
        let mut why = None;
        match res {
            Ok(mut v) => {
                if let Some(f) = &file_types {
                    v.retain(|e| crate::pick::shows(f, e));
                }
                // Drives carry their capacity, not an indexed size.
                if !matches!(t.loc, Loc::Computer | Loc::Usage { .. } | Loc::Duplicates(_) | Loc::Home) {
                    crate::search::known_sizes(&mut v, &t.dir());
                }
                if ready.is_none() && !t.ranked() {
                    crate::listsort::Order::of(t, folders_first).sort(&mut v, &t.dir());
                }
                t.entries = v;
                crate::search::narrow(t);
                if let Some(name) = select {
                    crate::sieve::also(t, name);
                }
                crate::sieve::narrow(t);
                t.loaded_dir = list_key(&t.loc);
            }
            Err(e) => {
                t.entries.clear();
                crate::sieve::narrow(t);
                t.loaded_dir = None;
                t.error = Some(describe_io(&e));
                why = Some(e);
            }
        }
        match ready {
            Some(g) if t.error.is_none() && !crate::sieve::on(t) => {
                t.groups = g;
                groups::refold(t);
            }
            _ => groups::apply(t, folders_first),
        }
        t.icon_idx = vec![i32::MIN; t.entries.len()];
        t.sel = Selection::new(t.entries.len());
        if let Some(e) = why {
            crate::placebar::failed(self, &e);
        }
        let t = &mut self.tabs[self.cur];
        let mut hits = Vec::new();
        if select.is_none() && !keep.is_empty() {
            hits = (0..t.entries.len()).filter(|&i| keep.contains(t.entries[i].id())).collect();
            t.sel.set_many(hits.iter().copied(), &[]);
        }
        // `select`: a child to select by name (going up, history); otherwise the focus stays.
        let focus = match select {
            Some(name) => t.entries.iter().position(|e| e.name == name),
            None => focus_id.and_then(|p| t.entries.iter().position(|e| e.id() == p)).or(hits.last().copied()),
        };
        if let Some(i) = focus {
            if select.is_some() {
                t.sel.select_only(i);
            } else {
                t.sel.focus = Some(i);
                if hits.is_empty() || t.sel.anchor.is_none() {
                    t.sel.anchor = Some(i);
                }
            }
        }
        if std::mem::take(&mut t.first_on_load) && t.sel.focus.is_none() && !t.entries.is_empty() {
            t.sel.select_only(0);
        }
        t.loaded_at = Some(Instant::now());
        self.relayout();
        if self.tab().error.is_none() {
            self.come_back();
            self.stay_near(was);
        }
        if self.tab().view == View::Columns {
            crate::views::sync_columns(self);
        }
        if select.is_some() || std::mem::take(&mut self.tab_mut().reveal_on_load) {
            self.reveal_focus();
        }
        // Changed on disk, an item may belong to a folded group now.
        self.deselect_folded();
        crate::win::watch_current(self);
        crate::search::request_sizes(self);
        crate::shell::listed(self);
        crate::trace::look(self);
        crate::facts::ask(self, crate::facts::shown(self));
        let t = self.tab_mut();
        t.took = if delivered { t.took + started.elapsed() } else { started.elapsed() };
        if delivered && again {
            crate::win::folder_changed(self);
        }
        if !delivered && self.tab().loc == Loc::Home {
            crate::home::look(self);
        }
    }

    /// The rows of a place that makes them itself (`Tab::given` has their groups).
    pub fn fill(&mut self, v: Vec<Entry>) {
        let t = self.tab_mut();
        t.pending_list = Some((list_key(&t.loc).unwrap_or_default(), Ok(v)));
        self.reload(None);
    }

    /// The list of a place the user returned to is there: the same item, the same rows on screen.
    pub(crate) fn come_back(&mut self) {
        let t = self.tab_mut();
        let Some(at) = t.back.take() else { return };
        t.scroll = at.scroll;
        if let Some(i) = at.find(&t.entries) {
            t.sel.select_only(i);
        }
        self.clamp_scroll();
        self.reveal_focus();
    }

    /// The focused item is gone from the list (`was`: its place): the keyboard goes on from the
    /// one that took it, not from the top.
    pub(crate) fn stay_near(&mut self, was: Option<usize>) {
        let n = self.tab().entries.len();
        let Some(i) = was.filter(|_| n > 0 && self.tab().sel.focus.is_none()).map(|i| i.min(n - 1)) else { return };
        let i = if self.shown_groups().is_empty() { Some(i) } else { self.geo().open_item(i, true).or_else(|| self.geo().open_item(i, false)) };
        let t = self.tab_mut();
        (t.sel.focus, t.sel.anchor) = (i, i);
    }

    /// A saved search. The search field shows its text (reload syncs it). A scoped one offers
    /// its folder in the scope bar, and clearing the field goes to that folder; an unscoped one
    /// returns to where the user was (search::landed).
    pub fn open_search(&mut self, text: String, scope: Option<PathBuf>) {
        self.go(Loc::Search { text, scope });
    }

    /// The tab moves to another place (whoever calls lists it).
    fn enter(&mut self, loc: Loc) {
        if let Loc::Folder(p) = &loc {
            // Asked for by the user: a drive that failed a while ago gets another try.
            fsys::retry(p);
        }
        let t = self.tab_mut();
        if matches!(loc, Loc::Search { .. } | Loc::Shell { .. }) {
            // The rows stay until the new ones come: they still know where they are.
            t.full_paths();
            t.sel = Selection::new(t.entries.len());
        }
        t.loc = loc;
        crate::viewstore::enter(t, true);
        crate::search::landed(t);
        t.scroll = 0.0;
        t.back = None;
        t.pending_select = None;
        t.rename_on_load = false;
        t.first_on_load = false;
        t.since = None;
    }

    pub fn go(&mut self, loc: Loc) {
        self.go_select(loc, None);
    }

    pub fn go_select(&mut self, loc: Loc, select: Option<String>) {
        self.past_error();
        let loc = loc.named();
        let t = self.tab_mut();
        if t.loc == loc {
            // Already here: an item asked for by name is still brought up.
            if select.is_some() {
                self.reload(select.as_deref());
                self.focus = Focus::Content;
                self.invalidate();
            }
            return;
        }
        let from = Step::of(t);
        t.hist.push(from);
        if crate::views::step_to(self, &loc) {
            // The column has its own selection; only another item needs it listed.
            if select.is_some() && self.tab().focused_name() != select {
                self.reload(select.as_deref());
            }
        } else {
            self.enter(loc);
            crate::views::reset_columns(self);
            self.reload(select.as_deref());
        }
        self.focus = Focus::Content;
        self.invalidate();
    }

    pub fn back(&mut self) {
        self.travel(true, 1);
    }

    pub fn forward(&mut self) {
        self.travel(false, 1);
    }

    /// `n` steps back or forward, as far as there are any.
    pub fn travel(&mut self, back: bool, n: usize) {
        // Mouse Back button, UIA: no click took focus from an open rename field.
        crate::win::end_rename(self);
        let t = self.tab_mut();
        if let Some(step) = t.hist.travel(back, n, Step::of(t)) {
            self.past_error();
            if step.look().view == View::Columns && crate::views::step_to(self, &step.loc) {
                // A column that was only passed on the way has nothing selected of its own.
                if self.tab().sel.focus.is_none() {
                    self.tab_mut().back = Some(step.at);
                    if !self.tab().loading {
                        self.come_back();
                        crate::views::sync_columns(self);
                    }
                }
                return;
            }
            self.enter(step.loc.clone());
            crate::views::reset_columns(self);
            step.put(self.tab_mut());
            self.reload(None);
            self.invalidate();
        }
    }

    /// Whether there is something above this place (what [`Self::up`] would do).
    pub fn can_up(&self) -> bool {
        !matches!(self.tab().loc, Loc::Computer | Loc::Recents | Loc::Tag(_) | Loc::Search { scope: None, .. })
    }

    pub fn up(&mut self) {
        let t = self.tab();
        match &t.loc {
            Loc::Folder(p) => match fsys::parent(p) {
                Some(parent) => {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.go_select(Loc::Folder(parent), name);
                }
                None => {
                    let label = fsys::display_name(p);
                    self.go_select(Loc::Computer, Some(label));
                }
            },
            Loc::Usage { dir, .. } => match fsys::parent(dir) {
                Some(parent) => {
                    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.go_select(Loc::Usage { dir: parent, files: false }, name);
                }
                None => {
                    let label = fsys::display_name(dir);
                    self.go_select(Loc::Computer, Some(label));
                }
            },
            Loc::Search { scope: Some(s), .. } => {
                let s = s.clone();
                self.go(Loc::Folder(s));
            }
            Loc::Shell { id, name } => {
                let (loc, name) = (crate::shellns::up_of(id), name.clone());
                self.go_select(loc, Some(name));
            }
            Loc::Duplicates(root) => {
                let root = root.clone();
                self.go(Loc::Folder(root));
            }
            Loc::Shelf | Loc::Home => self.go(Loc::Computer),
            _ => {}
        }
    }

    /// Opens entry `i`: folders navigate, files open with their default app (a picker picks them).
    pub fn open(&mut self, i: usize, new_tab: bool) {
        if self.pick.is_some() && crate::pick::open(self, i).is_some() {
            return;
        }
        crate::open::items(self, &[i], new_tab);
    }

    pub fn open_selection(&mut self) {
        if self.pick.is_some() {
            crate::pick::accept_selection(self);
            return;
        }
        let idx = self.tab().sel.indices();
        crate::open::items(self, &idx, false);
    }

    pub fn new_tab(&mut self, loc: Loc) {
        if let Loc::Folder(p) = &loc {
            fsys::retry(p);
        }
        let from = match (&loc, &self.tab().loc) {
            (Loc::Search { scope: Some(s), .. }, _) => Some(Loc::Folder(s.clone())),
            (Loc::Search { .. }, Loc::Search { .. }) => self.tab().find.from.clone(),
            (Loc::Search { .. }, here) => Some(here.clone()),
            _ => None,
        };
        let mut new = Tab::new(loc, View::List);
        new.find.from = from;
        crate::viewstore::enter(&mut new, false);
        if self.behind {
            // Listed when it is shown.
            new.stale = true;
            self.tabs.push(new);
            crate::session::touch();
            self.relayout();
            self.invalidate();
            return;
        }
        crate::player::stop(self.hwnd);
        let at = panes::card(&self.tabs, self.cur).end;
        self.cur = panes::insert(self, at, vec![new]);
        self.reload(None);
        crate::tabs::reveal(self, self.cur);
        self.invalidate();
    }

    pub fn close_tab(&mut self, i: usize) {
        if panes::count(&self.tabs) <= 1 {
            crate::win::close(self);
            return;
        }
        crate::tabs::closing(self, i);
        self.take_tab(i);
    }

    /// Takes the card of tab `i` out of a window that keeps others. When it is not the open one,
    /// that goes on as it is, with what plays in it.
    pub fn take_tab(&mut self, i: usize) -> Vec<Tab> {
        let open = panes::start(&self.tabs, i) == panes::start(&self.tabs, self.cur);
        let gone = panes::remove(self, i);
        if open {
            self.after_tab_switch();
        } else {
            crate::session::touch();
            self.relayout();
            self.invalidate();
        }
        gone
    }

    /// The card of tab `i` opens, in the half that was used last.
    pub fn switch_tab(&mut self, i: usize) {
        if i < self.tabs.len() && panes::start(&self.tabs, i) != panes::start(&self.tabs, self.cur) {
            self.cur = panes::landing(&self.tabs, i);
            self.after_tab_switch();
        }
    }

    /// Grouped by tags in a view that shows the groups (tags may have changed meanwhile).
    pub fn groups_by_tags(&self) -> bool {
        self.tab().sort == SortKey::Tags || self.tab().group == GroupKey::Tags && self.tab().view.shows_groups()
    }

    pub fn after_tab_switch(&mut self) {
        crate::player::stop(self.hwnd);
        self.bring_up();
        crate::win::sync_search_field(self);
        self.relayout();
        crate::tabs::reveal(self, self.cur);
        crate::win::watch_current(self);
        crate::win::set_title(self);
        self.invalidate();
    }

    /// The tab came on screen: lists what may have changed since it was there last.
    pub fn bring_up(&mut self) {
        self.tab_mut().changed = None;
        // Stale: tags changed or a shell listing landed while hidden. A search asks the index
        // again (live updates reach only the shown tab); a walk went on and only shows its finds.
        // A tag place has no watcher (renames, deletes and moves of tagged items), so it lists
        // again too, as does a tab grouped by tags. A folder is watched only while its tab is
        // shown: it lists again as well, behind the rows it had (selection and scroll stay). What
        // the shelf and the other lists of paths show may be gone since.
        let t = self.tab();
        if crate::search::keeps(t) && !t.stale {
            crate::search::show_walk(self);
            self.flush_deferred();
        } else if t.stale || !matches!(t.loc, Loc::Computer | Loc::Recents | Loc::Shell { .. }) || self.groups_by_tags() {
            // A tab that was closed or left while it was listed knows its item by name.
            let sel = self.tab_mut().pending_select.take();
            self.reload(sel.as_deref());
            crate::views::refresh_columns(self);
        } else {
            crate::search::request_sizes(self);
            self.flush_deferred();
        }
    }

    pub fn set_view(&mut self, v: View) {
        if v != View::List && matches!(self.tab().loc, Loc::Duplicates(_)) {
            return self.note(ONLY_LIST);
        }
        if v != View::List && self.tab().compare.is_some() {
            return self.note(crate::compare::ONLY_LIST);
        }
        crate::win::end_rename(self);
        let (first, own) = (self.prefs.folders_first, self.pick.is_none());
        let t = self.tab_mut();
        let before = crate::listsort::Order::of(t, first);
        if t.view == View::Columns {
            t.chain = crate::views::left_dirs(t);
            if v != t.view && own && t.loc.folder().is_some() {
                // The order was the columns' common one: the folder's own is not lost for it.
                crate::viewstore::look(&t.loc).put(t);
            }
        }
        t.view = v;
        t.scroll = 0.0;
        if v == View::Columns {
            // Its columns are lists of their own, without headers.
            crate::sieve::clear(self);
        }
        crate::viewstore::record(self);
        crate::views::reset_columns(self);
        if before != crate::listsort::Order::of(self.tab(), first) {
            // Columns and gallery show the plain sort order, icons and list the grouped one.
            self.reload_and_reveal();
        }
        self.relayout();
        crate::views::sync_columns(self);
        self.reveal_focus();
        self.invalidate();
    }

    /// A click on a column header: sorts by it, the next click turns the direction. In a search
    /// the third click is back at the best matches first, in other places at their own order.
    pub fn set_sort(&mut self, key: SortKey) {
        let t = self.tab();
        let natural = crate::columns::natural_asc(key);
        if t.sort != key || t.ranked() {
            self.sort_by(key, natural);
        } else if t.loc.has_rank() && t.asc != natural {
            self.tab_mut().by_rank = true;
            crate::viewstore::record(self);
            if matches!(self.tab().loc, Loc::Search { .. }) {
                crate::search::run(self);
            } else {
                self.reload(None);
                self.invalidate();
            }
        } else {
            self.sort_by(key, !t.asc);
        }
    }

    pub fn sort_by(&mut self, key: SortKey, asc: bool) {
        crate::win::end_rename(self);
        let t = self.tab_mut();
        (t.sort, t.asc) = (key, asc);
        t.by_rank &= !t.loc.has_rank();
        crate::viewstore::record(self);
        if matches!(self.tab().loc, Loc::Search { .. }) {
            if key == SortKey::Created {
                // Creation dates are not in the index; the query fetches them.
                crate::search::run(self);
            } else {
                crate::search::resort(self);
            }
        } else {
            // By these two the place sorts itself.
            if matches!(key, SortKey::Ticked | SortKey::Advice) { self.reload(None) } else { self.sort_again() }
            crate::views::refresh_columns(self);
        }
        self.invalidate();
    }

    /// The same list in its new order; the place is not listed again for that.
    fn sort_again(&mut self) {
        let t = self.tab_mut();
        if let Some(p) = list_key(&t.loc).filter(|p| t.loaded_dir.as_ref() == Some(p) && !t.loading) {
            // A narrowed place keeps the items the filter hides.
            let all = if t.find.filter.is_empty() { crate::sieve::whole(t) } else { &t.find.all };
            t.pending_list = Some((p, Ok(all.clone())));
        }
        self.reload(None);
    }

    /// The direction of the groups themselves, apart from the sorting inside them.
    pub fn set_group_asc(&mut self, asc: bool) {
        self.tab_mut().group_asc = Some(asc);
        crate::viewstore::record(self);
        self.sort_again();
        self.invalidate();
    }

    pub fn select_none(&mut self) {
        self.tab_mut().sel.clear();
        self.selected();
    }

    pub fn invert_selection(&mut self) {
        self.tab_mut().sel.invert();
        self.deselect_folded();
        self.selected();
    }

    /// Everything of the kinds selected now (a click on one photo, then all photos).
    pub fn select_same_kind(&mut self) {
        let t = self.tab_mut();
        let kind = |e: &Entry| if e.is_dir { "\u{1}".to_string() } else { e.ext().to_lowercase() };
        let kinds: std::collections::HashSet<String> = t.sel.indices().iter().map(|&i| kind(&t.entries[i])).collect();
        let all: Vec<usize> = (0..t.entries.len()).filter(|&i| kinds.contains(&kind(&t.entries[i]))).collect();
        t.sel.set_many(all, &[]);
        self.deselect_folded();
        self.selected();
    }

    fn selected(&mut self) {
        crate::pick::clamp(self);
        crate::views::sync_columns(self);
        self.invalidate();
    }

    pub fn set_group(&mut self, key: GroupKey) {
        if self.tab().loc.gives_groups() {
            return self.note(if self.tab().loc == Loc::Home { "Domů má vlastní skupiny." } else { ONLY_LIST });
        }
        crate::win::end_rename(self);
        if self.tab().group == key {
            return;
        }
        self.tab_mut().group = key;
        self.tab_mut().group_asc = None;
        self.tab_mut().closed.clear();
        crate::viewstore::record(self);
        if !self.tab().view.shows_groups() {
            // Columns and gallery show no groups; the key applies when the view comes back.
            if key != GroupKey::None {
                self.note("Skupiny se zobrazují v ikonách, seznamu, názvech a dlaždicích");
            }
            return;
        }
        // Async places (search, shell folders) show no stale headers until their list lands.
        let t = self.tab_mut();
        t.groups.clear();
        t.scroll = 0.0;
        // A search re-runs: grouping permuted its relevance order, and dates come with it.
        self.reload_and_reveal();
        self.invalidate();
    }

    /// Reloads and brings the focus into view, also when the list arrives later (search,
    /// shell folders). Armed before the reload, so a list that lands at once consumes it and
    /// a later live update never scrolls on its own.
    fn reload_and_reveal(&mut self) {
        let async_list = matches!(
            self.tab().loc,
            Loc::Search { .. } | Loc::Shell { .. } | Loc::Folder(_)
        );
        self.tab_mut().reveal_on_load = async_list;
        self.reload(None);
        if !self.tab().loading && matches!(self.tab().loc, Loc::Folder(_)) {
            self.tab_mut().reveal_on_load = false;
        }
        self.reveal_focus();
    }

    pub fn toggle_hidden(&mut self) {
        crate::prefs::change(self, |p| p.show_hidden = !p.show_hidden);
        self.note(if self.prefs.show_hidden {
            "Skryté soubory jsou zobrazené"
        } else {
            "Skryté soubory jsou skryté"
        });
    }

    /// A result worth a glance ("Cesta zkopírována").
    pub fn note(&mut self, s: &str) {
        self.show_note(s, false, 3500);
    }

    /// Once, in the first window of a new user: where the rest is found.
    pub fn welcome(&mut self) {
        self.show_note("Vítejte v Souborech.\nMezerník ukáže náhled souboru, Ctrl+K najde každý příkaz.\nVzhled a to, co otevírá složky, určíte v Nastavení (nabídka ⋯).", false, 30000);
    }

    /// Something did not work: stays longer, in the warning's colour.
    pub fn fail(&mut self, s: &str) {
        self.show_note(s, true, 9000);
    }

    /// Something is not as the user may think, and nobody will say it again. It takes the place of an
    /// earlier one, whose text ([`App::kept`]) belongs into it.
    pub fn keep(&mut self, s: &str) {
        self.show_note(s, true, KEPT);
    }

    /// The time of the note is over, or what it told of. One that is kept stays, or is seen again.
    pub fn pass_note(&mut self) {
        self.status_note = self.status_note.take().filter(|n| n.kept).or_else(|| self.under_note.take());
    }

    /// What did not work is put right, or the user went elsewhere: told on, it would seem to be about that.
    pub fn past_error(&mut self) {
        if self.status_note.as_ref().is_some_and(|n| n.bad && !n.kept) {
            self.close_note();
        }
    }

    /// The user has seen the note.
    pub fn close_note(&mut self) {
        self.status_note = self.under_note.take();
    }

    /// Asked by everything that changes the selected files: true, with the reason on screen, where
    /// the place only shows them.
    pub fn refuses(&mut self) -> bool {
        let why = self.tab().loc.refusal();
        why.into_iter().for_each(|s| self.fail(s));
        why.is_some() || crate::search::declines_part(self)
    }

    /// What the user still has to read.
    pub fn kept(&self) -> Option<&Note> {
        self.status_note.as_ref().filter(|n| n.kept).or(self.under_note.as_ref())
    }

    fn show_note(&mut self, s: &str, bad: bool, ms: u32) {
        self.under_note = self.kept().filter(|_| ms != KEPT).cloned();
        self.status_note = (!s.is_empty()).then(|| Note { text: s.to_string(), bad, at: Instant::now(), kept: ms == KEPT }).or_else(|| self.under_note.take());
        crate::win::arm_note_timer(self, ms);
        self.invalidate();
    }

    pub fn gfx(&self) -> Option<&Gfx> {
        self.gfx_ref.as_deref().or(self.gfx.as_ref())
    }

    // ---- geometry of the content area ---------------------------------------------------------

    /// The groups shown in this view, if any. Checked against the list so a stale partition
    /// can never index past it.
    pub fn shown_groups(&self) -> &[groups::Group] {
        let t = self.tab();
        let whole = t.groups.last().is_some_and(|g| g.start + g.len == t.entries.len());
        if t.view.shows_groups() && whole { &t.groups } else { &[] }
    }

    /// Vertical layout of the icon or list view (rows of items under group headers).
    pub fn geo(&self) -> groups::Geo<'_> {
        let (groups, n) = (self.shown_groups(), self.tab().entries.len());
        if self.tab().view.is_grid() {
            let g = self.grid();
            groups::Geo { groups, n, cols: g.cols, item_h: g.tile_h, header_h: layout::GROUP_ICONS_H }
        } else {
            groups::Geo { groups, n, cols: 1, item_h: layout::row_h(), header_h: layout::GROUP_LIST_H }
        }
    }

    /// Screen y of content y 0 (the first header or item).
    fn content_y0(&self) -> f32 {
        let pad = if self.tab().view.is_grid() { 8.0 } else { 4.0 };
        self.lay.body.y + pad - self.tab().scroll
    }

    pub fn group_header_rect(&self, g: usize) -> Rect {
        if self.tab().view == View::Names {
            return crate::names::header_rect(self, g);
        }
        let geo = self.geo();
        let b = self.lay.body;
        Rect::new(b.x, self.content_y0() + geo.top(g), b.w, geo.header_h)
    }

    /// The header pinned to the top of the view while its group scrolls under it.
    pub fn pinned_header(&self) -> Option<(usize, Rect)> {
        if self.tab().view == View::Names {
            return None;
        }
        let geo = self.geo();
        let y0 = self.content_y0();
        let b = self.lay.body;
        geo.pinned(b.y - y0).map(|(g, y)| (g, Rect::new(b.x, y0 + y, b.w, geo.header_h)))
    }

    pub fn group_header_at(&self, x: f32, y: f32) -> Option<usize> {
        if self.shown_groups().is_empty() || !self.lay.body.contains(x, y) {
            return None;
        }
        if self.tab().view == View::Names {
            return (0..self.shown_groups().len()).find(|&g| self.group_header_rect(g).contains(x, y));
        }
        if let Some((g, r)) = self.pinned_header() {
            if r.contains(x, y) {
                return Some(g);
            }
        }
        match self.geo().at(y - self.content_y0(), 0) {
            Spot::Header(g) => Some(g),
            _ => None,
        }
    }

    /// Items whose rows intersect the view, in order.
    pub fn visible_items(&self) -> Vec<usize> {
        let b = self.lay.body;
        if self.tab().view.sideways() {
            return self.unfolded(self.items_from(|r| r.r() > b.x, |r| r.x >= b.r()));
        }
        self.unfolded(self.items_from(|r| r.b() > b.y, |r| r.y >= b.b()))
    }

    /// These items without those of folded groups.
    fn unfolded(&self, of: std::ops::Range<usize>) -> Vec<usize> {
        let groups = self.shown_groups();
        if groups.iter().all(|g| !g.closed) {
            return of.collect();
        }
        groups.iter().filter(|g| !g.closed).flat_map(|g| g.start.max(of.start)..(g.start + g.len).min(of.end)).collect()
    }

    /// Folds group `g`, or opens it. What it hides is not selected: a command must never reach
    /// files the user cannot see.
    pub fn fold(&mut self, g: usize) {
        let Some(gr) = self.shown_groups().get(g).cloned() else { return };
        let names = self.tab().view == View::Names;
        let pinned = if names { crate::names::group_x(self, g) < self.tab().scroll } else { self.pinned_header().is_some_and(|p| p.0 == g) };
        let t = self.tab_mut();
        if gr.closed { t.closed.remove(&gr.label) } else { t.closed.insert(gr.label) };
        self.refolded();
        if pinned {
            // Its header stays where it was pressed: at the top, or at the left edge.
            self.tab_mut().scroll = if names { crate::names::group_x(self, g) } else { self.geo().top(g) };
            self.clamp_scroll();
        }
    }

    pub fn fold_all(&mut self, closed: bool) {
        let labels: Vec<String> = self.shown_groups().iter().filter(|_| closed).map(|g| g.label.clone()).collect();
        self.tab_mut().closed = labels.into_iter().collect();
        self.refolded();
    }

    fn refolded(&mut self) {
        crate::win::end_rename(self);
        groups::refold(self.tab_mut());
        self.deselect_folded();
        self.clamp_scroll();
        self.invalidate();
    }

    pub fn deselect_folded(&mut self) {
        self.tab_mut().deselect_folded();
    }

    /// The items from the first whose rect is `in_` up to the first that is `out`. Rects only move
    /// down (in sideways views right) with the index, so both ends are binary searches.
    fn items_from(&self, in_: impl Fn(Rect) -> bool, out: impl Fn(Rect) -> bool) -> std::ops::Range<usize> {
        let first_true = |pred: &dyn Fn(Rect) -> bool| {
            let (mut lo, mut hi) = (0, self.tab().entries.len());
            while lo < hi {
                let mid = (lo + hi) / 2;
                if pred(self.item_rect(mid)) { hi = mid } else { lo = mid + 1 }
            }
            lo
        };
        let lo = first_true(&in_);
        lo..first_true(&out).max(lo)
    }

    /// Row rectangle in list view, or in the active column of column view.
    pub fn row_rect(&self, i: usize) -> Rect {
        let b = self.lay.body;
        if self.tab().view == View::Columns {
            let y = b.y + 4.0 + i as f32 * layout::row_h() - self.tab().scroll;
            let x = crate::views::col_x(self, self.tab().cols_left.len());
            return Rect::new(x, y, layout::COL_W, layout::row_h());
        }
        Rect::new(b.x - self.tab().scroll_x, self.content_y0() + self.geo().pos(i).0, crate::paint::list_width(self), layout::row_h())
    }

    pub fn grid(&self) -> layout::Grid {
        if self.tab().view == View::Tiles {
            layout::tile_grid(&self.lay.body)
        } else {
            layout::grid(&self.lay.body, self.icon_size())
        }
    }

    pub fn tile_rect(&self, i: usize) -> Rect {
        let g = self.grid();
        let (y, c) = self.geo().pos(i);
        Rect::new(g.x0 + c as f32 * g.tile_w, self.content_y0() + y, g.tile_w, g.tile_h)
    }

    pub fn content_height(&self) -> f32 {
        let n = self.tab().entries.len();
        match self.tab().view {
            View::Icons | View::Tiles => 16.0 + self.geo().height(),
            View::Gallery => crate::views::strip_width(self),
            View::Names => crate::names::width(self),
            // A free row at the end, where the folder itself can be reached.
            View::List => self.geo().height() + 8.0 + layout::row_h(),
            View::Columns => crate::views::column_height(n),
        }
    }

    /// Visible extent along the scroll axis.
    fn viewport(&self) -> f32 {
        match self.tab().view {
            v if v.sideways() => self.lay.body.w,
            _ => self.lay.body.h,
        }
    }

    pub fn clamp_scroll(&mut self) {
        let max = (self.content_height() - self.viewport()).max(0.0);
        let across = (crate::paint::list_width(self) - self.lay.body.w).max(0.0);
        let t = self.tab_mut();
        t.scroll = t.scroll.clamp(0.0, max);
        t.scroll_x = t.scroll_x.clamp(0.0, across);
    }

    pub fn item_rect(&self, i: usize) -> Rect {
        match self.tab().view {
            View::Icons | View::Tiles => self.tile_rect(i),
            View::Gallery => crate::views::strip_tile(self, i),
            View::Names => crate::names::item_rect(self, i),
            _ => self.row_rect(i),
        }
    }

    /// Scrolls so the focused item is visible.
    pub fn reveal_focus(&mut self) {
        if let Some(f) = self.tab().sel.focus {
            self.reveal(f);
        }
    }

    /// Scrolls so item `f` is visible.
    pub fn reveal(&mut self, f: usize) {
        if f >= self.tab().entries.len() {
            return;
        }
        if self.shown_groups().get(self.geo().group_of(f)).is_some_and(|g| g.closed) {
            self.fold(self.geo().group_of(f));
        }
        let r = self.item_rect(f);
        if self.tab().view.sideways() {
            let s = self.lay.body;
            let t = self.tab_mut();
            if r.x < s.x + 8.0 {
                t.scroll -= s.x + 8.0 - r.x;
            } else if r.r() > s.r() - 8.0 {
                t.scroll += r.r() - (s.r() - 8.0);
            }
        } else {
            let b = self.lay.body;
            // Below the pinned group header; a group's first item brings its header along.
            let top = b.y + if self.shown_groups().is_empty() { 0.0 } else { self.geo().header_h };
            // Bottom first, then the top wins: a tile taller than the room sits at the top.
            let mut d = (r.b() - b.b()).max(0.0);
            if r.y - d < top {
                d = r.y - top;
            }
            self.tab_mut().scroll += d;
        }
        self.clamp_scroll();
        if self.tab().view == View::Columns {
            crate::views::reveal_columns(self);
        }
    }

    pub fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.lay.body.contains(x, y) {
            return None;
        }
        let t = self.tab();
        if self.pinned_header().is_some_and(|(_, r)| r.contains(x, y)) {
            return None;
        }
        match t.view {
            View::Icons | View::Tiles => {
                let g = self.grid();
                if x < g.x0 {
                    return None;
                }
                let c = ((x - g.x0) / g.tile_w) as usize;
                match self.geo().at(y - self.content_y0(), c) {
                    Spot::Item(i) if t.view == View::Tiles => self.tile_rect(i).inset(4.0, 3.0).contains(x, y).then_some(i),
                    Spot::Item(i) => crate::paint::tile_hit(self, i, x, y).then_some(i),
                    _ => None,
                }
            }
            View::Gallery => self.items_from(|r| r.r() > x, |r| r.x > x).find(|&i| self.item_rect(i).contains(x, y)),
            View::Names => crate::names::item_at(self, x, y),
            View::Columns => {
                let cx = crate::views::col_x(self, t.cols_left.len());
                if x < cx || x >= cx + layout::COL_W {
                    return None;
                }
                let ry = y - self.lay.body.y - 4.0 + t.scroll;
                let i = (ry / layout::row_h()).floor();
                (i >= 0.0 && (i as usize) < t.entries.len()).then_some(i as usize)
            }
            View::List => match self.geo().at(y - self.content_y0(), 0) {
                Spot::Item(i) => Some(i),
                _ => None,
            },
        }
    }

    pub fn items_in(&self, band: &Rect) -> Vec<usize> {
        let near = if self.tab().view.sideways() {
            self.items_from(|r| r.r() > band.x, |r| r.x > band.r())
        } else {
            self.items_from(|r| r.b() > band.y, |r| r.y > band.b())
        };
        self.unfolded(near).into_iter().filter(|&i| self.item_rect(i).inset(layout::INSET, 2.0).intersects(band)).collect()
    }

    pub fn page_rows(&self) -> isize {
        match self.tab().view {
            View::Icons | View::Tiles => {
                let g = self.grid();
                ((self.lay.body.h / g.tile_h) as isize).max(1) * g.cols as isize
            }
            View::Gallery => 5,
            _ => ((self.lay.body.h / layout::row_h()) as isize - 1).max(1),
        }
    }
}

pub fn dir_listed(app: &mut App, l: LPARAM) {
    let listed = unsafe { Box::from_raw(l.0 as *mut fsys::DirListed) };
    finish_dir_list(app, *listed);
}

/// A late listing arrived. Only the pane that still waits for that very request takes it; a hidden
/// tab lists again when it is shown.
pub fn finish_dir_list(app: &mut App, listed: fsys::DirListed) {
    let shown: Vec<usize> = panes::shown(app).collect();
    let mut mine = None;
    for (k, t) in app.tabs.iter_mut().enumerate() {
        let its = t.req.as_ref().is_some_and(|r| r.id == listed.id && r.dir == listed.path || r.id == listed.id && listed.id != 0);
        if its {
            t.req = None;
        }
        if its && mine.is_none() && shown.contains(&k) {
            mine = Some(k);
        } else if its || !shown.contains(&k) && t.loc.folder() == Some(listed.path.as_path()) {
            t.stale = true;
        }
    }
    match mine {
        Some(k) => panes::with_pane(app, k, |app| take_dir_list(app, listed)),
        None => crate::views::pane_listed(app, listed),
    }
}

fn take_dir_list(app: &mut App, listed: fsys::DirListed) {
    let key = list_key(&app.tab().loc).unwrap_or_default();
    let t = app.tab_mut();
    t.took = listed.took;
    t.pending_list = Some((key, listed.result));
    if app.busy() {
        // The rows must not move now; flush_deferred takes it from here.
        app.tab_mut().stale = true;
        return;
    }
    app.reload(None);
    rename_listed(app);
    app.invalidate();
}

/// The new item somebody waits to name is in the list now, unless that is still being sorted
/// (listsort::away, which comes here too).
pub fn rename_listed(app: &mut App) {
    // In the pane that is not in use, or below a sheet, the item is only selected: its field would take
    // the keyboard.
    if !app.tab().loading && std::mem::take(&mut app.tab_mut().rename_on_load) && !app.offscreen && !app.hwnd.is_invalid() && !app.guest && !app.sheet_open() {
        crate::win::begin_rename(app);
    }
}

/// A drive or share that kept readers waiting answered, or failed after all: the tabs and columns
/// that waited behind it list now, or say that it does not respond.
pub fn roots_answered(app: &mut App) {
    let cur = app.cur;
    for k in 0..app.tabs.len() {
        let t = &mut app.tabs[k];
        let Some(p) = t.loc.dir_shown() else { continue };
        let (dead, hung) = (fsys::dead(p), fsys::hung(p));
        let silent = describe_io(&std::io::Error::from_raw_os_error(1460));
        if t.waiting && dead {
            (t.waiting, t.loading, t.since, t.error) = (false, false, None, Some(silent));
        } else if !hung && (t.waiting || t.error == Some(silent)) {
            t.stale = true;
            if k == cur && !app.busy() {
                app.reload(None);
            }
        }
    }
    panes::each_shown(app, crate::views::panes_answered);
    crate::tree::answered(app);
    app.invalidate();
}

/// Items in the lists of paths are known better now: these list again, hidden ones when they are shown.
pub fn paths_answered(app: &mut App) {
    app.tabs.iter_mut().filter(|t| t.loc.lists_paths()).for_each(|t| t.stale = true);
    if app.tab().loc.lists_paths() && !app.busy() {
        app.reload(None);
    }
    app.invalidate();
}

const ONLY_LIST: &str = "Duplicity se zobrazují jen jako seznam.";

const SLOW: &str = "Síťová místa a zařízení mohou chvíli trvat.";

/// What an empty view says while its listing runs: a disk that spins up or a server that does not
/// answer is named once it takes long. (title, hint)
pub fn waiting_text(t: &Tab) -> (&'static str, &'static str) {
    if matches!(t.loc, Loc::Duplicates(_)) {
        return ("Hledají se duplicity…", "");
    }
    let Some(p) = t.loc.dir_shown() else {
        let far = matches!(&t.loc, Loc::Shell { id, .. } if !crate::shellns::is_recycle_bin(id) && crate::shellns::archive_of(id).is_none());
        return ("Načítání…", if far { SLOW } else { "" });
    };
    let waited = t.since.map_or(Duration::ZERO, |s| s.elapsed()).max(if t.waiting { fsys::stuck_for(p) } else { Duration::ZERO });
    waiting_for(waited, crate::links::remote(p))
}

pub fn waiting_for(waited: Duration, remote: bool) -> (&'static str, &'static str) {
    match (waited.as_secs(), remote) {
        (0..3, true) => ("Načítání…", SLOW),
        (0..3, false) => ("Načítání…", ""),
        (3..20, false) => ("Disk se probouzí…", "Složka se zobrazí, jakmile odpoví. Můžete se také vrátit zpět."),
        (_, false) => ("Jednotka neodpovídá", "Odpojte ji a zkuste ji připojit znovu, nebo se vraťte zpět."),
        (3..20, true) => ("Čeká se na server…", "Složka se zobrazí, jakmile odpoví. Můžete se také vrátit zpět."),
        (_, true) => ("Server neodpovídá", "Zkontrolujte připojení k síti, nebo se vraťte zpět."),
    }
}

/// The reason alone, for a sentence that says itself what did not go.
pub fn io_reason(e: &std::io::Error) -> String {
    e.raw_os_error().map_or_else(|| e.to_string(), |c| crate::shell::ops::reason(windows::core::HRESULT::from_win32(c as u32)))
}

pub fn describe_io(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(5) => "K této složce nemáte přístup.".into(),
        Some(2) | Some(3) => "Složka neexistuje nebo byla přesunuta.".into(),
        Some(15) => "Jednotka není připojená.".into(),
        Some(21) => "Zařízení není připravené.".into(),
        Some(53) | Some(67) => "Síťové umístění není dostupné.".into(),
        Some(crate::placebar::LOCKED) => "Jednotku zamkl nástroj BitLocker.".into(),
        Some(crate::links::UNOPENED) => crate::links::SERVER.into(),
        Some(86) | Some(1326) | Some(1327) | Some(1331) => "Server vyžaduje jméno a heslo.".into(),
        Some(1460) => "Jednotka neodpovídá. Odpojte ji a zkuste ji připojit znovu.".into(),
        Some(code) => format!("Složku nelze otevřít: {}.", crate::shell::ops::reason(windows::core::HRESULT::from_win32(code as u32))),
        None => format!("Složku nelze otevřít ({e})."),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn test_entry(name: &str) -> Entry {
        Entry {
            name: name.into(),
            is_dir: false,
            size: 10,
            modified: 0,
            created: 0,
            attrs: 0,
            full: None,
            shell: None,
            origin: None,
            sized: false,
            label: None,
        }
    }

    #[test]
    fn up_is_offered_where_it_leads_somewhere() {
        let bin = crate::shellns::recycle_bin().unwrap();
        let search = |scope| Loc::Search { text: "a".into(), scope };
        for loc in [Loc::Computer, Loc::Recents, Loc::Tag(0), Loc::Folder(r"C:\".into()), Loc::Folder(r"X:\a".into()), bin, search(None), search(Some(r"X:\a".into())), Loc::Duplicates(r"X:\a".into()), Loc::Shelf, Loc::Home] {
            let mut app = App::new(Loc::Computer);
            app.offscreen = true;
            app.tab_mut().loc = loc.clone();
            let can = app.can_up();
            app.up();
            assert_eq!(can, app.tab().loc != loc, "{loc:?}");
        }
    }

    /// What duplicates, the shelf and „Domů“ answer everywhere. „home“ stays the user's own folder, and
    /// nobody gets to duplicates by a name.
    #[test]
    fn lists_of_paths_have_their_answers() {
        let root = PathBuf::from(r"X:\Fotky");
        let all = [Loc::Duplicates(root.clone()), Loc::Shelf, Loc::Home];
        let of = |f: &dyn Fn(&App) -> String| {
            all.each_ref().map(|l| {
                let mut app = App::new(l.clone());
                app.offscreen = true;
                crate::viewstore::enter(app.tab_mut(), false);
                f(&app)
            })
        };
        assert_eq!(of(&|a| a.tab().loc.title()), ["Duplicity: Fotky", "Polička", "Domů"]);
        assert_eq!(of(&|a| format!("{:?}", a.tab().loc.dir_shown())), [r#"Some("X:\\Fotky")"#, "None", "None"]);
        assert_eq!(of(&crate::address::text_of), [r"X:\Fotky", "Polička", "Domů"]);
        assert_eq!(of(&|a| crate::address::of(&a.tab().loc)), [r"X:\Fotky", "", ""]);
        assert_eq!(of(&|a| crate::session::place_text(&a.tab().loc)), ["folder\tX:\\Fotky", "shelf", "home"]);
        assert_eq!(of(&|a| crate::target::explorer_args(&a.tab().loc, Some(Path::new(r"X:\a.txt")))), [r#""X:\Fotky""#, r#"/select,"X:\a.txt""#, r#"/select,"X:\a.txt""#]);
        assert_eq!(of(&|a| format!("{:?} {:?} {}", a.tab().view, a.tab().group, a.tab().ranked())), ["List Given true", "List None true", "Tiles Given true"]);
        assert_eq!(of(&|a| format!("{:?}", crate::columns::shown(a).iter().map(|c| c.0).take(2).collect::<Vec<_>>())), ["[Name, Ticked]", "[Name, Location]", "[Name, Location]"]);
        for name in ["Polička", "shelf", "home", "Duplicity", "Duplicity: Fotky"] {
            if let crate::address::Found::Place(crate::target::Target::Open { loc, .. }) = crate::address::resolve(name, None) {
                assert!(!all.contains(&loc) && !matches!(loc, Loc::Duplicates(_)), "{name}");
            }
        }
        // Only „Domů“ can be where fm starts, and only for who asks for it.
        assert_eq!(crate::target::STARTS.iter().filter(|s| all.contains(&crate::target::start_loc(s.0))).map(|s| s.0).collect::<Vec<_>>(), ["overview"]);
        assert!(!crate::sidebar::build(&Default::default()).iter().any(|r| matches!(r, crate::sidebar::Row::Item { loc, .. } if all.contains(loc))));
    }

    /// A place lists in its own order until a column is clicked, the third click is back at it.
    /// Its own groups stay, whatever is asked for.
    #[test]
    fn a_place_keeps_its_own_order_and_groups() {
        for loc in [Loc::Duplicates(r"X:\".into()), Loc::Shelf, Loc::Home] {
            let mut app = App::new(loc.clone());
            app.offscreen = true;
            crate::viewstore::enter(app.tab_mut(), false);
            let row = |n: &str| Entry { full: Some(format!(r"X:\{n}").into()), ..test_entry(n) };
            let rows = || ["z", "a", "m", "b"].map(row).to_vec();
            let names = |app: &App| app.tab().entries.iter().map(|e| e.name.clone()).collect::<String>();
            let fill = |app: &mut App| {
                app.tab_mut().given = groups::Given { labels: vec!["2".into(), "1".into()], of: [("z", 1), ("a", 0), ("m", 1), ("b", 0)].map(|(n, g)| (format!(r"X:\{n}").into(), g)).into() };
                app.fill(rows());
            };
            fill(&mut app);
            let own = loc.gives_groups();
            assert_eq!(names(&app), if own { "abzm" } else { "zamb" }, "{loc:?}");
            app.set_group(GroupKey::Kind);
            app.set_group_asc(false);
            assert_eq!((app.tab().group, app.status_note.take().is_some()), if own { (GroupKey::Given, true) } else { (GroupKey::Kind, false) });
            app.set_group(GroupKey::None);
            // Asked for again, a place lists itself.
            fill(&mut app);
            app.set_sort(SortKey::Name);
            assert_eq!((names(&app).as_str(), app.tab().ranked()), ("abmz", false));
            app.set_sort(SortKey::Name);
            assert_eq!(names(&app), if own { "bazm" } else { "zmba" }, "groups do not turn");
            app.set_sort(SortKey::Name);
            assert!(app.tab().ranked());
            fill(&mut app);
            assert_eq!(names(&app), if own { "abzm" } else { "zamb" });
            // Its look is not one other places could take over.
            assert_eq!(crate::viewstore::Look::of(app.tab()).group, GroupKey::None);
            app.status_note = None;
            app.set_view(View::Icons);
            let only_list = matches!(loc, Loc::Duplicates(_));
            assert_eq!((app.tab().view == View::List, app.status_note.take().map(|n| n.text)), (only_list, only_list.then(|| ONLY_LIST.to_string())));
        }
    }

    /// Several folders open from the tab they are selected in, not from the one just opened.
    #[test]
    fn opens_exactly_the_selected_folders() {
        let root = std::env::temp_dir().join(format!("fm-open-{}", std::process::id()));
        for d in ["a", r"b\inside", "c"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let mut app = App::new(Loc::Folder(root.clone()));
        app.offscreen = true;
        app.reload(None);
        assert_eq!(app.tab().entries.len(), 3);
        app.tab_mut().sel.select_all();
        app.open_selection();
        let locs: Vec<_> = app.tabs.iter().map(|t| t.loc.folder().unwrap().to_path_buf()).collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(locs, [root.clone(), root.join("a"), root.join("b"), root.join("c")]);
        assert_eq!(app.cur, 3);
    }

    /// A tree of its own, a window's tab in it, and helpers for the steps below.
    struct Walk(PathBuf, App);
    impl Walk {
        fn new(name: &str, files: &[(&str, u64)]) -> Walk {
            let root = std::env::temp_dir().join(format!("fm-nav-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            for (f, days) in files {
                let p = root.join(f);
                let at = std::time::SystemTime::now() - Duration::from_secs(days * 86_400);
                // "x/" is a folder; it is dated after what is put in it.
                if f.ends_with('/') {
                    std::fs::create_dir_all(&p).unwrap();
                } else {
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    std::fs::write(&p, "x").unwrap();
                }
                use std::os::windows::fs::OpenOptionsExt;
                std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(&p).unwrap().set_modified(at).unwrap();
            }
            crate::viewstore::fake_places(&root);
            let mut app = App::new(Loc::Folder(root.clone()));
            app.offscreen = true;
            app.reload(None);
            Walk(root, app)
        }
        fn at(&self, p: &str) -> Loc {
            Loc::Folder(if p.is_empty() { self.0.clone() } else { self.0.join(p) })
        }
        fn go(&mut self, p: &str) {
            let l = self.at(p);
            self.1.go(l);
        }
        fn select(&mut self, name: &str) {
            let i = self.1.tab().entries.iter().position(|e| e.name == name).unwrap();
            self.1.tab_mut().sel.select_only(i);
            crate::views::sync_columns(&mut self.1);
        }
        fn names(&self) -> Vec<&str> {
            self.1.tab().entries.iter().map(|e| e.name.as_str()).collect()
        }
        fn left(&self) -> Vec<String> {
            self.1.tab().cols_left.iter().map(|p| p.dir.file_name().unwrap().to_string_lossy().into_owned()).collect()
        }
        fn order(&self) -> (SortKey, bool, GroupKey) {
            (self.1.tab().sort, self.1.tab().asc, self.1.tab().group)
        }
    }
    impl Drop for Walk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const NEWEST: (SortKey, bool, GroupKey) = (SortKey::Modified, false, GroupKey::Modified);
    const BY_NAME: (SortKey, bool, GroupKey) = (SortKey::Name, true, GroupKey::None);

    #[test]
    fn the_newest_is_on_top_however_the_place_is_entered() {
        let mut w = Walk::new("newest", &[
            ("Downloads/zzz-new.txt", 0), ("Downloads/bbb-year.txt", 400), ("Downloads/old/x.txt", 0), ("Downloads/old/", 2000), ("Downloads/new/x.txt", 0), ("Downloads/new/", 0),
            ("Pictures/Screenshots/zzz-new.png", 0), ("Pictures/Screenshots/aaa-old.png", 300), ("Pictures/Screenshots/old/", 2000), ("plain/b.txt", 1), ("plain/a.txt", 2),
        ]);
        let grouped = ["new", "zzz-new.txt", "bbb-year.txt", "old"];
        // From a list, and Back and Forward.
        w.go("Downloads");
        assert_eq!((w.order(), w.names()), (NEWEST, grouped.to_vec()), "folders first inside a date");
        w.go("plain");
        assert_eq!(w.order(), BY_NAME);
        w.1.back();
        assert_eq!((w.order(), w.names()), (NEWEST, grouped.to_vec()));
        // From Columns: by a jump, through the parent's column and back by Alt+Up. No groups are
        // shown there, so the newest is above the folders.
        w.go("plain");
        w.1.set_view(View::Columns);
        w.go("Downloads");
        fn flat(w: &Walk) -> (bool, Vec<&str>, SortKey, bool) {
            (w.1.tab().view == View::Columns, w.names()[2..].to_vec(), w.1.tab().sort, w.1.tab().asc)
        }
        let want = (true, vec!["bbb-year.txt", "old"], SortKey::Modified, false);
        assert_eq!(flat(&w), want);
        w.go("");
        assert_eq!(w.order().0, SortKey::Name);
        w.select("Downloads");
        assert_eq!(w.1.tab().col_right.as_ref().unwrap().entries.last().unwrap().name, "old", "the next column too");
        assert!(crate::views::column_right(&mut w.1, true));
        assert_eq!(flat(&w), want);
        w.select("new");
        assert!(crate::views::column_right(&mut w.1, true));
        assert_eq!(w.order().0, SortKey::Name, "folders in it do not take its order over");
        w.1.up();
        assert_eq!(flat(&w), want);
        // Shown as a list again it is grouped, and that is what is remembered.
        w.1.set_view(View::List);
        assert_eq!((w.order(), w.names()), (NEWEST, grouped.to_vec()));
        w.go("plain");
        w.1.set_view(View::List);
        assert_eq!((w.order(), w.names()), (BY_NAME, vec!["a.txt", "b.txt"]), "nor do others");
        w.go("Downloads");
        assert_eq!(w.order(), NEWEST);
        // A new tab.
        let l = w.at("Downloads");
        w.1.new_tab(l);
        assert_eq!((w.order(), w.names()), (NEWEST, grouped.to_vec()));
        // Screenshots: the newest even above folders. The user's own order there still wins.
        w.go("Pictures/Screenshots");
        assert_eq!(w.names(), ["zzz-new.png", "aaa-old.png", "old"]);
        w.1.sort_by(SortKey::Name, true);
        assert_eq!(w.names(), ["old", "aaa-old.png", "zzz-new.png"]);
        // The Recycle Bin (its list comes from the shell: only the order it asks for).
        if let Some(bin) = crate::shellns::recycle_bin() {
            let mut t = Tab::new(bin, View::List);
            crate::viewstore::enter(&mut t, true);
            let mut v = vec![Entry { is_dir: true, modified: 1, ..test_entry("old") }, Entry { modified: 2, ..test_entry("new") }];
            crate::listsort::Order::of(&t, true).sort(&mut v, Path::new(""));
            assert_eq!(v[0].name, "new");
        }
    }

    #[test]
    fn back_brings_the_list_as_it_was_left() {
        let files: Vec<String> = (100..400).map(|i| format!("many/d{i}/")).collect();
        let files: Vec<(&str, u64)> = files.iter().map(|f| (f.as_str(), 0)).chain([("empty/", 0)]).collect();
        let mut w = Walk::new("back", &files);
        w.go("many");
        w.select("d250");
        w.1.tab_mut().scroll = 3700.0;
        w.1.go(Loc::Folder(w.0.join("many/d250")));
        assert_eq!((w.1.tab().scroll, w.1.tab().sel.focus), (0.0, None));
        w.1.back();
        assert_eq!((w.1.tab().scroll, w.1.tab().focused_name().as_deref()), (3700.0, Some("d250")));
        w.1.forward();
        w.1.back();
        assert_eq!(w.1.tab().scroll, 3700.0);
        // Left before it was listed: still remembered.
        let l = w.at("empty");
        w.1.go(l);
        w.1.tab_mut().back = Some(At { item: None, scroll: 5.0 });
        assert_eq!(Step::of(w.1.tab()).at.scroll, 5.0);
    }

    #[test]
    fn columns_stay_when_a_folder_in_them_is_opened() {
        let mut w = Walk::new("columns", &[("a/x/y/deep.txt", 0), ("a/z.txt", 0), ("b/", 0)]);
        w.1.set_view(View::Columns);
        let root = w.0.file_name().unwrap().to_string_lossy().into_owned();
        w.select("a");
        w.1.open_selection();
        assert_eq!((w.1.tab().loc.clone(), w.left()), (w.at("a"), vec![root.clone()]));
        w.select("x");
        w.1.open_selection();
        assert_eq!((w.1.tab().loc.clone(), w.left()), (w.at("a/x"), vec![root.clone(), "a".into()]));
        w.1.up();
        assert_eq!((w.left(), w.1.tab().focused_name().as_deref()), (vec![root.clone()], Some("x")));
        // Another view and back.
        w.1.set_view(View::List);
        assert!(w.left().is_empty());
        w.1.set_view(View::Columns);
        assert_eq!(w.left(), [root.clone()]);
        assert_eq!(w.1.tab().cols_left[0].sel.first().map(|i| w.1.tab().cols_left[0].entries[i].name.clone()).as_deref(), Some("a"));
        // A search from the middle, and a place shown its own way: Back is to the same columns.
        crate::search::typed(&mut w.1, "z");
        assert_eq!(w.1.tab().view, View::List);
        crate::search::leave(&mut w.1);
        assert_eq!((w.1.tab().view, w.left()), (View::Columns, vec![root.clone()]));
        w.1.go(Loc::Computer);
        assert_eq!(w.1.tab().view, View::Tiles);
        w.1.back();
        assert_eq!((w.1.tab().view, w.left(), w.1.tab().focused_name().as_deref()), (View::Columns, vec![root], Some("x")));
        // A jump elsewhere starts anew.
        w.go("b");
        assert!(w.left().is_empty());
        // Up from the first column, and Back: the column is there, with what was selected in it.
        w.go("a");
        w.select("z.txt");
        w.1.up();
        w.1.back();
        assert_eq!((w.1.tab().loc.clone(), w.1.tab().focused_name().as_deref()), (w.at("a"), Some("z.txt")));
    }

    #[test]
    fn back_to_results_keeps_their_order_and_the_item() {
        // The same name in two folders: the one that was opened is selected.
        let mut w = Walk::new("results", &[("s/found 1/", 1), ("s/found 2/", 2), ("s/found 3/", 3)]);
        w.go("s");
        crate::search::typed(&mut w.1, "found");
        w.1.sort_by(SortKey::Modified, false);
        assert_eq!(w.names(), ["found 1", "found 2", "found 3"]);
        w.select("found 2");
        w.go("s/found 2");
        w.1.back();
        let t = w.1.tab();
        assert_eq!((t.sort, t.asc, t.by_rank, t.focused_name().as_deref()), (SortKey::Modified, false, false, Some("found 2")));
        let twice = |d: &str| Entry { full: Some(PathBuf::from(format!(r"Q:\{d}\same"))), ..test_entry("same") };
        let mut t = Tab::new(Loc::Search { text: "same".into(), scope: None }, View::List);
        t.entries = vec![twice("a"), twice("b")];
        t.sel = Selection::new(2);
        t.sel.select_only(1);
        assert_eq!(Step::of(&t).at.find(&t.entries), Some(1), "by path: names repeat");
        // Another query starts by relevance again.
        crate::search::typed(&mut w.1, "");
        crate::search::typed(&mut w.1, "found");
        assert!(w.1.tab().by_rank);
    }

    #[test]
    fn the_keyboard_stays_where_an_item_disappeared() {
        let files: Vec<String> = (10..40).map(|i| format!("f{i}.txt")).collect();
        let mut w = Walk::new("gone", &files.iter().map(|f| (f.as_str(), 0)).collect::<Vec<_>>());
        let gone = |w: &mut Walk, name: &str| {
            w.select(name);
            std::fs::remove_file(w.0.join(name)).unwrap();
            w.1.reload(None);
            (w.1.tab().sel.count(), w.1.tab().focused_name())
        };
        assert_eq!(gone(&mut w, "f20.txt"), (0, Some("f21.txt".into())));
        assert_eq!(gone(&mut w, "f39.txt"), (0, Some("f38.txt".into())), "the last one");
        // Another folder starts with nothing.
        std::fs::create_dir(w.0.join("d")).unwrap();
        w.go("d");
        assert_eq!(w.1.tab().sel.focus, None);
    }

    #[test]
    fn describe_io_timeout_message() {
        let err = std::io::Error::from_raw_os_error(1460);
        assert_eq!(
            describe_io(&err),
            "Jednotka neodpovídá. Odpojte ji a zkuste ji připojit znovu."
        );
        // No Rust "(os error …)", and only one thing said once.
        for (code, text) in [(19, "Složku nelze otevřít: disk je chráněný proti zápisu."), (1326, "Server vyžaduje jméno a heslo."), (64, "Složku nelze otevřít: spojení bylo přerušeno.")] {
            assert_eq!(describe_io(&std::io::Error::from_raw_os_error(code)), text);
        }
    }

    #[test]
    fn finish_dir_list_delivers_select_marks_hidden_stale_and_defers_when_busy() {
        let mut app = App::new(Loc::Folder(PathBuf::from(r"Q:\alpha")));
        app.offscreen = true;
        assert!(app.tab().loading);
        app.tab_mut().pending_select = Some("beta.txt".into());
        app.tabs.push(Tab::new(Loc::Folder(PathBuf::from(r"Q:\alpha")), View::List));

        // Busy tab defers the delivered list and marks stale without replacing rows yet.
        app.pressed = Hit::Row(0);
        finish_dir_list(
            &mut app,
            fsys::DirListed {
                path: PathBuf::from(r"Q:\alpha"),
                result: Ok(vec![test_entry("one.txt"), test_entry("beta.txt")]),
                id: 0,
                took: Duration::ZERO,
            },
        );
        assert!(app.tab().stale);
        assert!(app.tabs[1].stale);
        assert!(app.tab().entries.is_empty());

        // Releasing press flushes the deferred listing and consumes pending_select.
        app.pressed = Hit::None;
        app.flush_deferred();
        assert!(!app.tab().loading);
        assert!(!app.tab().stale);
        assert_eq!(app.tab().entries.len(), 2);
        assert_eq!(app.tab().focused_name().as_deref(), Some("beta.txt"));
        assert_eq!(app.tab().loaded_dir.as_deref(), Some(Path::new(r"Q:\alpha")));
    }

    #[test]
    fn late_dir_loading_keeps_same_folder_rows_and_clears_different_folder_rows() {
        let mut app = App::new(Loc::Folder(PathBuf::from(r"Q:\alpha")));
        let t = app.tab_mut();
        t.entries = vec![test_entry("a.txt"), test_entry("b.txt")];
        t.icon_idx = vec![1, 2];
        t.sel = Selection::new(2);
        t.sel.select_only(1);
        t.loaded_dir = Some(PathBuf::from(r"Q:\alpha"));

        // Refresh of the same folder keeps existing rows and selection while loading.
        app.mark_dir_loading(Path::new(r"Q:\alpha"), None);
        assert!(app.tab().loading);
        assert!(app.tab().error.is_none());
        assert_eq!(app.tab().entries.len(), 2);
        assert_eq!(app.tab().focused_name().as_deref(), Some("b.txt"));

        // Navigating to a different folder clears old rows so actions never target the wrong dir.
        app.tab_mut().loc = Loc::Folder(PathBuf::from(r"Q:\beta"));
        app.mark_dir_loading(Path::new(r"Q:\beta"), Some("pick.txt"));
        assert!(app.tab().loading);
        assert!(app.tab().error.is_none());
        assert!(app.tab().entries.is_empty());
        assert!(app.tab().icon_idx.is_empty());
        assert!(app.tab().groups.is_empty());
        assert!(app.tab().loaded_dir.is_none());
        assert_eq!(app.tab().pending_select.as_deref(), Some("pick.txt"));
    }

    /// A window that lists in the background as a real one does, without one.
    fn waiting_app(id: u64) -> App {
        let mut app = App::new(Loc::Folder(PathBuf::from(r"Q:\alpha")));
        app.tab_mut().req = Some(ListReq { id, dir: PathBuf::from(r"Q:\alpha"), hidden: false });
        app
    }

    fn reply(id: u64, names: &[&str]) -> fsys::DirListed {
        fsys::DirListed { path: PathBuf::from(r"Q:\alpha"), result: Ok(names.iter().map(|n| test_entry(n)).collect()), id, took: Duration::from_millis(5) }
    }

    #[test]
    fn only_the_newest_listing_counts() {
        let mut app = waiting_app(8);
        // Asked for before hidden files were turned on; the newer one is still running.
        finish_dir_list(&mut app, reply(7, &["old.txt"]));
        assert!(app.tab().loading && app.tab().entries.is_empty(), "old news");
        finish_dir_list(&mut app, reply(8, &["new.txt", "also.txt"]));
        assert!(!app.tab().loading);
        assert_eq!(app.tab().entries.len(), 2);
        finish_dir_list(&mut app, reply(7, &["old.txt"]));
        assert_eq!(app.tab().entries.len(), 2);
    }

    #[test]
    fn a_refresh_while_loading_keeps_the_item_to_select() {
        let mut app = waiting_app(9);
        app.mark_dir_loading(Path::new(r"Q:\alpha"), Some("beta.txt"));
        app.mark_dir_loading(Path::new(r"Q:\alpha"), None);
        finish_dir_list(&mut app, reply(9, &["one.txt", "beta.txt"]));
        assert_eq!(app.tab().focused_name().as_deref(), Some("beta.txt"));
        assert!(app.tab().pending_select.is_none());
        // Somewhere else it means nothing.
        app.tab_mut().pending_select = Some("beta.txt".into());
        app.go(Loc::Folder(PathBuf::from(r"Q:\gama")));
        assert!(app.tab().pending_select.is_none());
    }

    #[test]
    fn a_hidden_tab_lists_again_when_shown() {
        let dir = std::env::temp_dir().join(format!("fm-hidden-tab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a", "b", "c"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let mut app = App::new(Loc::Folder(dir.clone()));
        app.offscreen = true;
        app.reload(None);
        app.tab_mut().sel.select_only(2);
        app.new_tab(Loc::Computer);
        std::fs::remove_file(dir.join("a")).unwrap();
        std::fs::write(dir.join("d"), "").unwrap();
        app.switch_tab(0);
        let names: Vec<_> = app.tab().entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["b", "c", "d"]);
        assert_eq!(app.tab().focused_name().as_deref(), Some("c"), "the selection stays on its item");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wait_says_what_it_waits_for() {
        let t = |s, remote| waiting_for(Duration::from_secs(s), remote).0;
        assert_eq!([t(1, false), t(4, false), t(30, false)], ["Načítání…", "Disk se probouzí…", "Jednotka neodpovídá"]);
        assert_eq!([t(1, true), t(4, true), t(30, true)], ["Načítání…", "Čeká se na server…", "Server neodpovídá"]);
        // The network is named only where it is waited for, and no count is claimed yet.
        let mut app = App::new(Loc::Recents);
        app.offscreen = true;
        let bin = crate::shellns::recycle_bin().unwrap();
        for (loc, hint) in [(Loc::Recents, ""), (bin, ""), (Loc::Folder(r"C:\x".into()), ""), (Loc::Folder(r"\\srv\share".into()), SLOW), (crate::shellns::network().unwrap(), SLOW)] {
            let t = app.tab_mut();
            (t.loc, t.loading, t.since, t.waiting) = (loc, true, None, false);
            t.entries.clear();
            assert_eq!(waiting_text(app.tab()), ("Načítání…", hint));
            assert_eq!(crate::paint::status_text(&app, app.cur), "");
        }
    }
}
