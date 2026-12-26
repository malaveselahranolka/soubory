//! Column view (Miller columns with a preview column), gallery view, and the preview card shared
//! by the preview column, the gallery and the inspector pane.
use crate::app::{App, Focus, Hit, Loc, View};
use crate::fsys::{self, Entry, SortKey};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::groups::GroupKey;
use crate::layout::{COL_W, INSET, row_h};
use crate::sel::Selection;
use crate::theme::{Color, Theme};
use crate::viewstore::Look;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Pane {
    pub dir: PathBuf,
    /// Set for the column of a place that is no folder (Domů, a tag): its rows lie anywhere and
    /// `dir` is empty. Nothing here can list it, so while `due` it waits to be the active one.
    pub place: Option<Loc>,
    /// What the place is sorted by, where no folder can be: it has that again on the way back.
    order: Option<(SortKey, bool)>,
    /// How it was left, where it does not open like that by itself: a picker remembers nothing.
    kept: Option<Kept>,
    pub entries: Vec<Entry>,
    pub sel: Selection,
    pub scroll: f32,
    pub icon_idx: Vec<i32>,
    /// Since when it has nothing to show yet; None once it was listed (or could not be).
    pub since: Option<Instant>,
    pub error: Option<String>,
    /// The listing under way for it (fsys::next_request), 0 for none.
    pub req: u64,
    /// Its drive is stuck with another reader (Tab::waiting).
    pub waiting: bool,
    /// To be listed by the next TIMER_PANE: a new column, or its folder changed.
    pub due: bool,
    /// A link that is only selected: one to a server is not listed until the user goes there.
    link: bool,
    /// How long its last listing took.
    pub took: Duration,
    /// Selected once it is listed: the next column's folder, in a chain built anew.
    want: Option<String>,
}

impl Pane {
    pub fn new(dir: PathBuf) -> Pane {
        Pane { dir: crate::fsys::named(&dir), place: None, order: None, kept: None, entries: Vec::new(), sel: Selection::new(0), scroll: 0.0, icon_idx: Vec::new(), since: Some(Instant::now()), error: None, req: 0, waiting: false, due: true, link: false, took: Duration::ZERO, want: None }
    }

    pub fn loc(&self) -> Loc {
        self.place.clone().unwrap_or_else(|| Loc::Folder(self.dir.clone()))
    }

    /// The listing came: selection by name and scroll stay.
    fn take(&mut self, app: &App, listed: std::io::Result<Vec<Entry>>) {
        let selected = self.sel.first().and_then(|i| self.entries.get(i)).map(|e| e.name.clone());
        let want = self.want.take();
        (self.since, self.waiting, self.error) = (None, false, None);
        self.entries = match listed {
            Ok(mut v) => {
                if let Some(f) = crate::pick::filter_of(app) {
                    v.retain(|e| crate::pick::shows(&f, e));
                }
                crate::search::known_sizes(&mut v, &self.dir);
                let t = app.tab();
                let by = crate::viewstore::own_order(&self.dir).unwrap_or_else(|| for_folders(t.shared.unwrap_or((t.sort, t.asc))));
                let first = app.prefs.folders_first && !crate::viewstore::newest_first(&Loc::Folder(self.dir.clone()), by, false);
                crate::listsort::sort_in(&mut v, &self.dir, by.0, by.1, first);
                v
            }
            Err(e) => {
                self.error = Some(crate::app::describe_io(&e));
                Vec::new()
            }
        };
        let n = self.entries.len();
        self.sel = Selection::new(n);
        if let Some(i) = selected.or(want.clone()).and_then(|s| self.entries.iter().position(|e| e.name == s)) {
            self.sel.select_only(i);
            if want.is_some() {
                // A row further down is brought to the middle.
                let y = i as f32 * row_h();
                self.scroll = if y + row_h() > app.lay.body.h { y - app.lay.body.h / 2.0 } else { 0.0 };
            }
        }
        self.icon_idx = vec![i32::MIN; n];
        self.scroll = self.scroll.clamp(0.0, (column_height(n) - app.lay.body.h).max(0.0));
    }
}

/// Groups, their direction, the list's columns and the size of icons: each column has its own, unlike the
/// order.
type Kept = (GroupKey, Option<bool>, crate::columns::Set, f32);

fn kept(l: Look) -> Kept {
    (l.group, l.group_asc, l.cols, l.icon)
}

/// By name instead of what only a place is sorted by.
const PLAIN: (SortKey, bool) = (SortKey::Name, true);

/// The order the columns share, for those of folders.
fn for_folders(by: (SortKey, bool)) -> (SortKey, bool) {
    if crate::columns::only_in_places(by.0) { PLAIN } else { by }
}

/// Lists the columns that are due (new, or changed on disk).
pub const TIMER_PANE: usize = 0xB2;
/// Arrow keys held down pass folders faster than anybody reads them: those are not listed.
const SKIM: Duration = Duration::from_millis(100);
/// A changed column is listed this long after the first change (longer when it lists slowly).
const PANE_QUIET: Duration = Duration::from_millis(300);

fn panes_mut(t: &mut crate::app::Tab) -> impl Iterator<Item = &mut Pane> {
    t.cols_left.iter_mut().chain(t.col_right.as_mut())
}

/// What the tab shows: its place, and in Columns the one a folder was opened from.
pub fn places(t: &crate::app::Tab) -> impl Iterator<Item = &Loc> {
    std::iter::once(&t.loc).chain(t.cols_left.iter().filter_map(|p| p.place.as_ref()))
}

/// The folders to the left of the active column, for a chain built anew.
pub fn left_dirs(t: &crate::app::Tab) -> Vec<PathBuf> {
    t.cols_left.iter().filter(|p| p.place.is_none()).map(|p| p.dir.clone()).collect()
}

/// The columns go on where their folders are now (follow.rs), each with its mark on the next one's new
/// name. Those that do not lead to the open folder any more are built anew.
pub fn follow(t: &mut crate::app::Tab, ways: &crate::follow::Ways, mut any: bool) -> bool {
    for p in panes_mut(t) {
        ways.rows(&p.dir, &p.sel, &mut p.entries);
        ways.merged(&p.dir, &mut p.entries);
        if let Some(n) = p.want.as_ref().and_then(|n| ways.item(&p.dir, n.as_ref())) {
            p.want = Some(n.to_string_lossy().into_owned());
        }
        if let Some(l) = &mut p.place {
            any |= ways.loc(l);
        } else if let Some(d) = ways.path(&p.dir) {
            // What was asked for at the old path has no answer.
            (p.dir, p.req, p.waiting, p.due, any) = (d, 0, false, true, true);
        }
    }
    if any {
        let left = left_dirs(t);
        let mut chain = left.clone();
        crate::follow::lead(&mut chain, &t.loc);
        if chain != left {
            (t.cols_left, t.chain) = (Vec::new(), chain);
        }
        let folder = t.loc.folder();
        t.col_right.take_if(|p| folder.is_some() && crate::fsys::parent(&p.dir).as_deref() != folder);
    }
    any
}

/// Folders of the columns beside the active one, for the watch.
pub fn pane_dirs(t: &crate::app::Tab) -> Vec<PathBuf> {
    t.cols_left.iter().chain(t.col_right.as_ref()).filter(|p| p.place.is_none() && !(p.due && p.since.is_some()) && !p.link).map(|p| p.dir.clone()).collect()
}

fn arm_panes(app: &App, after: Duration) {
    if !app.offscreen && !app.hwnd.is_invalid() {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(app.hwnd), TIMER_PANE, after.as_millis() as u32, None);
        }
    }
}

/// Starts the listing of every column that is due (TIMER_PANE).
pub fn load_panes(app: &mut App) {
    if app.offscreen || app.hwnd.is_invalid() {
        let hidden = app.prefs.show_hidden;
        let (left, right) = (std::mem::take(&mut app.tab_mut().cols_left), app.tab_mut().col_right.take());
        let list = |mut p: Pane| {
            if p.place.is_none() && std::mem::take(&mut p.due) {
                p.take(app, if p.link { fsys::list_guarded(&p.dir, hidden, false) } else { fsys::list_shown(&p.dir, hidden) });
            }
            p
        };
        let (left, right) = (left.into_iter().map(&list).collect(), right.map(&list));
        let t = app.tab_mut();
        (t.cols_left, t.col_right) = (left, right);
        return;
    }
    let due: Vec<(PathBuf, bool)> = panes_mut(app.tab_mut()).filter_map(|p| (p.place.is_none() && p.req == 0 && std::mem::take(&mut p.due)).then(|| (p.dir.clone(), p.link))).collect();
    if due.is_empty() {
        return;
    }
    // As in App::reload: watched first, listed after.
    crate::win::watch_current(app);
    let (hidden, hwnd) = (app.prefs.show_hidden, app.hwnd);
    for (dir, link) in due {
        let id = fsys::next_request();
        let armed = crate::win::armed_for(hwnd, &dir);
        let out = fsys::list_dir_timed(&dir, hidden, hwnd.0 as usize, id, false, !link, move || armed.wait());
        let Some(p) = panes_mut(app.tab_mut()).find(|p| p.dir == dir) else { continue };
        match out {
            fsys::ListOutcome::Late => p.req = id,
            fsys::ListOutcome::Waiting => p.waiting = true,
            fsys::ListOutcome::Ready(res) => finish_pane(app, &dir, res),
        }
    }
    crate::win::arm_waiting(app);
}

fn finish_pane(app: &mut App, dir: &Path, res: std::io::Result<Vec<Entry>>) {
    let t = app.tab_mut();
    let right = t.col_right.as_ref().is_some_and(|p| p.dir == dir);
    let slot = if right { t.col_right.take() } else { t.cols_left.iter().position(|p| p.dir == dir).map(|k| std::mem::replace(&mut t.cols_left[k], Pane::new(dir.to_path_buf()))) };
    let Some(mut p) = slot else { return };
    p.take(app, res);
    if p.link && p.error.is_none() {
        // No server: a folder like any other. Read once more, now that it is watched.
        (p.link, p.due) = (false, true);
        arm_panes(app, Duration::ZERO);
    }
    let t = app.tab_mut();
    if right {
        t.col_right = Some(p);
    } else if let Some(k) = t.cols_left.iter().position(|p| p.dir == dir) {
        t.cols_left[k] = p;
    }
}

/// A listing no tab asked for: a column's.
pub fn pane_listed(app: &mut App, listed: fsys::DirListed) {
    let shown: Vec<usize> = crate::panes::shown(app).collect();
    for (k, t) in app.tabs.iter_mut().enumerate() {
        let Some(p) = panes_mut(t).find(|p| p.req != 0 && p.req == listed.id) else { continue };
        p.req = 0;
        p.took = listed.took;
        if !shown.contains(&k) {
            // Listed again when its tab is shown (refresh_columns).
            p.due = true;
            return;
        }
        let (dir, due, took) = (p.dir.clone(), p.due, p.took);
        crate::panes::with_pane(app, k, |app| finish_pane(app, &dir, listed.result));
        if due {
            // It changed while it was being read.
            arm_panes(app, PANE_QUIET.max(took * 4));
        }
        app.invalidate();
        return;
    }
}

/// A column's folder changed on disk (win/watch.rs).
pub fn pane_changed(app: &mut App, dir: &Path) {
    let Some(p) = panes_mut(app.tab_mut()).find(|p| p.dir == dir) else { return };
    let (first, after) = (!p.due, PANE_QUIET.max(p.took * 4));
    p.due = true;
    // Not set again by the changes that follow: a stream of them must not hold it off.
    if first && p.req == 0 {
        arm_panes(app, after);
    }
}

/// Every column is listed again: F5, the tab was hidden, hidden files or file types changed.
pub fn refresh_columns(app: &mut App) {
    panes_mut(app.tab_mut()).for_each(|p| p.due = true);
    load_panes(app);
}

/// The tab goes to another window, which gets no answer to what this one asked.
pub fn forget_requests(t: &mut crate::app::Tab) {
    t.changed = None;
    panes_mut(t).for_each(|p| (p.req, p.waiting, p.due) = (0, false, true));
}

/// A drive that kept readers waiting answered (app::roots_answered).
pub fn panes_answered(app: &mut App) {
    let silent = crate::app::describe_io(&std::io::Error::from_raw_os_error(1460));
    for p in panes_mut(app.tab_mut()) {
        if p.waiting && fsys::dead(&p.dir) {
            (p.waiting, p.since, p.error) = (false, None, Some(silent.clone()));
        } else if !fsys::hung(&p.dir) && (p.waiting || p.error.as_ref() == Some(&silent)) {
            p.due = true;
        }
    }
    load_panes(app);
}

/// The room the preview beside the active column takes at least. With two panes it is content with
/// less, and where not even that is left there is none instead of a cut strip of it.
fn preview_min(app: &App) -> f32 {
    const PANES: f32 = 200.0;
    match app.lay.body.w - COL_W {
        _ if !crate::panes::both(app) => 300.0,
        w if w < PANES => 0.0,
        _ => PANES,
    }
}

// ---- column geometry ------------------------------------------------------------------------------------

pub fn col_x(app: &App, k: usize) -> f32 {
    app.lay.body.x + k as f32 * COL_W - app.tab().col_scroll
}

fn active_index(app: &App) -> usize {
    app.tab().cols_left.len()
}

/// A column's content: its rows and a free one at the end.
pub fn column_height(n: usize) -> f32 {
    (n + 1) as f32 * row_h() + 8.0
}

/// All columns side by side, with the one right of the active column (or the preview there).
pub fn columns_width(app: &App) -> f32 {
    let right = if app.tab().col_right.is_some() { COL_W } else { preview_min(app) };
    (active_index(app) + 1) as f32 * COL_W + right
}

/// Keeps the active column and whatever is right of it on screen.
pub fn reveal_columns(app: &mut App) {
    let b = app.lay.body;
    let k = active_index(app);
    let right_w = if app.tab().col_right.is_some() { COL_W } else { preview_w(app) };
    let need_r = col_x(app, k) + COL_W + right_w;
    let t = app.tab_mut();
    if need_r > b.r() {
        t.col_scroll += need_r - b.r();
    }
    let x = b.x + k as f32 * COL_W - t.col_scroll;
    if x < b.x {
        t.col_scroll -= b.x - x;
    }
    t.col_scroll = t.col_scroll.max(0.0);
}

fn preview_w(app: &App) -> f32 {
    let b = app.lay.body;
    let used = col_x(app, active_index(app)) + COL_W - b.x;
    (b.w - used).max(preview_min(app))
}

/// After the selection in the active column changed: show the selected folder's contents (or the
/// file preview) in the next column.
pub fn sync_columns(app: &mut App) {
    if app.tab().view != View::Columns {
        return;
    }
    let t = app.tab_mut();
    let chain = std::mem::take(&mut t.chain);
    if t.cols_left.is_empty() && chain.last().is_some_and(|l| t.loc.folder().and_then(crate::fsys::parent).as_ref() == Some(l)) {
        let next = chain.iter().skip(1).cloned().chain([t.dir()]);
        t.cols_left = chain.iter().zip(next).map(|(d, n)| Pane { want: n.file_name().map(|n| n.to_string_lossy().into_owned()), ..Pane::new(d.clone()) }).collect();
        load_panes(app);
    }
    let t = app.tab();
    let idx = t.sel.indices();
    let row = (idx.len() == 1).then(|| idx[0]).filter(|&i| t.entries[i].is_dir);
    let want = row.map(|i| t.path_of(i)).filter(|p| p.is_absolute());
    let link = row.is_some_and(|i| crate::links::is(&t.entries[i]));
    let have = t.col_right.as_ref().map(|p| p.dir.clone());
    if want != have {
        thread_local!(static LAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) });
        let quick = LAST.replace(Some(Instant::now())).is_some_and(|t| t.elapsed() < SKIM);
        app.tab_mut().col_right = want.map(|d| Pane { link, ..Pane::new(d) });
        if quick && !app.offscreen {
            arm_panes(app, SKIM);
        } else {
            load_panes(app);
        }
        crate::win::watch_current(app);
    }
    reveal_columns(app);
}

pub fn reset_columns(app: &mut App) {
    let t = app.tab_mut();
    t.cols_left.clear();
    t.col_right = None;
    t.col_scroll = 0.0;
}

fn take_active(app: &mut App) -> Pane {
    // A big folder still being sorted (listsort::away) comes back to an active column only.
    let sorting = app.tab().loading && app.tab().req.is_none() && !app.tab().waiting;
    if sorting {
        arm_panes(app, PANE_QUIET);
    }
    let t = app.tab_mut();
    let place = Some(t.loc.clone()).filter(|l| l.folder().is_none());
    // The answer for a place goes to a tab that is there: asked for again on the way back.
    let asked = place.is_some() && (t.req.take().is_some_and(|r| r.id != 0) | std::mem::take(&mut t.stale));
    Pane {
        kept: Some(kept(Look::of(t))).filter(|k| *k != kept(crate::viewstore::look(&t.loc))),
        dir: t.dir(),
        order: Some((t.sort, t.asc)).filter(|by| place.is_some() && crate::columns::only_in_places(by.0)),
        place,
        entries: std::mem::take(&mut t.entries),
        sel: std::mem::take(&mut t.sel),
        scroll: t.scroll,
        icon_idx: std::mem::take(&mut t.icon_idx),
        since: t.since.take().filter(|_| t.loaded_dir.is_none()),
        error: t.error.take(),
        // A reply still on its way finds the column by its number.
        req: t.req.take().map_or(0, |r| r.id),
        waiting: std::mem::take(&mut t.waiting),
        due: std::mem::take(&mut t.again) || sorting || asked,
        link: false,
        took: t.took,
        want: None,
    }
}

fn set_active(app: &mut App, p: Pane) {
    let hidden = app.prefs.show_hidden;
    let loc = p.loc();
    let t = app.tab_mut();
    t.loading = p.since.is_some();
    t.since = p.since;
    t.loaded_dir = (p.since.is_none() && p.error.is_none()).then(|| crate::app::list_key(&loc)).flatten();
    t.error = p.error;
    t.req = (p.req != 0).then(|| crate::app::ListReq { id: p.req, dir: p.dir.clone(), hidden });
    t.waiting = p.waiting;
    t.again = p.due && p.req != 0;
    t.took = p.took;
    t.pending_select = None;
    t.back = None;
    (t.pending_list, t.pending_order) = (None, None);
    let others = match (t.shared.take().unwrap_or((t.sort, t.asc)), p.order) {
        (PLAIN, Some(by)) => by,
        (by, _) if p.place.is_none() => for_folders(by),
        (by, _) => by,
    };
    let own = crate::viewstore::own_order(&p.dir);
    t.shared = own.map(|_| others);
    (t.sort, t.asc) = own.unwrap_or(others);
    (t.group, t.group_asc, t.cols, t.icon) = p.kept.unwrap_or_else(|| kept(crate::viewstore::look(&loc)));
    if loc.gives_groups() {
        t.group = GroupKey::Given;
    }
    t.loc = loc;
    t.entries = p.entries;
    t.groups.clear();
    t.sel = p.sel;
    t.scroll = p.scroll;
    t.icon_idx = p.icon_idx;
    crate::win::set_title(app);
    if p.place.is_some() {
        // The bar and the search text it has above it.
        crate::win::sync_search_field(app);
        app.relayout();
    }
    crate::win::watch_current(app);
    crate::search::request_sizes(app);
    if p.place.is_some() {
        crate::search::returned(app, p.due);
    } else if p.due && p.req == 0 {
        // Not asked for yet (keys faster than SKIM), or changed a moment ago.
        app.reload(None);
    }
}

/// Going to another column is a step in the tab's history, as going to a folder is. Columns
/// passed in quick succession count as one step.
fn remember(app: &mut App) {
    thread_local!(static LAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) });
    if !LAST.replace(Some(Instant::now())).is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
        let t = app.tab_mut();
        let from = crate::app::Step::of(t);
        t.hist.push(from);
    }
}

/// Back, Forward, up, or opening a folder that is one of the columns: that column becomes the
/// active one and the others stay.
pub fn step_to(app: &mut App, loc: &Loc) -> bool {
    let (Some(p), View::Columns) = (loc.folder(), app.tab().view) else { return false };
    if let Some(k) = app.tab().cols_left.iter().position(|c| c.dir == p) {
        activate_left(app, k);
    } else if app.tab().col_right.as_ref().is_some_and(|c| c.dir == p) {
        to_right(app);
    } else {
        return false;
    }
    sync_columns(app);
    app.invalidate();
    true
}

/// Right arrow / click into the next column.
pub fn column_right(app: &mut App, select_first: bool) -> bool {
    let Some(right) = &app.tab().col_right else { return false };
    let loading = right.since.is_some();
    if right.entries.is_empty() && select_first && !loading {
        return false;
    }
    remember(app);
    app.tab_mut().first_on_load = select_first && loading;
    to_right(app);
    if select_first && !app.tab().entries.is_empty() {
        app.tab_mut().sel.select_only(0);
    }
    sync_columns(app);
    true
}

fn to_right(app: &mut App) {
    let Some(mut right) = app.tab_mut().col_right.take() else { return };
    if std::mem::take(&mut right.link) {
        // Now the user goes there.
        (right.due, right.req, right.error) = (true, 0, None);
        right.since.get_or_insert_with(Instant::now);
    }
    let active = take_active(app);
    app.tab_mut().cols_left.push(active);
    set_active(app, right);
}

/// Left arrow: back to the parent column, keeping its selection.
pub fn column_left(app: &mut App) -> bool {
    if app.tab().cols_left.is_empty() {
        return false;
    }
    remember(app);
    to_left(app);
    true
}

fn to_left(app: &mut App) {
    let Some(parent) = app.tab_mut().cols_left.pop() else { return };
    let active = take_active(app);
    app.tab_mut().col_right = Some(active);
    set_active(app, parent);
    reveal_columns(app);
}

/// Makes left column `k` active (a click there).
fn activate_left(app: &mut App, k: usize) {
    while app.tab().cols_left.len() > k {
        to_left(app);
    }
}

pub fn columns_hit(app: &App, x: f32, y: f32) -> Hit {
    let t = app.tab();
    let k_active = t.cols_left.len();
    let k = ((x - app.lay.body.x + t.col_scroll) / COL_W).floor();
    if k < 0.0 {
        return Hit::Empty;
    }
    let k = k as usize;
    let row = |scroll: f32, n: usize| {
        let i = ((y - app.lay.body.y - 4.0 + scroll) / row_h()).floor();
        (i >= 0.0 && (i as usize) < n).then_some(i as usize)
    };
    if k < k_active {
        let p = &t.cols_left[k];
        return row(p.scroll, p.entries.len()).map(|r| Hit::ColRow(k, r)).unwrap_or(Hit::ColEmpty(k));
    }
    if k == k_active {
        return app.item_at(x, y).map(Hit::Row).unwrap_or(Hit::Empty);
    }
    if k == k_active + 1 {
        if let Some(p) = &t.col_right {
            return row(p.scroll, p.entries.len()).map(|r| Hit::ColRow(k, r)).unwrap_or(Hit::ColEmpty(k));
        }
    }
    Hit::Empty
}

/// The pane shown in column `k` other than the active one (left columns, or the right one).
pub fn pane(app: &App, k: usize) -> Option<&Pane> {
    let t = app.tab();
    if k < t.cols_left.len() {
        t.cols_left.get(k)
    } else if k == t.cols_left.len() + 1 {
        t.col_right.as_ref()
    } else {
        None
    }
}

pub fn col_rect(app: &App, k: usize) -> Rect {
    let b = app.lay.body;
    Rect::new(col_x(app, k), b.y, COL_W, b.h)
}

pub fn col_row_rect(app: &App, k: usize, r: usize) -> Rect {
    let scroll = pane(app, k).map(|p| p.scroll).unwrap_or(0.0);
    Rect::new(col_x(app, k), app.lay.body.y + 4.0 + r as f32 * row_h() - scroll, COL_W, row_h()).inset(INSET, 1.0)
}

/// Click in a non-active column: make it active and select the row.
pub fn column_click(app: &mut App, k: usize, row: Option<usize>) {
    let active = active_index(app);
    if k < active {
        remember(app);
        activate_left(app, k);
    } else if k == active + 1 {
        column_right(app, false);
    }
    app.focus = Focus::Content;
    match row.filter(|&r| r < app.tab().entries.len()) {
        Some(r) => app.tab_mut().sel.select_only(r),
        None => app.tab_mut().sel.clear(),
    }
    sync_columns(app);
}

// ---- column painting --------------------------------------------------------------------------------------

pub fn paint_columns(app: &mut App, c: &mut Canvas, t: &Theme) {
    let b = app.lay.body;
    let active = active_index(app);
    // Left columns.
    for k in 0..active {
        let x = col_x(app, k);
        if x + COL_W < b.x || x > b.r() {
            continue;
        }
        let (scroll, n) = { let p = &app.tab().cols_left[k]; (p.scroll, p.entries.len()) };
        if n == 0 {
            let p = &app.tab().cols_left[k];
            empty_column(c, t, x, b.y, p.error.as_deref(), p.since, &p.dir);
        }
        for i in visible(scroll, n, b.h) {
            let r = Rect::new(x, b.y + 4.0 + i as f32 * row_h() - scroll, COL_W, row_h());
            let e = app.tab().cols_left[k].entries[i].clone();
            let selected = app.tab().cols_left[k].sel.is(i);
            let dir = app.tab().cols_left[k].dir.clone();
            let idx = crate::fileicons::own_in(&mut app.icons, &e, &dir, false).ok_or_else(|| cached_icon(app, &dir, &e, Slot::Left(k, i)));
            let path = e.path_in(&dir);
            let dim = crate::shell::dim(&e, || path.clone());
            column_row(app, c, t, r, &e, idx, &path, dim, selected.then(|| crate::paint::quiet(app, t)));
            crate::overlay::draw(app, c, &path, &e, row_icon(app, r), dim.0);
        }
        c.vline(x + COL_W, b.y, b.b(), t.edge);
    }
    // Active column.
    let x = col_x(app, active);
    let look = crate::paint::picked(app, t);
    let n = app.tab().entries.len();
    let renaming = crate::win::renaming_index(app);
    if n == 0 {
        let tab = app.tab();
        let waits = tab.since.filter(|_| tab.loading && tab.loaded_dir.is_none());
        empty_column(c, t, x, b.y, tab.error.as_deref(), waits, &tab.dir());
    }
    for i in visible(app.tab().scroll, n, b.h) {
        let r = app.row_rect(i);
        let e = app.tab().entries[i].clone();
        let dir = app.tab().dir();
        // The current place's items, as in the other views (shell places keep the shell's icons).
        let idx = crate::paint::own_icon(app, &e).ok_or_else(|| crate::paint::ensure_icon(app, i));
        let selected = app.tab().sel.is(i);
        if app.kb && app.tab().sel.focus == Some(i) && !selected && app.focus == Focus::Content {
            c.round_stroke(r.inset(INSET / 2.0, 1.0), 6.0, t.focus, 1.5);
        }
        let mut e2 = e.clone();
        if renaming == Some(i) {
            e2.name.clear();
        }
        let path = e.path_in(&dir);
        let dim = crate::shell::dim(&e2, || path.clone());
        column_row(app, c, t, r, &e2, idx, &path, dim, selected.then_some(look));
        crate::boxes::draw(app, c, t, i, selected.then_some(look));
        crate::overlay::draw(app, c, &path, &e, row_icon(app, r), dim.0);
    }
    c.vline(x + COL_W, b.y, b.b(), t.edge);
    // Right: the selected folder's contents, or a preview of the selected file.
    let rx = x + COL_W;
    if app.tab().col_right.is_some() {
        let (scroll, n) = { let p = app.tab().col_right.as_ref().unwrap(); (p.scroll, p.entries.len()) };
        if n == 0 {
            let p = app.tab().col_right.as_ref().unwrap();
            empty_column(c, t, rx, b.y, p.error.as_deref(), p.since, &p.dir);
        }
        for i in visible(scroll, n, b.h) {
            let r = Rect::new(rx, b.y + 4.0 + i as f32 * row_h() - scroll, COL_W, row_h());
            let p = app.tab().col_right.as_ref().unwrap();
            let (e, dir) = (p.entries[i].clone(), p.dir.clone());
            let idx = crate::fileicons::own_in(&mut app.icons, &e, &dir, false).ok_or_else(|| cached_icon(app, &dir, &e, Slot::Right(i)));
            let path = e.path_in(&dir);
            let dim = crate::shell::dim(&e, || path.clone());
            column_row(app, c, t, r, &e, idx, &path, dim, None);
            crate::overlay::draw(app, c, &path, &e, row_icon(app, r), dim.0);
        }
        c.vline(rx + COL_W, b.y, b.b(), t.edge);
    } else if let Some(f) = app.tab().sel.focus.filter(|&f| app.tab().sel.count() == 1 && app.tab().sel.is(f) && preview_min(app) > 0.0) {
        let e = app.tab().entries[f].clone();
        let path = app.tab().path_of(f);
        let r = Rect::new(rx, b.y, preview_w(app).max(b.r() - rx), b.h);
        preview_card(app, c, t, r, &path, &e, true);
    }
}

/// What a column without rows says: why it cannot be shown, that it waits, or that it is empty.
fn empty_column(c: &mut Canvas, t: &Theme, x: f32, y: f32, error: Option<&str>, since: Option<Instant>, dir: &Path) {
    let msg = match (error, since) {
        (Some(e), _) => e,
        // A quick listing comes before anybody could read this.
        (None, Some(s)) if s.elapsed() < crate::win::SHOW_WAIT => return,
        (None, Some(s)) => crate::app::waiting_for(s.elapsed(), crate::links::remote(dir)).0,
        (None, None) => "Prázdná složka",
    };
    if error.is_none() {
        c.text(msg, Rect::new(x, y + 12.0, COL_W, 24.0), Font::Small, t.ink3, Align::Center);
        return;
    }
    c.text_wrapped(msg, Rect::new(x + 16.0, y + 16.0, COL_W - 32.0, 72.0), Font::Small, t.ink3, Align::Center);
}

enum Slot {
    Left(usize, usize),
    Right(usize),
}

fn cached_icon(app: &mut App, dir: &Path, e: &Entry, slot: Slot) -> i32 {
    let cur = match &slot {
        Slot::Left(k, i) => app.tab().cols_left[*k].icon_idx[*i],
        Slot::Right(i) => app.tab().col_right.as_ref().unwrap().icon_idx[*i],
    };
    if cur != i32::MIN {
        return cur;
    }
    let icon = app.icons.index(dir, e);
    let idx = icon.index;
    if !icon.settled {
        return idx;
    }
    let t = app.tab_mut();
    match slot {
        Slot::Left(k, i) => t.cols_left[k].icon_idx[i] = idx,
        Slot::Right(i) => t.col_right.as_mut().unwrap().icon_idx[i] = idx,
    }
    idx
}

fn visible(scroll: f32, n: usize, h: f32) -> std::ops::Range<usize> {
    let first = (scroll / row_h()).floor().max(0.0) as usize;
    let last = (((scroll + h) / row_h()).ceil() as usize + 1).min(n);
    first.min(last)..last
}

/// Where a column's row has its icon.
fn row_icon(app: &App, r: Rect) -> Rect {
    Rect::new(r.x + INSET / 2.0 + 6.0 + crate::boxes::indent(app), r.cy() - 8.0, 16.0, 16.0)
}

#[allow(clippy::too_many_arguments)]
fn column_row(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect, e: &Entry, icon: Result<crate::fileicons::Own, i32>, path: &Path, (dim, faint): (f32, f32), sel: Option<crate::paint::Picked>) {
    let cap = r.inset(INSET / 2.0, 1.0);
    let (ink, bg) = match sel {
        Some(s) => {
            s.draw(c, cap, 6.0);
            (s.ink, s.ground(t))
        }
        None => (crate::paint::name_ink(app, t, e), t.card),
    };
    let ir = row_icon(app, r);
    match icon {
        Ok(o) => crate::fileicons::draw(c, t, o, e, ir, sel.and_then(|s| s.glyph), dim),
        Err(idx) => app.icons.draw(c, idx, ir, dim),
    }
    let pad = 28.0 + crate::boxes::indent(app);
    let mut name_r = Rect::new(cap.x + pad, r.y, cap.w - pad - if e.is_dir { 20.0 } else { 6.0 }, r.h);
    let cloud = crate::cloudstate::of(path, e);
    let on = sel.and_then(|s| s.glyph);
    name_r = name_r.cut_right(crate::cloudstate::marks(c, t, name_r, cloud, if sel.is_some() { ink } else { t.ink3 }, on, on.map_or(t.card, |_| bg)));
    let tags = crate::tags::mask(path);
    if tags != 0 {
        let w = crate::paint::tag_dots(c, tags, name_r.r() - 2.0, r.cy(), t.ring(bg));
        name_r = name_r.cut_right(w + 6.0);
    }
    c.text(e.shown(app.prefs.show_ext), name_r, Font::Body, Color { a: ink.a * faint, ..ink }, Align::Start);
    if e.is_dir {
        c.icon(crate::paint::g::RIGHT, crate::phosphor::Weight::Bold, Rect::new(cap.r() - 20.0, r.y, 16.0, r.h), 10.0, if sel.is_some() { ink } else { t.ink3 });
    }
}

/// A column row's name, where it is renamed.
pub fn column_name(app: &App, r: Rect) -> Rect {
    let pad = crate::boxes::indent(app);
    Rect::new(r.x + INSET / 2.0 + 25.0 + pad, r.cy() - 9.0, r.w - INSET - 31.0 - pad, 18.0)
}

// ---- gallery --------------------------------------------------------------------------------------------------

/// The caption's name, where it is renamed.
pub fn gallery_name(app: &App) -> Rect {
    let line = gallery_parts(app).0.bottom(56.0).inset(32.0, 0.0).top(28.0);
    line.center(line.w.min(360.0), 18.0)
}

const STRIP_H: f32 = 96.0;
const TILE: f32 = 64.0;
const TILE_STEP: f32 = 76.0;

pub fn gallery_parts(app: &App) -> (Rect, Rect) {
    let b = app.lay.body;
    (b.cut_bottom(STRIP_H), b.bottom(STRIP_H))
}

pub fn strip_tile(app: &App, i: usize) -> Rect {
    let s = gallery_parts(app).1;
    Rect::new(s.x + 16.0 + i as f32 * TILE_STEP - app.tab().scroll, s.y + (s.h - TILE) / 2.0, TILE, TILE)
}

pub fn strip_width(app: &App) -> f32 {
    32.0 + app.tab().entries.len() as f32 * TILE_STEP
}

pub fn paint_gallery(app: &mut App, c: &mut Canvas, t: &Theme) {
    let (main, strip) = gallery_parts(app);
    c.hline(strip.x, strip.r(), strip.y, t.edge);
    let n = app.tab().entries.len();
    if n == 0 {
        crate::paint::empty_state(app, c, t, main);
    }
    let focus = app.tab().sel.focus.filter(|&f| f < n).or((n > 0).then_some(0));
    if let Some(f) = focus {
        let e = app.tab().entries[f].clone();
        let path = app.tab().path_of(f);
        big_preview(app, c, t, main.inset(32.0, 24.0).cut_bottom(48.0), &path, &e, None);
        let cap = main.bottom(56.0).inset(32.0, 0.0);
        c.text(e.shown(app.prefs.show_ext), cap.top(28.0), Font::BodyStrong, t.ink, Align::Center);
        c.text(&kind_and_size(&e), cap.cut_top(28.0).top(20.0), Font::Small, t.ink2, Align::Center);
    }
    c.push_clip(strip);
    for i in app.visible_items() {
        let r = strip_tile(app, i);
        let e = app.tab().entries[i].clone();
        let selected = app.tab().sel.is(i);
        let path = app.tab().path_of(i);
        let own = crate::paint::own_icon(app, &e);
        match crate::paint::thumb_in_list(app, c, &path, &e, own, TILE) {
            Some((bmp, w, h, _)) => {
                let k = (TILE / w).min(TILE / h);
                c.bitmap(&bmp, r.center(w * k, h * k).snap(c.scale), 1.0);
            }
            None => match own {
                Some(o) => crate::fileicons::draw(c, t, o, &e, r.center(48.0, 48.0), None, 1.0),
                None => {
                    let idx = crate::paint::ensure_icon(app, i);
                    app.icons.draw(c, idx, r.center(48.0, 48.0), 1.0);
                }
            },
        }
        crate::overlay::draw(app, c, &path, &e, r.center(48.0, 48.0), 1.0);
        if selected {
            let look = crate::paint::picked(app, t);
            let fill = look.ring.unwrap_or(look.fill);
            // The fill of a row is too dark for a line on dark glass.
            let ring = if t.glass.is_some() && fill == t.accent { t.focus } else { fill };
            c.round_stroke(r.inset(-4.0, -4.0), 8.0, ring, 2.5);
        }
        crate::boxes::draw(app, c, t, i, None);
    }
    c.pop_clip();
}

fn kind_and_size(e: &Entry) -> String {
    if let Some(d) = e.full.as_deref().and_then(crate::facts::drive_text) {
        return d;
    }
    if !e.size_known() { fsys::kind_name(e) } else { format!("{} – {}", fsys::kind_name(e), fsys::format_size(e.size)) }
}

/// Large image (thumbnail or icon) fitted into `r`; `piled`: one of several, with this many over it.
/// True when there is no thumbnail to be had.
fn big_preview(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect, path: &Path, e: &Entry, piled: Option<usize>) -> bool {
    let side = r.w.min(r.h).max(32.0);
    let own = crate::paint::own_icon(app, e);
    let px = side.min(1600.0 / c.scale);
    let img = crate::paint::thumb(c, path, e, own, px);
    let none = !e.is_dir && img.as_ref().is_none_or(|i| !i.3) && crate::thumbs::none(c, path, e.modified, e.attrs, px, own.is_some());
    match img {
        Some((bmp, w, h, is_thumb)) => {
            let is_thumb = is_thumb && !e.is_dir;
            let k = if is_thumb { (r.w / w).min(r.h / h).min(4.0) } else { (side.min(256.0) / w.max(h)).min(r.w / w) };
            let dst = r.center(w * k, h * k).snap(c.scale);
            c.bitmap(&bmp, dst, 1.0);
            if is_thumb {
                c.round_stroke(dst, 2.0, t.edge, 0.0);
            }
        }
        None => {
            let s = side.min(128.0);
            if let Some(o) = own {
                match (o, piled) {
                    (crate::fileicons::Own::File(cat), Some(k)) => crate::fileicons::draw_piled(c, t, cat, e, r.center(s, s), k == 0),
                    _ => crate::fileicons::draw(c, t, o, e, r.center(s, s), None, 1.0),
                }
                return none;
            }
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            let idx = match &e.shell {
                Some(id) if e.full.is_none() => app.icons.index_for_shell(id, e),
                _ if e.full.is_some() && e.is_dir => app.icons.index_for_path(path),
                _ => app.icons.index(&dir, e),
            };
            app.icons.draw(c, idx.index, r.center(s, s), 1.0);
        }
    }
    none
}

/// Height of the pane's text or document: all but what the facts below it need.
fn pane_content_h(r: Rect) -> f32 {
    (r.h - 270.0).max(r.h * 0.5).max(0.0)
}

/// Where the picture or the icon stands above the facts.
fn picture_in(r: Rect, column: bool) -> Rect {
    let inner = r.inset(20.0, 20.0);
    inner.top((inner.w * if column { 0.75 } else { 0.8 }).min(inner.h * 0.5).min(320.0))
}

/// The controls under a video or a sound that plays in the pane.
const PLAYER_H: f32 = 32.0;

/// The round button in the middle of a video or a sound, which the pane plays only when asked.
/// `view`: what the panel shows of itself.
fn play_button(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect, view: Rect) {
    let (top, end) = (r.y.max(view.y), r.b().min(view.b()));
    app.pane.play = (top < end).then_some(Rect::new(r.x, top, r.w, end - top));
    let hit = Hit::Preview(crate::preview::Part::Play);
    c.round(r, r.h / 2.0, t.card);
    if app.hover == hit {
        c.round(r, r.h / 2.0, if app.pressed == hit { t.press } else { t.hover });
    }
    c.round_stroke(r, r.h / 2.0, if t.mode == crate::theme::Mode::HighContrast { t.ink } else { t.edge }, 0.0);
    // The triangle looks centred a little to the right.
    c.icon(crate::phosphor::Ico::Play, crate::phosphor::Weight::Fill, r.offset(1.0, 0.0), 20.0, t.ink2);
}

/// The inside of the file at the top of the pane (text, or the type's preview handler). False
/// where the picture or icon shows: pictures, folders, types without a preview, and what plays.
fn pane_content(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect, path: &Path, e: &Entry) -> bool {
    use crate::preview::Content;
    // Asked to be removed: the file would hold its drive (removal.rs).
    // Nor for the open folder, which stands here when nothing is selected.
    if crate::removal::away(path) || app.tab().sel.count() == 0 {
        app.pane.clear();
        return false;
    }
    let area = Rect::new(r.x + 1.0, r.y, r.w - 1.0, pane_content_h(r)).snap(c.scale);
    let hwnd = app.hwnd;
    let px = |v: f32| (v * c.scale).round() as i32;
    let pic = picture_in(r, false).snap(c.scale);
    let media = |app: &App| matches!(app.pane.content, Content::Media);
    // A handler's window is square: in the glass look it keeps clear of the sheet's round corner.
    let page = if media(app) { pic } else if t.glass.is_some() { area.inset(10.0, 10.0) } else { area };
    // Windows in the pane lie above all that is painted.
    let covered = app.sheet_open() || crate::progress::view::panel_rect(app).is_some_and(|p| p.y < page.b() && p.x < page.r());
    app.pane.in_window(hwnd);
    app.pane.cover(covered);
    app.pane.ground = t.card;
    app.pane.hidden = app.prefs.show_hidden;
    app.pane.put(windows::Win32::Foundation::RECT { left: px(page.x), top: px(page.y), right: px(page.r()), bottom: px(page.b()) });
    app.pane.show(path, e);
    if app.pane.fresh() && matches!(app.focus, Focus::Bar(Hit::Preview(crate::preview::Part::Link(_)))) {
        app.focus = Focus::Bar(Hit::Preview(crate::preview::Part::Doc));
    }
    let area = if media(app) { pic } else { area };
    let shown = app.pane.draw(c, t, area, (12.0, 12.0)) || matches!(app.pane.content, Content::Handler);
    if shown {
        c.hline(r.x, r.r(), area.b(), t.edge);
    }
    shown
}

// ---- preview card (preview column, inspector) ------------------------------------------------------------------

pub fn preview_card(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect, path: &Path, e: &Entry, column: bool) {
    let pad = 20.0;
    if r.w - 2.0 * pad < 60.0 {
        return;
    }
    // The inside of the file keeps its place (a handler's window cannot be cut off by a scroll),
    // the facts scroll below it. Without it the panel scrolls whole; the column shows what fits.
    // What plays keeps the place it had when the panel was at its top, for its window's sake too.
    let content = !column && pane_content(app, c, t, r, path, e);
    let plays = !column && app.pane.plays();
    if plays && app.preview_top == 0.0 {
        app.preview_scroll = 0.0;
    }
    let scroll = if column { 0.0 } else { app.preview_scroll };
    let pic = picture_in(r, column);
    if plays {
        big_preview(app, c, t, pic, path, e, None);
        let of = |h| if let Hit::Preview(p) = h { Some(p) } else { None };
        let focus = if let Focus::Bar(h) = app.focus { of(h) } else { None };
        app.pane.draw_strip(c, t, Rect::new(pic.x, pic.b(), pic.w, PLAYER_H), (of(app.hover), focus));
    }
    let r = if content { r.cut_top(pane_content_h(r) + 1.0) } else if plays { r.cut_top(pic.b() + PLAYER_H - r.y) } else { r };
    let inner = r.inset(pad, if content { 12.0 } else if plays { 16.0 } else { pad }).offset(0.0, -scroll);
    c.push_clip(r);
    let mut y = if content || plays {
        inner.y
    } else {
        let pic = pic.offset(0.0, -scroll);
        let bare = big_preview(app, c, t, pic, path, e, None);
        if bare && !column {
            app.pane.no_thumbnail();
        }
        if !column && matches!(app.pane.content, crate::preview::Content::Media) {
            play_button(app, c, t, pic.center(44.0, 44.0), r);
        }
        pic.b() + 16.0
    };
    let name_h = c.g.measure_wrapped(e.shown(app.prefs.show_ext), Font::BodyStrong, inner.w).min(60.0);
    c.text_wrapped(e.shown(app.prefs.show_ext), Rect::new(inner.x, y, inner.w, name_h + 2.0), Font::BodyStrong, t.ink, Align::Center);
    y += name_h + 4.0;
    let status = if content { app.pane.status() } else { String::new() };
    let kind = if status.is_empty() { kind_and_size(e) } else { format!("{status} – {}", kind_and_size(e)) };
    c.text(&kind, Rect::new(inner.x, y, inner.w, 18.0), Font::Small, t.ink2, Align::Center);
    y += 26.0;
    if let Some(why) = app.pane.why().map(str::to_string).or_else(|| app.pane.says()).filter(|_| !column) {
        let why = &why;
        let h = c.g.measure_wrapped(why, Font::Caption, inner.w);
        c.text_wrapped(why, Rect::new(inner.x, y, inner.w, h + 2.0), Font::Caption, t.ink3, Align::Center);
        y += h + 10.0;
    }
    let mask = crate::tags::mask(path);
    if mask != 0 {
        let count = mask.count_ones() as f32;
        let mut x = inner.cx() - count * 8.0 + 4.0;
        for i in 0..7 {
            if mask & (1 << i) != 0 {
                c.circle(x, y + 5.0, 5.0, Theme::tag(i));
                x += 16.0;
            }
        }
        y += 18.0;
    }
    c.hline(inner.x, inner.r(), y, t.edge);
    y += 10.0;
    c.text("Informace", Rect::new(inner.x, y, inner.w, 20.0), Font::CaptionStrong, t.ink3, Align::Start);
    y += 22.0;
    // Drives and items of shell places may have no dates.
    let dates = [("Vytvořeno", e.created), (crate::columns::title(&app.tab().loc, fsys::SortKey::Modified), e.modified)];
    let mut rows: Vec<(&str, String)> = dates.into_iter().filter(|d| d.1 != 0).map(|d| (d.0, fsys::format_date_long(d.1))).collect();
    if e.size_known() {
        let size = fsys::format_size(e.size);
        // A small one is in bytes already.
        let exact = if e.size < 1024 { size } else { format!("{size} ({} {})", group_digits(e.size), fsys::bytes_word(e.size)) };
        rows.push((if crate::facts::drive(path).is_some() { "Kapacita" } else { "Velikost" }, exact));
    }
    // What is in a folder comes when it is read; the pane is not asked for the open one.
    if e.is_dir && !column {
        rows.push(("Obsah", app.pane.status()));
    }
    rows.extend(crate::media::facts(app, path, e));
    if let Some(free) = crate::facts::free(path) {
        rows.push(("Volné místo", fsys::format_size(free)));
    }
    if let Some(parent) = path.parent() {
        rows.push(("Umístění", parent.to_string_lossy().into_owned()));
    }
    if e.is_placeholder() {
        rows.push(("Stav", "Jen online (OneDrive)".into()));
    }
    for (label, value) in rows {
        if value.is_empty() || (column && y + 18.0 > inner.b()) {
            continue;
        }
        let lw = 76.0;
        c.text(label, Rect::new(inner.x, y, lw, 18.0), Font::Caption, t.ink3, Align::Start);
        let value = if label == "Umístění" { c.fit_path(&value, Font::Small, inner.w - lw) } else { value };
        c.text(&value, Rect::new(inner.x + lw, y, inner.w - lw, 18.0), Font::Small, t.ink, Align::End);
        y += 20.0;
    }
    c.pop_clip();
    if plays && scroll > 0.0 {
        c.hline(r.x, r.r(), r.y, t.edge);
    }
    if !column {
        app.preview_top = if content || plays { app.lay.preview.map_or(0.0, |p| r.y - p.y) } else { 0.0 };
        app.preview_h = y - inner.y + 2.0 * (inner.y + scroll - r.y);
        app.preview_scroll = scroll.min((app.preview_h - r.h).max(0.0));
    }
}

fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (k, ch) in s.chars().enumerate() {
        if k > 0 && (s.len() - k) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(ch);
    }
    out
}

/// Several items at once: the first of them as a pile, their number and what they take together.
fn picked_card(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect) {
    app.pane.clear();
    (app.preview_scroll, app.preview_h, app.preview_top) = (0.0, 0.0, 0.0);
    let inner = r.inset(20.0, 20.0);
    if inner.w < 60.0 {
        return;
    }
    let tab = app.tab();
    let n = tab.sel.count();
    let pile: Vec<(PathBuf, Entry)> = tab.sel.indices().into_iter().take(3).map(|i| (tab.path_of(i), tab.entries[i].clone())).collect();
    let img = inner.top((inner.w * 0.8).min(inner.h * 0.5).min(320.0));
    let side = (img.w.min(img.h) - 48.0).clamp(32.0, 160.0);
    let mid = (pile.len() - 1) as f32 / 2.0;
    for (k, (p, e)) in pile.iter().enumerate().rev() {
        big_preview(app, c, t, img.center(side, side).offset((k as f32 - mid) * 24.0, (mid - k as f32) * 16.0), p, e, Some(k));
    }
    let y = img.b() + 16.0;
    c.text(&fsys::format_count(n), Rect::new(inner.x, y, inner.w, 22.0), Font::BodyStrong, t.ink, Align::Center);
    let bytes = crate::paint::picked_size(app, app.cur);
    if bytes > 0 {
        c.text(&fsys::format_size(bytes), Rect::new(inner.x, y + 24.0, inner.w, 18.0), Font::Small, t.ink2, Align::Center);
    }
}

/// Inspector pane (Ctrl+Shift+P): the focused item, all selected ones, or the current folder.
pub fn paint_inspector(app: &mut App, c: &mut Canvas, t: &Theme, r: Rect) {
    c.vline(r.x, r.y, r.b(), t.edge);
    c.push_clip(r);
    let tab = app.tab();
    let item = tab.sel.focus.filter(|&f| tab.sel.is(f)).or(tab.sel.first()).map(|i| (tab.path_of(i), tab.entries[i].clone()));
    match item {
        Some(_) if tab.sel.count() > 1 => picked_card(app, c, t, r),
        Some((path, e)) => preview_card(app, c, t, r, &path, &e, false),
        None => {
            if let Some(dir) = tab.loc.folder().map(Path::to_path_buf) {
                let e = Entry {
                    name: fsys::display_name(&dir),
                    is_dir: true,
                    size: 0,
                    modified: 0,
                    created: 0,
                    // Read-only marks it as possibly customised: fm's icon decision then asks the
                    // shell's (cached) icon for this path instead of reading attributes on every paint.
                    attrs: 0x10 | 0x01,
                    full: Some(dir.clone()),
                    shell: None,
                    origin: None,
                    sized: false,
                    label: None,
                };
                preview_card(app, c, t, r, &dir, &e, false);
            } else {
                app.pane.clear();
            }
        }
    }
    crate::media::ask(app);
    c.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pane plays only when asked; then the picture stays, and the facts go on below the controls.
    #[test]
    fn what_plays_stays_above_the_facts() {
        use crate::preview::Part;
        let d = std::env::temp_dir().join(format!("fm-plays-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for n in ["a.mp4", "b.mp3", "c.txt", "d.mid"] {
            std::fs::write(d.join(n), "x").unwrap();
        }
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut app = App::new(Loc::Folder(d.clone()));
        app.offscreen = true;
        (app.w, app.h, app.preview_on) = (1100.0, 420.0, true);
        app.reload(None);
        app.relayout();
        let g = crate::gfx::Gfx::new().unwrap();
        let out = d.join("obraz.png");
        let paint = |app: &mut App| g.render_png(&out, app.w, app.h, 1.0, |c| crate::paint::paint(app, c)).unwrap();
        let pick = |app: &mut App, i| {
            app.tab_mut().sel.select_only(i);
            paint(app);
            app.pane.parts()
        };
        let pic = picture_in(app.lay.preview.unwrap(), false);
        assert_eq!(pick(&mut app, 0), [(Part::Play, pic.center(44.0, 44.0))]);
        // Scrolled with the panel, as far as it can be seen.
        app.preview_scroll = 20.0;
        paint(&mut app);
        assert_eq!((app.preview_scroll, app.pane.rect(Part::Play).unwrap()), (20.0, pic.offset(0.0, -20.0).center(44.0, 44.0)));
        app.pane.press(Part::Play);
        paint(&mut app);
        let strip = app.pane.parts();
        assert_eq!((app.preview_scroll, app.preview_top, strip.iter().map(|p| p.0).collect::<Vec<_>>()), (0.0, 20.0 + pic.h + 32.0, vec![Part::Play, Part::Mute]));
        assert!(strip.iter().all(|p| p.1.y == pic.b() + 2.0 && p.1.x >= pic.x && p.1.r() <= pic.r()), "{strip:?}");
        // The picture pauses, the panel scrolls below it.
        assert_eq!((app.hit(pic.cx(), pic.cy()), app.hit(pic.cx(), pic.y - 4.0)), (Hit::Preview(Part::Play), app.hit(pic.cx(), app.lay.preview.unwrap().b() - 4.0)));
        app.wheel(pic.cx(), pic.cy(), -120.0, false);
        assert_eq!(app.preview_scroll, 0.0);
        app.wheel(pic.cx(), app.lay.preview.unwrap().b() - 10.0, -120.0, false);
        paint(&mut app);
        assert!(app.preview_scroll > 0.0 && app.pane.parts() == strip);
        // It goes on while the file grows, and ends with its tab, its selection and its pane.
        let on = |app: &App| app.pane.plays() && !app.pane.dev().contains("left");
        app.tab_mut().entries[0].size += 9;
        paint(&mut app);
        assert!(on(&app));
        app.after_tab_switch();
        assert!(!on(&app) && app.pane.plays());
        app.pane.press(Part::Play);
        assert!(on(&app));
        // Neither a text nor MIDI has anything to press.
        assert_eq!((pick(&mut app, 1).len(), app.pane.plays(), pick(&mut app, 2).iter().any(|p| p.0 == Part::Play), pick(&mut app, 3).len()), (1, false, false, 0));
        pick(&mut app, 0);
        app.pane.press(Part::Play);
        app.preview_on = false;
        app.relayout();
        assert!(!app.pane.plays());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_columns_listing_goes_to_the_pane_that_asked() {
        let (mut app, d) = crate::panes::tests::real("column");
        // Both show a column of the same folder, each with a listing of its own under way.
        for (k, req) in [(0, 900_001), (1, 900_002)] {
            app.tabs[k].view = View::Columns;
            app.tabs[k].col_right = Some(Pane { req, due: false, ..Pane::new(d.join("b")) });
        }
        app.relayout();
        let rows = |app: &App| [0, 1].map(|k| app.tabs[k].col_right.as_ref().unwrap().entries.len());
        let came = |id| fsys::DirListed { path: d.join("b"), result: fsys::list_dir(&d.join("b"), false), id, took: Duration::ZERO };
        pane_listed(&mut app, came(900_002));
        assert_eq!((rows(&app), app.cur), ([0, 5], 0));
        pane_listed(&mut app, came(900_001));
        assert_eq!(rows(&app), [5, 5]);
        // A tab nobody sees only remembers to ask again.
        app.new_tab(Loc::Computer);
        app.tabs[1].col_right.as_mut().unwrap().req = 900_003;
        pane_listed(&mut app, came(900_003));
        assert!(app.tabs[1].col_right.as_ref().unwrap().due);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn digit_groups() {
        assert_eq!(group_digits(1234567), "1\u{a0}234\u{a0}567");
        assert_eq!(group_digits(12), "12");
    }

    #[test]
    fn visible_range_is_clamped() {
        assert_eq!(visible(0.0, 3, 500.0), 0..3);
        assert_eq!(visible(260.0, 5, 100.0), 5..5);
    }

    /// Only once the user goes there is a server asked.
    #[test]
    fn a_link_to_a_server_waits_for_the_user() {
        use crate::links::{SERVER, tests::{Dir, NOWHERE, junction}};
        let d = Dir::new("columns");
        std::fs::create_dir_all(d.0.join(r"skutečná\a")).unwrap();
        junction(&d.0.join("sem"), &d.0.join("skutečná").to_string_lossy());
        junction(&d.0.join("server"), NOWHERE);
        let mut app = App::new(Loc::Folder(d.0.clone()));
        app.offscreen = true;
        app.tab_mut().view = View::Columns;
        app.reload(None);
        let select = |app: &mut App, name: &str| {
            let i = app.tab().entries.iter().position(|e| e.name == name).unwrap();
            app.tab_mut().sel.select_only(i);
            sync_columns(app);
        };
        for _ in 0..2 {
            select(&mut app, "sem");
            let right = app.tab().col_right.as_ref().unwrap();
            assert_eq!((right.error.as_deref(), right.entries.len()), (None, 1));
            select(&mut app, "server");
            assert_eq!(app.tab().col_right.as_ref().unwrap().error.as_deref(), Some(SERVER));
            assert!(pane_dirs(app.tab()).is_empty(), "a watch would ask it too");
        }
        refresh_columns(&mut app);
        assert_eq!(app.tab().col_right.as_ref().unwrap().error.as_deref(), Some(SERVER));
        assert!(column_right(&mut app, false));
        assert_eq!(app.tab().loc, Loc::Folder(d.0.join("server")));
        // Windows says that this junction is none; it was asked, that is.
        assert!(app.tab().error.as_ref().is_some_and(|e| e != SERVER), "{:?}", app.tab().error);
    }

    /// Going through the columns is history, a column that cannot be read says why, and a refresh
    /// keeps its selection and scroll.
    #[test]
    fn columns_keep_history_errors_and_selection() {
        let root = std::env::temp_dir().join(format!("fm-columns-{}", std::process::id()));
        std::fs::create_dir_all(root.join(r"a\b\c")).unwrap();
        std::fs::create_dir_all(root.join("z")).unwrap();
        let mut app = App::new(Loc::Folder(root.clone()));
        app.offscreen = true;
        app.tab_mut().view = View::Columns;
        app.reload(None);
        let select = |app: &mut App, name: &str| {
            let i = app.tab().entries.iter().position(|e| e.name == name).unwrap();
            app.tab_mut().sel.select_only(i);
            sync_columns(app);
        };
        let pause = || std::thread::sleep(Duration::from_millis(410));
        select(&mut app, "a");
        assert_eq!(app.tab().col_right.as_ref().unwrap().entries[0].name, "b");
        assert!(column_right(&mut app, true));
        pause();
        assert!(column_right(&mut app, true));
        assert_eq!(app.tab().loc, Loc::Folder(root.join(r"a\b")));
        app.back();
        assert_eq!(app.tab().loc, Loc::Folder(root.join("a")));
        assert_eq!(app.tab().cols_left.len(), 1, "the columns stay");
        app.back();
        assert_eq!(app.tab().loc, Loc::Folder(root.clone()));
        assert_eq!(app.tab().focused_name().as_deref(), Some("a"));
        app.forward();
        assert_eq!(app.tab().loc, Loc::Folder(root.join("a")));
        // Two quick ones are one step.
        app.back();
        pause();
        let start = Instant::now();
        column_right(&mut app, true);
        column_right(&mut app, true);
        let quick = start.elapsed() < Duration::from_millis(400);
        app.back();
        if !quick {
            app.back(); // a busy computer: they may have been two
        }
        assert_eq!(app.tab().loc, Loc::Folder(root.clone()));

        // A new sibling: the left column lists it and keeps what it had selected.
        select(&mut app, "a");
        column_right(&mut app, true);
        app.tab_mut().cols_left[0].scroll = 0.0;
        std::fs::create_dir(root.join("0")).unwrap();
        pane_changed(&mut app, &root);
        load_panes(&mut app);
        let left = &app.tab().cols_left[0];
        assert_eq!(left.entries.len(), 3);
        assert_eq!(left.sel.first().map(|i| left.entries[i].name.as_str()), Some("a"));

        // The folder in the right column goes away: said, not shown as empty.
        std::fs::remove_dir_all(root.join(r"a\b")).unwrap();
        refresh_columns(&mut app);
        assert_eq!(app.tab().col_right.as_ref().unwrap().error.as_deref(), Some("Složka neexistuje nebo byla přesunuta."));
        let _ = std::fs::remove_dir_all(&root);
    }
}
