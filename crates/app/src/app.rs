//! Application state, navigation and input handling. Painting lives in paint.rs, Win32 plumbing in
//! win.rs, shell integration in shell.rs.
use crate::fsys::{self, Entry, SortKey};
use crate::geom::Rect;
use crate::gfx::Gfx;
use crate::groups::{self, GroupKey, Spot};
use crate::icons::Icons;
use crate::keys;
use crate::layout::{self, Col, Layout, LayoutIn};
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
}

impl Loc {
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Loc::Folder(p) => Some(p),
            _ => None,
        }
    }
    pub fn title(&self) -> String {
        match self {
            Loc::Folder(p) => fsys::display_name(p),
            Loc::Computer => "Tento počítač".into(),
            Loc::Recents => "Nedávné".into(),
            Loc::Tag(i) => crate::theme::TAGS[*i].1.into(),
            Loc::Search { text, .. } => format!("Hledání „{text}“"),
            Loc::Shell { name, .. } => name.clone(),
        }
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
}

impl View {
    /// Views laid out as a grid of tiles (icons, tiles).
    pub fn is_grid(self) -> bool {
        matches!(self, View::Icons | View::Tiles)
    }
    /// Views that show Group by headers.
    pub fn shows_groups(self) -> bool {
        matches!(self, View::Icons | View::List | View::Tiles)
    }
}

pub struct Tab {
    pub loc: Loc,
    pub entries: Vec<Entry>,
    pub icon_idx: Vec<i32>,
    pub sel: Selection,
    pub scroll: f32,
    pub hist: History<(Loc, Option<String>)>,
    pub view: View,
    pub sort: SortKey,
    pub asc: bool,
    pub error: Option<String>,
    pub loaded_at: Option<Instant>,
    /// Column view: folders to the left of the active column (each selects the next one).
    pub cols_left: Vec<crate::views::Pane>,
    /// Column view: contents of the folder selected in the active column.
    pub col_right: Option<crate::views::Pane>,
    /// Column view: horizontal scroll.
    pub col_scroll: f32,
    /// Search results in relevance order until a column header is clicked.
    pub by_rank: bool,
    /// A slow location (network, device) is still being listed.
    pub loading: bool,
    /// Group by; `groups` partitions `entries` in the icon and list views (see groups.rs).
    pub group: GroupKey,
    pub groups: Vec<groups::Group>,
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
}

/// A folder listing on its way. `id` 0: made before the window existed, never answered.
pub struct ListReq {
    pub id: u64,
    pub dir: PathBuf,
    pub hidden: bool,
}

/// What a place's list is kept under (Tab::loaded_dir): the folder, or a name for the lists fm
/// makes itself on a worker. None: always listed at once, or by its own module.
fn list_key(loc: &Loc) -> Option<PathBuf> {
    match loc {
        Loc::Folder(p) => Some(p.clone()),
        Loc::Recents => Some("::recents".into()),
        Loc::Tag(i) => Some(format!("::tag{i}").into()),
        _ => None,
    }
}

impl Tab {
    pub fn new(loc: Loc, view: View) -> Tab {
        Tab {
            loc,
            entries: Vec::new(),
            icon_idx: Vec::new(),
            sel: Selection::new(0),
            scroll: 0.0,
            hist: History::default(),
            view,
            sort: SortKey::Name,
            asc: true,
            error: None,
            loaded_at: None,
            cols_left: Vec::new(),
            col_right: None,
            col_scroll: 0.0,
            by_rank: true,
            loading: false,
            group: GroupKey::None,
            groups: Vec::new(),
            reveal_on_load: false,
            resort_pending: false,
            stale: false,
            loaded_dir: None,
            pending_select: None,
            rename_on_load: false,
            first_on_load: false,
            req: None,
            again: false,
            waiting: false,
            since: None,
            took: Duration::ZERO,
            pending_list: None,
            find: Default::default(),
        }
    }
    pub fn dir(&self) -> PathBuf {
        self.loc.folder().map(Path::to_path_buf).unwrap_or_default()
    }
    pub fn path_of(&self, i: usize) -> PathBuf {
        self.entries[i].path_in(&self.dir())
    }
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.sel
            .indices()
            .into_iter()
            .map(|i| self.path_of(i))
            .collect()
    }
    /// Sorts and groups the current entries again (folder sizes arrived, an item was renamed in
    /// place), keeping the selection, focus and anchor on the same items.
    pub fn resort(&mut self, folders_first: bool) {
        let dir = self.dir();
        let at = |t: &Tab, i: Option<usize>| i.and_then(|i| t.entries.get(i)).map(|e| e.path_in(&dir));
        let selected: Vec<PathBuf> = self.sel.indices().into_iter().map(|i| self.entries[i].path_in(&dir)).collect();
        let (focus, anchor) = (at(self, self.sel.focus), at(self, self.sel.anchor));
        // Recents and a relevance-ordered search keep their own order; only the groups move.
        let ranked = matches!(self.loc, Loc::Recents) || (matches!(self.loc, Loc::Search { .. }) && self.by_rank);
        if !ranked {
            fsys::sort(&mut self.entries, self.sort, self.asc, folders_first);
        }
        groups::apply(self, folders_first);
        let pos: std::collections::HashMap<PathBuf, usize> = self.entries.iter().enumerate().map(|(i, e)| (e.path_in(&dir), i)).collect();
        self.icon_idx = vec![i32::MIN; self.entries.len()];
        let mut sel = Selection::new(self.entries.len());
        sel.set_many(selected.iter().filter_map(|p| pos.get(p).copied()), &[]);
        sel.focus = focus.and_then(|p| pos.get(&p).copied());
        sel.anchor = anchor.and_then(|p| pos.get(&p).copied());
        self.sel = sel;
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
    View(usize),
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
    Row(usize),
    Empty,
    Crumb(usize),
    /// The chevron after crumb k: a menu of that folder's subfolders (Explorer's address bar).
    CrumbMenu(usize),
    IconSlider,
    /// The empty part of the path bar: a click edits the path as text.
    PathBar,
    /// Row k of the list under a text field (suggest.rs).
    Suggest(usize),
    /// Column view: (column index, row) outside the active column.
    ColRow(usize, usize),
    /// Column view: empty space in a column.
    ColEmpty(usize),
    /// Search scope bar: pill k (search::pills).
    Scope(usize),
    /// Batch rename sheet controls (see batch.rs codes).
    Batch(u8),
    /// Command palette: visible row k, or elsewhere on its card.
    Palette(usize),
    /// A group header (Group by): a click selects the group, as in Explorer.
    Group(usize),
    PaletteCard,
    /// The settings sheet (settings.rs codes).
    Settings(u16),
    /// The picker's bottom bar (pick.rs codes).
    Pick(u8),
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
    /// replacement carries along (by path or shell ID), never a row number.
    Pending {
        at: (f32, f32),
    },
    /// Dragging items out (SHDoDragDrop's modal loop): the rows must not move under a drop
    /// back into this window.
    Out,
    Slider,
    /// Pressed on tab `i`, `grab` from its left edge; `to`: the pointer, once it is a drag (then
    /// it is the current tab, which moves in the strip as it goes).
    Tab {
        i: usize,
        at: (f32, f32),
        grab: f32,
        to: Option<(f32, f32)>,
    },
}

/// The user's settings. One set for all windows ([`crate::prefs::change`]), except the icon size
/// and the window's place.
#[derive(Clone, PartialEq)]
pub struct Prefs {
    pub show_hidden: bool,
    pub folders_first: bool,
    /// File name extensions of ordinary files (shortcuts never show theirs).
    pub show_ext: bool,
    /// Ask before moving items to the Recycle Bin.
    pub ask_delete: bool,
    /// One click opens an item.
    pub single_click: bool,
    /// Folders other apps open become a tab of the window in front instead of a new window.
    pub open_in_tab: bool,
    /// The last search scope picked was the open folder, not the whole computer.
    pub search_here: bool,
    /// Where a window without a given place starts (target::start_loc).
    pub start: String,
    /// Sidebar rows the user hid (sidebar::OPTIONAL keys).
    pub side_hidden: Vec<String>,
    pub icon_size: f32,
    pub favorites: Vec<PathBuf>,
    /// Saved searches (Finder's smart folders): text and optional folder scope.
    pub saved: Vec<(String, Option<PathBuf>)>,
    pub style: crate::theme::Style,
    /// Normal (restored) window rect in workspace pixels, and whether it was maximized.
    pub window: Option<([i32; 4], bool)>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            show_hidden: false,
            folders_first: true,
            show_ext: true,
            ask_delete: false,
            single_click: false,
            open_in_tab: false,
            search_here: false,
            start: String::new(),
            side_hidden: Vec::new(),
            icon_size: 64.0,
            favorites: Vec::new(),
            saved: Vec::new(),
            style: Default::default(),
            window: None,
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
    pub sidebar_w: f32,
    /// Width of Windows' caption buttons at the top right (DIPs), kept free of toolbar items.
    pub caption_w: f32,
    /// Maximized: the window's top frame is off screen and the client area starts there.
    pub top_inset: f32,
    pub sidebar_on: bool,
    pub preview_on: bool,
    pub hover: Hit,
    /// Drop target under a drag: the rect, and whether it is the whole folder view.
    pub drop_hl: Option<(Rect, bool)>,
    /// Open "Rename N items" sheet.
    pub batch: Option<crate::batch::Batch>,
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
    pub status_note: Option<(String, Instant)>,
    pub last_click: Option<(Instant, usize)>,
    /// Set by `--render`: paint without a window.
    pub offscreen: bool,
    /// This window picks files for another app's Open dialog (pick.rs).
    pub pick: Option<crate::pick::Picker>,
    pub address: crate::address::State,
    pub suggest: Option<crate::suggest::List>,
    pub children: crate::suggest::Children,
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
            sidebar_w: DEFAULT_SIDEBAR,
            caption_w: 3.0 * layout::CAPTION_W,
            top_inset: 0.0,
            sidebar_on: true,
            preview_on: false,
            hover: Hit::None,
            drop_hl: None,
            batch: None,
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
            last_click: None,
            offscreen: false,
            pick: None,
            address: Default::default(),
            suggest: None,
            children: None,
        };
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
        let t = self.tab();
        self.lay = layout::compute(&LayoutIn {
            w: self.w,
            h: self.h,
            sidebar: self.sidebar_on.then_some(self.sidebar_w),
            caption_w: self.caption_w,
            top: self.top_inset,
            tabs: self.tabs.len() > 1,
            scope: crate::search::on(t) || crate::placebar::shown(self),
            header: matches!(t.view, View::List)
                || matches!(t.loc, Loc::Search { .. } | Loc::Recents),
            preview: (self.preview_on && self.w > 900.0).then_some(280.0),
            pick: self.pick.is_some(),
            glass: self.theme.glass.is_some(),
        });
        self.clamp_scroll();
        // A taller window may fit the whole sidebar again; Koš then goes back to the bottom.
        self.side_scroll = self.side_scroll.clamp(0.0, (crate::paint::sidebar_height(self) - self.lay.sidebar.h).max(0.0));
    }

    pub fn invalidate(&self) {
        if !self.offscreen {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    // ---- loading and navigation --------------------------------------------------------------

    fn mark_dir_loading(&mut self, p: &Path, select: Option<&str>) {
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
        fsys::recheck_names();
        crate::views::refresh_columns(self);
    }

    /// (Re)loads the current tab's location, keeping selection by name.
    pub fn reload(&mut self, select: Option<&str>) {
        // Every caller set the place first: the title and the shell's window list follow it,
        // also for searches and shell places, which return early below.
        crate::win::set_title(self);
        crate::win::sync_search_field(self);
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
        let show_hidden = self.prefs.show_hidden;
        let folders_first = self.prefs.folders_first;
        let file_types = crate::pick::filter_of(self);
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
                None if self.offscreen => Some(match self.tab().loc {
                    Loc::Recents => Ok(crate::shell::recent_items(200)),
                    Loc::Tag(i) => Ok(fsys::entries_of(crate::tags::items_with(i))),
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
                        Loc::Tag(i) => {
                            let tagged = crate::tags::items_with(i);
                            fsys::list_place(hwnd, id, wait, move || fsys::entries_of(tagged))
                        }
                        _ => fsys::list_dir_timed(&p, show_hidden, hwnd, id, wait, move || armed.wait()),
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
        // By path: names repeat in tag places and Recents (two README.md from two folders).
        let (keep, focus_path): (Vec<PathBuf>, Option<PathBuf>) = {
            let t = self.tab();
            let at = |i: usize| (i < t.entries.len()).then(|| t.path_of(i));
            (t.sel.indices().into_iter().filter_map(at).collect(), t.sel.focus.and_then(at))
        };
        let t = &mut self.tabs[self.cur];
        t.error = None;
        t.since = None;
        t.resort_pending = false;
        let res: std::io::Result<Vec<Entry>> = match &t.loc {
            Loc::Folder(_) | Loc::Recents | Loc::Tag(_) => listed.unwrap(),
            Loc::Computer => Ok(fsys::volumes()
                .into_iter()
                .map(|v| Entry {
                    name: v.label,
                    is_dir: true,
                    size: v.total,
                    modified: 0,
                    created: 0,
                    attrs: 0x10,
                    full: Some(v.root),
                    shell: None,
                    origin: None,
                    // A drive carries its capacity; 0 (network, no media) is unknown.
                    sized: false,
                    label: None,
                })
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
                if !matches!(t.loc, Loc::Computer) {
                    crate::search::known_sizes(&mut v, &t.dir());
                }
                if !matches!(t.loc, Loc::Recents) {
                    fsys::sort(&mut v, t.sort, t.asc, folders_first);
                }
                t.entries = v;
                crate::search::narrow(t);
                t.loaded_dir = list_key(&t.loc);
            }
            Err(e) => {
                t.entries.clear();
                t.loaded_dir = None;
                t.error = Some(describe_io(&e));
                why = Some(e);
            }
        }
        groups::apply(t, folders_first);
        t.icon_idx = vec![i32::MIN; t.entries.len()];
        t.sel = Selection::new(t.entries.len());
        if let Some(e) = why {
            crate::placebar::failed(self, &e);
        }
        let t = &mut self.tabs[self.cur];
        let dir = t.dir();
        let mut hits = Vec::new();
        if select.is_none() && !keep.is_empty() {
            let keep: std::collections::HashSet<PathBuf> = keep.into_iter().collect();
            hits = (0..t.entries.len()).filter(|&i| keep.contains(&t.entries[i].path_in(&dir))).collect();
            t.sel.set_many(hits.iter().copied(), &[]);
        }
        // `select`: a child to select by name (going up, history); otherwise the focus stays.
        let focus = match select {
            Some(name) => t.entries.iter().position(|e| e.name == name),
            None => focus_path.and_then(|p| t.entries.iter().position(|e| e.path_in(&dir) == p)).or(hits.last().copied()),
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
        if self.tab().view == View::Columns {
            crate::views::sync_columns(self);
        }
        if select.is_some() || std::mem::take(&mut self.tab_mut().reveal_on_load) {
            self.reveal_focus();
        }
        crate::win::watch_current(self);
        crate::search::request_sizes(self);
        crate::shell::listed(self);
        let t = self.tab_mut();
        t.took = if delivered { t.took + started.elapsed() } else { started.elapsed() };
        if delivered && again {
            crate::win::folder_changed(self);
        }
    }

    /// A saved search. The search field shows its text (reload syncs it). A scoped one offers
    /// its folder in the scope bar, and clearing the field goes to that folder; an unscoped one
    /// returns to where the user was (search::landed).
    pub fn open_search(&mut self, text: String, scope: Option<PathBuf>) {
        self.tab_mut().by_rank = true;
        self.go(Loc::Search { text, scope });
    }

    /// The tab moves to another place (whoever calls lists it).
    fn enter(&mut self, loc: Loc) {
        if let Loc::Folder(p) = &loc {
            // Asked for by the user: a drive that failed a while ago gets another try.
            fsys::retry(p);
        }
        let t = self.tab_mut();
        t.loc = loc;
        crate::search::landed(t);
        t.scroll = 0.0;
        t.pending_select = None;
        t.rename_on_load = false;
        t.first_on_load = false;
        t.since = None;
    }

    pub fn go(&mut self, loc: Loc) {
        self.go_select(loc, None);
    }

    pub fn go_select(&mut self, loc: Loc, select: Option<String>) {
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
        let from = (t.loc.clone(), t.focused_name());
        t.hist.push(from);
        self.enter(loc);
        crate::views::reset_columns(self);
        self.reload(select.as_deref());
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
        if let Some((loc, sel)) = t.hist.travel(back, n, (t.loc.clone(), t.focused_name())) {
            if crate::views::step_to(self, &loc) {
                return;
            }
            self.enter(loc);
            crate::views::reset_columns(self);
            self.reload(sel.as_deref());
            self.invalidate();
        }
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
            Loc::Search { scope: Some(s), .. } => {
                let s = s.clone();
                self.go(Loc::Folder(s));
            }
            Loc::Shell { id, name } => {
                let (loc, name) = (crate::shellns::up_of(id), name.clone());
                self.go_select(loc, Some(name));
            }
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
        let (view, group) = (self.tab().view, self.tab().group);
        let mut new = Tab::new(loc, view);
        new.find.from = from;
        new.group = group;
        if self.behind {
            // Listed when it is shown.
            new.stale = true;
            self.tabs.push(new);
            crate::session::touch();
            self.relayout();
            self.invalidate();
            return;
        }
        self.tabs.insert(self.cur + 1, new);
        self.cur += 1;
        self.reload(None);
        crate::tabs::reveal(self, self.cur);
        self.invalidate();
    }

    pub fn close_tab(&mut self, i: usize) {
        if self.tabs.len() <= 1 {
            crate::win::close(self);
            return;
        }
        crate::tabs::closing(self, i);
        self.tabs.remove(i);
        if self.cur >= self.tabs.len() || self.cur > i {
            self.cur = self.cur.saturating_sub(1).min(self.tabs.len() - 1);
        }
        self.after_tab_switch();
    }

    pub fn switch_tab(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.cur {
            self.cur = i;
            self.after_tab_switch();
        }
    }

    /// Grouped by tags in a view that shows the groups (tags may have changed meanwhile).
    pub fn groups_by_tags(&self) -> bool {
        self.tab().group == GroupKey::Tags && self.tab().view.shows_groups()
    }

    pub fn after_tab_switch(&mut self) {
        // Stale: tags changed or a shell listing landed while hidden. A search asks the index
        // again (live updates reach only the shown tab); a walk went on and only shows its finds.
        // A tag place has no watcher (renames, deletes and moves of tagged items), so it lists
        // again too, as does a tab grouped by tags. A folder is watched only while its tab is
        // shown: it lists again as well, behind the rows it had (selection and scroll stay).
        let t = self.tab();
        if crate::search::keeps(t) && !t.stale {
            crate::search::show_walk(self);
            self.flush_deferred();
        } else if t.stale || matches!(t.loc, Loc::Folder(_) | Loc::Search { .. } | Loc::Tag(_)) || self.groups_by_tags() {
            // A tab that was closed or left while it was listed knows its item by name.
            let sel = self.tab_mut().pending_select.take();
            self.reload(sel.as_deref());
            crate::views::refresh_columns(self);
        } else {
            crate::search::request_sizes(self);
            self.flush_deferred();
        }
        crate::win::sync_search_field(self);
        self.relayout();
        crate::tabs::reveal(self, self.cur);
        crate::win::watch_current(self);
        crate::win::set_title(self);
        self.invalidate();
    }

    pub fn set_view(&mut self, v: View) {
        crate::win::end_rename(self);
        let shows_groups = |t: &Tab| t.group != GroupKey::None && t.view.shows_groups();
        let before = shows_groups(self.tab());
        self.tab_mut().view = v;
        self.tab_mut().scroll = 0.0;
        crate::views::reset_columns(self);
        if before != shows_groups(self.tab()) {
            // Columns and gallery show the plain sort order, icons and list the grouped one.
            self.reload_and_reveal();
        }
        self.relayout();
        crate::views::sync_columns(self);
        self.reveal_focus();
        self.invalidate();
    }

    pub fn set_sort(&mut self, key: SortKey) {
        crate::win::end_rename(self);
        let t = self.tab_mut();
        if t.sort == key {
            t.asc = !t.asc;
        } else {
            t.sort = key;
            t.asc = !matches!(key, SortKey::Modified | SortKey::Created | SortKey::Size);
        }
        if matches!(self.tab().loc, Loc::Search { .. }) {
            if std::mem::replace(&mut self.tab_mut().by_rank, false) {
                // First click leaves relevance order for this column, ascending.
                let t = self.tab_mut();
                t.asc = !matches!(key, SortKey::Modified | SortKey::Created | SortKey::Size);
            }
            if key == SortKey::Created {
                // Creation dates are not in the index; the query fetches them.
                crate::search::run(self);
            } else {
                crate::search::resort(self);
            }
        } else {
            self.reload(None);
            crate::views::refresh_columns(self);
        }
        self.invalidate();
    }

    pub fn set_group(&mut self, key: GroupKey) {
        crate::win::end_rename(self);
        if self.tab().group == key {
            return;
        }
        self.tab_mut().group = key;
        if !self.tab().view.shows_groups() {
            // Columns and gallery show no groups; the key applies when the view comes back.
            if key != GroupKey::None {
                self.note("Skupiny se zobrazují v ikonách a v seznamu");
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

    pub fn note(&mut self, s: &str) {
        self.status_note = Some((s.to_string(), Instant::now()));
        crate::win::arm_note_timer(self);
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
            groups::Geo { groups, n, cols: 1, item_h: layout::ROW_H, header_h: layout::GROUP_LIST_H }
        }
    }

    /// Screen y of content y 0 (the first header or item).
    fn content_y0(&self) -> f32 {
        let pad = if self.tab().view.is_grid() { 8.0 } else { 4.0 };
        self.lay.body.y + pad - self.tab().scroll
    }

    pub fn group_header_rect(&self, g: usize) -> Rect {
        let geo = self.geo();
        let b = self.lay.body;
        Rect::new(b.x, self.content_y0() + geo.top(g), b.w, geo.header_h)
    }

    /// The header pinned to the top of the view while its group scrolls under it.
    pub fn pinned_header(&self) -> Option<(usize, Rect)> {
        let geo = self.geo();
        let y0 = self.content_y0();
        let b = self.lay.body;
        geo.pinned(b.y - y0).map(|(g, y)| (g, Rect::new(b.x, y0 + y, b.w, geo.header_h)))
    }

    pub fn group_header_at(&self, x: f32, y: f32) -> Option<usize> {
        if self.shown_groups().is_empty() || !self.lay.body.contains(x, y) {
            return None;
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
    pub fn visible_items(&self) -> std::ops::Range<usize> {
        let b = self.lay.body;
        let n = self.tab().entries.len();
        // Rows only move down with the index, so both ends are binary searches.
        let first_true = |pred: &dyn Fn(usize) -> bool| {
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if pred(mid) { hi = mid } else { lo = mid + 1 }
            }
            lo
        };
        let lo = first_true(&|i| self.item_rect(i).b() > b.y);
        let hi = first_true(&|i| self.item_rect(i).y >= b.b());
        lo..hi.max(lo)
    }

    /// Row rectangle in list view, or in the active column of column view.
    pub fn row_rect(&self, i: usize) -> Rect {
        let b = self.lay.body;
        if self.tab().view == View::Columns {
            let y = b.y + 4.0 + i as f32 * layout::ROW_H - self.tab().scroll;
            let x = crate::views::col_x(self, self.tab().cols_left.len());
            return Rect::new(x, y, layout::COL_W, layout::ROW_H);
        }
        Rect::new(b.x, self.content_y0() + self.geo().pos(i).0, b.w, layout::ROW_H)
    }

    pub fn grid(&self) -> layout::Grid {
        if self.tab().view == View::Tiles {
            layout::tile_grid(&self.lay.body)
        } else {
            layout::grid(&self.lay.body, self.prefs.icon_size)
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
            View::List => self.geo().height() + 8.0,
            View::Columns => n as f32 * layout::ROW_H + 8.0,
        }
    }

    /// Visible extent along the scroll axis (gallery scrolls its strip horizontally).
    fn viewport(&self) -> f32 {
        match self.tab().view {
            View::Gallery => crate::views::gallery_parts(self).1.w,
            _ => self.lay.body.h,
        }
    }

    pub fn clamp_scroll(&mut self) {
        let max = (self.content_height() - self.viewport()).max(0.0);
        let t = self.tab_mut();
        t.scroll = t.scroll.clamp(0.0, max);
    }

    pub fn item_rect(&self, i: usize) -> Rect {
        match self.tab().view {
            View::Icons | View::Tiles => self.tile_rect(i),
            View::Gallery => crate::views::strip_tile(self, i),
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
        let r = self.item_rect(f);
        if self.tab().view == View::Gallery {
            let s = crate::views::gallery_parts(self).1;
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
            View::Gallery => (0..t.entries.len()).find(|&i| crate::views::strip_tile(self, i).contains(x, y)),
            View::Columns => {
                let cx = crate::views::col_x(self, t.cols_left.len());
                if x < cx || x >= cx + layout::COL_W {
                    return None;
                }
                let ry = y - self.lay.body.y - 4.0 + t.scroll;
                let i = (ry / layout::ROW_H).floor();
                (i >= 0.0 && (i as usize) < t.entries.len()).then_some(i as usize)
            }
            View::List => match self.geo().at(y - self.content_y0(), 0) {
                Spot::Item(i) => Some(i),
                _ => None,
            },
        }
    }

    pub fn items_in(&self, band: &Rect) -> Vec<usize> {
        (0..self.tab().entries.len()).filter(|&i| self.item_rect(i).inset(layout::INSET, 2.0).intersects(band)).collect()
    }

    pub fn page_rows(&self) -> isize {
        match self.tab().view {
            View::Icons | View::Tiles => {
                let g = self.grid();
                ((self.lay.body.h / g.tile_h) as isize).max(1) * g.cols as isize
            }
            View::Gallery => 5,
            _ => ((self.lay.body.h / layout::ROW_H) as isize - 1).max(1),
        }
    }
}

pub fn dir_listed(app: &mut App, l: LPARAM) {
    let listed = unsafe { Box::from_raw(l.0 as *mut fsys::DirListed) };
    finish_dir_list(app, *listed);
}

/// A late listing arrived. Only the tab that still waits for that very request takes it; a hidden
/// one lists again when it is shown.
pub fn finish_dir_list(app: &mut App, listed: fsys::DirListed) {
    let cur = app.cur;
    let mut mine = false;
    for (k, t) in app.tabs.iter_mut().enumerate() {
        let its = t.req.as_ref().is_some_and(|r| r.id == listed.id && r.dir == listed.path || r.id == listed.id && listed.id != 0);
        if its {
            t.req = None;
        }
        if k == cur {
            mine = its;
        } else if its || t.loc.folder() == Some(listed.path.as_path()) {
            t.stale = true;
        }
    }
    if !mine {
        crate::views::pane_listed(app, listed);
        return;
    }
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
    if std::mem::take(&mut app.tab_mut().rename_on_load) && !app.offscreen && !app.hwnd.is_invalid() {
        crate::win::begin_rename(app);
    }
    app.invalidate();
}

/// A drive or share that kept readers waiting answered, or failed after all: the tabs and columns
/// that waited behind it list now, or say that it does not respond.
pub fn roots_answered(app: &mut App) {
    let cur = app.cur;
    for k in 0..app.tabs.len() {
        let t = &mut app.tabs[k];
        let Some(p) = t.loc.folder() else { continue };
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
    crate::views::panes_answered(app);
    app.invalidate();
}

/// What an empty view says while its listing runs: a disk that spins up or a server that does not
/// answer is named once it takes long. (title, hint)
pub fn waiting_text(t: &Tab) -> (&'static str, &'static str) {
    let Some(p) = t.loc.folder() else { return ("Načítání…", "Síťová místa a zařízení mohou chvíli trvat.") };
    let waited = t.since.map_or(Duration::ZERO, |s| s.elapsed()).max(if t.waiting { fsys::stuck_for(p) } else { Duration::ZERO });
    waiting_for(waited, fsys::is_remote(p))
}

pub fn waiting_for(waited: Duration, remote: bool) -> (&'static str, &'static str) {
    match (waited.as_secs(), remote) {
        (0..3, _) => ("Načítání…", "Síťová místa a zařízení mohou chvíli trvat."),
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
        Some(21) => "Zařízení není připravené.".into(),
        Some(53) | Some(67) => "Síťové umístění není dostupné.".into(),
        Some(crate::placebar::LOCKED) => "Jednotku zamkl nástroj BitLocker.".into(),
        Some(86) | Some(1326) | Some(1327) | Some(1331) => "Server vyžaduje jméno a heslo.".into(),
        Some(1460) => "Jednotka neodpovídá. Odpojte ji a zkuste ji připojit znovu.".into(),
        Some(code) => format!("Složku nelze otevřít: {}.", crate::shell::ops::reason(windows::core::HRESULT::from_win32(code as u32))),
        None => format!("Složku nelze otevřít ({e})."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_entry(name: &str) -> Entry {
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
    }
}
