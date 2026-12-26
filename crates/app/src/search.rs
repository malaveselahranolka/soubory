//! Search. The whole-disk index (fm-index) answers as you type; the scope bar picks the whole
//! computer, the folder the search started from, or the contents of its files. Folders the index
//! does not know are read one by one (walk.rs). In the Recycle Bin, tags and other places without
//! a folder the field narrows the shown items themselves.
use crate::app::{App, Loc, Tab};
use crate::fsys::{self, Entry};
use crate::walk::{self, Progress};
use fm_index::win::service::{Event, Found, Service};
use fm_index::{CancelToken, SortEntry, parse_query};
pub mod elsewhere;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer},
};

/// Hits listed per query, as many as of a walk. Each answer, with every letter and change on the disk, sorts and
/// lists all of them on the UI thread: 10 000 take 6 to 15 ms, 50 000 up to 60, 100 000 over 120 (`how_long_many_hits_take`).
pub const LIMIT: usize = walk::LIMIT;
pub const TIMER_RERUN: usize = 0x5E;
/// Folder sizes follow changes on the disk at most this often: something writes all the time.
const SIZES_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// A tab's search.
#[derive(Default)]
pub struct Find {
    /// The place it started in: Esc goes back there and the scope bar offers it.
    pub from: Option<Loc>,
    running: Option<Running>,
    /// Matches beyond the first LIMIT the list holds.
    pub rest: usize,
    /// How long the index took to answer last.
    took: std::time::Duration,
    /// The list shows this very query's results.
    listed: bool,
    /// Text narrowing the shown place itself (see [`narrows`]), and all of that place's items.
    pub filter: String,
    pub all: Vec<Entry>,
    /// The whole computer was chosen, only the search for contents took it to a folder.
    narrowed: bool,
    /// What fm has just made or brought back: selected as it is listed, while the user's selection ([`chosen`])
    /// is still the one from when the command began, and not long after that.
    pub(crate) expected: Option<(Vec<PathBuf>, u64, std::time::Instant)>,
    elsewhere: elsewhere::Elsewhere,
    /// The number of the selection, and of the one the user made it from: live results put it on other rows.
    own: (u64, u64),
    /// That one took in the whole list.
    whole: Option<u64>,
}

impl Find {
    fn runs(&self) -> impl Iterator<Item = &Running> {
        self.running.iter().chain(self.elsewhere.runs())
    }

    fn runs_mut(&mut self) -> impl Iterator<Item = &mut Running> {
        self.running.iter_mut().chain(self.elsewhere.runs_mut())
    }
}

/// A query a tab is showing. Dropped (typed on, left, tab or window closed), it is cancelled.
struct Running {
    token: CancelToken,
    generation: u64,
    walk: Option<Walk>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

#[derive(Default)]
struct Walk {
    found: Vec<Entry>,
    progress: Progress,
    /// Hits the list does not have yet: the tab was hidden or the rows were held.
    fresh: bool,
    ended: Option<std::time::Instant>,
    disks: Disks,
}

/// Which disk was in each drive that is read, None where nobody could tell (`undo::disks_of`).
type Disks = HashMap<String, Option<u32>>;

const SERVICE_READY: usize = 1;
/// No disk to index: folders are walked.
const NO_SERVICE: usize = 2;
/// Which folders the index covers, known before the snapshot is read.
const ROOTS: usize = 3;

#[derive(Default)]
struct State {
    svc: Option<Arc<Service>>,
    /// Folders the index covers.
    roots: Vec<PathBuf>,
    next_gen: u64,
    scanning: bool,
    progress: usize,
    rerun_armed: bool,
    /// Folder sizes the index reported, by full path (the list view's Size column).
    sizes: HashMap<PathBuf, u64>,
    /// Per pane (its window, whether it is the right one): the running folder-size request's token.
    size_tokens: HashMap<(isize, bool), CancelToken>,
    /// Per pane: when it last asked for folder sizes.
    sized_at: HashMap<(isize, bool), std::time::Instant>,
    /// Windows whose results arrived under an open rename field (run again once it closes).
    deferred: HashSet<isize>,
}

struct Sizes {
    loc: Loc,
    paths: Vec<PathBuf>,
    sizes: Vec<Option<u64>>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// Folders the index gives no size, by path: when last changed, and whether empty. Looking again
/// at every change on the disk would keep an external drive awake.
static EMPTY: std::sync::Mutex<Option<HashMap<PathBuf, (u64, bool)>>> = std::sync::Mutex::new(None);

/// From a search thread to the hub: WM_APP_RESULTS.
struct Reply {
    generation: u64,
    kind: Results,
}

/// Sends it; false when nobody waits for it any more.
fn reply(hub: isize, generation: u64, kind: Results) -> bool {
    let r = Box::into_raw(Box::new(Reply { generation, kind }));
    unsafe {
        let sent = PostMessageW(Some(HWND(hub as *mut std::ffi::c_void)), crate::win::WM_APP_RESULTS, WPARAM(0), LPARAM(r as isize)).is_ok();
        if !sent {
            drop(Box::from_raw(r));
        }
        sent
    }
}

enum Results {
    /// The index's answer, and creation times by hit (the index has none), fetched when the tab
    /// sorts or groups by them. How long the index took, and what it does not have.
    Index(Found, Vec<u64>, std::time::Duration, Vec<elsewhere::Place>),
    /// More from a walk.
    Walk(Vec<Entry>, Progress),
    /// Which disks a walk is about to read (`undo::disks_of`).
    Disks(Disks),
}

/// The running index (a drive to be removed is let go of and taken back, removal.rs).
pub fn service() -> Option<Arc<Service>> {
    ST.with(|s| s.borrow().svc.clone())
}

/// Starts the index on a background thread: loading a snapshot of a few million entries takes
/// a second or two, and the first window must not wait for it.
pub fn start() {
    let args: Vec<String> = std::env::args().collect();
    let dev_root = args
        .iter()
        .position(|a| a == "--dev-index")
        .and_then(|i| args.get(i + 1))
        .cloned();
    // Test runs index only what they ask for, never the whole disk.
    let test_run = args.iter().any(|a| a.starts_with("--dev-") || a == "--new-instance");
    if dev_root.is_none() && test_run {
        return;
    }
    // Snapshots are named by volume: a test index of a scratch folder on C: must not replace
    // the real index of C:.
    let data = crate::prefs::data_dir().join(if dev_root.is_some() { "index-dev" } else { "index" });
    let _ = std::fs::create_dir_all(&data);
    let hub = crate::win::hub().0 as isize;
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.scanning = true;
    });
    std::thread::spawn(move || {
        // Asks every disk for its file system, which a failing one answers slowly.
        let roots = dev_root.map_or_else(fm_index::win::service::default_roots, |r| vec![r]);
        if roots.is_empty() {
            post(hub, NO_SERVICE, Box::new(()));
            return;
        }
        post(hub, ROOTS, Box::new(roots.clone()));
        let svc = Service::start(
            roots,
            data,
            Box::new(move |ev| post(hub, 0, Box::new(ev))),
        );
        post(hub, SERVICE_READY, Box::new(svc));
    });
}

fn post<T>(hub: isize, kind: usize, v: Box<T>) {
    let p = Box::into_raw(v);
    unsafe {
        if PostMessageW(
            Some(HWND(hub as *mut std::ffi::c_void)),
            crate::win::WM_APP_INDEX,
            WPARAM(kind),
            LPARAM(p as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(p));
        }
    }
}

/// At exit: stops the watchers and writes the snapshot. A query or size request still running
/// holds the service; it is cancelled and given up to two seconds to let go.
pub fn stop() {
    let (svc, size_tokens) = ST.with(|s| {
        let mut s = s.borrow_mut();
        (s.svc.take(), std::mem::take(&mut s.size_tokens))
    });
    // Windows still open (logging off) have searches running.
    crate::win::for_each_app(|a| a.tabs.iter_mut().for_each(|t| (t.find.running, t.find.elsewhere, t.usage) = Default::default()));
    size_tokens.values().for_each(CancelToken::cancel);
    let Some(mut svc) = svc else { return };
    for _ in 0..100 {
        match Arc::try_unwrap(svc) {
            Ok(s) => return s.stop(),
            Err(again) => svc = again,
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    crate::prefs::log("index: a query outlived exit; the snapshot was not written");
}

/// Folder sizes the index already reported, filled in before sorting so a reload neither
/// flickers nor sorts twice.
pub fn known_sizes(entries: &mut [Entry], dir: &Path) {
    ST.with(|s| {
        let s = s.borrow();
        if s.sizes.is_empty() {
            return;
        }
        for e in entries.iter_mut().filter(|e| e.is_dir) {
            if let Some(&n) = s.sizes.get(&e.path_in(dir)) {
                e.size = n;
                e.sized = true;
            }
        }
    });
}

fn pane_key(app: &App) -> (isize, bool) {
    (app.hwnd.0 as isize, app.tab().right)
}

/// Asks the index for the sizes of the current tab's folders; they arrive as WM_APP_SIZES.
pub fn request_sizes(app: &App) {
    let Some(svc) = ST.with(|s| s.borrow().svc.clone()) else { return };
    let t = app.tab();
    // No window yet (open_window asks again once it exists): the reply would have nowhere to go.
    if matches!(t.loc, Loc::Computer | Loc::Shell { .. } | Loc::Usage { .. } | Loc::Duplicates(_) | Loc::Home) || app.hwnd.is_invalid() {
        return;
    }
    let dir = t.dir();
    // Every folder: each is one lookup and a walk of its own subtree (C:\ whole takes ~15 ms).
    let dirs: Vec<&Entry> = t.entries.iter().filter(|e| e.is_dir && e.shell.is_none()).collect();
    let paths: Vec<PathBuf> = dirs.iter().map(|e| e.path_in(&dir)).collect();
    // Never opened to check emptiness: links and junctions (they lead elsewhere, maybe a share)
    // and cloud placeholders (opening one can fetch it from the cloud).
    let probe: Vec<Option<u64>> = dirs.iter().map(|e| (e.attrs & 0x400 == 0 && !e.is_placeholder()).then_some(e.modified)).collect();
    if paths.is_empty() {
        return;
    }
    let (hwnd, key) = (app.hwnd.0 as isize, pane_key(app));
    let token = ST.with(|s| {
        let mut s = s.borrow_mut();
        let token = match s.size_tokens.get(&key) {
            Some(t) => t.next(),
            None => CancelToken::new(),
        };
        s.size_tokens.insert(key, token.clone());
        s.sized_at.insert(key, std::time::Instant::now());
        token
    });
    let loc = t.loc.clone();
    std::thread::spawn(move || {
        let strs: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let found = svc.folder_sizes(&strs, &token);
        drop(svc);
        let Some(found) = found else { return };
        // The index says 0 for a folder it never walked too (a junction, access denied, or one
        // holding only such folders): 0 counts only for a folder that lists as empty here.
        let mut sizes = Vec::with_capacity(found.len());
        for ((p, &probe), f) in paths.iter().zip(&probe).zip(found) {
            if token.is_cancelled() {
                return;
            }
            sizes.push(match f {
                Some(n) if n > 0 => Some(n),
                Some(_) if probe.is_some_and(|changed| is_empty(p, changed)) => Some(0),
                _ => None,
            });
        }
        if token.is_cancelled() {
            return;
        }
        let r = Box::into_raw(Box::new(Sizes { loc, paths, sizes }));
        unsafe {
            if PostMessageW(Some(HWND(hwnd as *mut std::ffi::c_void)), crate::win::WM_APP_SIZES, WPARAM(0), LPARAM(r as isize)).is_err() {
                drop(Box::from_raw(r));
            }
        }
    });
}

/// Whether the folder lists as empty, looked up once per change of it.
fn is_empty(dir: &Path, changed: u64) -> bool {
    let known = |f: &dyn Fn(&mut HashMap<PathBuf, (u64, bool)>) -> Option<bool>| EMPTY.lock().ok().and_then(|mut m| f(m.get_or_insert_default()));
    if let Some(e) = known(&|m| m.get(dir).filter(|k| k.0 == changed).map(|k| k.1)) {
        return e;
    }
    let empty = std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none());
    known(&|m| m.insert(dir.to_path_buf(), (changed, empty)).map(|k| k.1));
    empty
}

/// Folder sizes for a window: every tab still showing that place takes them.
pub fn sizes_message(app: &mut App, l: LPARAM) {
    let r = unsafe { Box::from_raw(l.0 as *mut Sizes) };
    // Unknown now (emptied down to empty folders, gone from the index): an older size must not stay.
    let (mut fresh, mut gone) = (HashMap::new(), HashSet::new());
    for (p, n) in r.paths.into_iter().zip(r.sizes) {
        match n {
            Some(n) => {
                fresh.insert(p, n);
            }
            None => {
                gone.insert(p);
            }
        }
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        // shortcut: the cache is dropped wholesale past 100k folders; an LRU would keep the hot ones.
        if s.sizes.len() > 100_000 {
            s.sizes.clear();
        }
        s.sizes.extend(fresh.iter().map(|(p, n)| (p.clone(), *n)));
        for p in &gone {
            s.sizes.remove(p);
        }
    });
    let folders_first = app.prefs.folders_first;
    let shown: Vec<usize> = crate::panes::shown(app).collect();
    let mut repaint = false;
    for k in 0..app.tabs.len() {
        let t = &mut app.tabs[k];
        if t.loc != r.loc {
            continue;
        }
        let dir = t.dir();
        let mut changed = false;
        for e in t.entries.iter_mut().filter(|e| e.is_dir) {
            let p = e.path_in(&dir);
            if let Some(&n) = fresh.get(&p) {
                changed |= e.size != n || !e.sized;
                e.size = n;
                e.sized = true;
            } else if gone.contains(&p) && (e.sized || e.size != 0) {
                changed = true;
                e.size = 0;
                e.sized = false;
            }
        }
        repaint |= changed && shown.contains(&k);
        // Sorted by size: the folders move to their places. A shown tab waits for a press,
        // drag or rename to end (flush_deferred), so nothing moves under the pointer or the field.
        let sorted = t.sort == fsys::SortKey::Size && !t.ranked();
        if changed && sorted {
            if shown.contains(&k) {
                t.resort_pending = true;
            } else {
                t.resort(folders_first);
            }
        }
    }
    crate::panes::each_shown(app, |a| {
        a.picked_sum.take();
    });
    app.flush_deferred();
    if repaint {
        app.invalidate();
    }
}

pub fn forget(hwnd: HWND) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let key = hwnd.0 as isize;
        // A closed window's size requests stop (closing the app waits for them).
        for right in [false, true] {
            s.sized_at.remove(&(key, right));
            if let Some(t) = s.size_tokens.remove(&(key, right)) {
                t.cancel();
            }
        }
        s.deferred.remove(&key);
    });
}

/// `paths` are there since a moment, by a command that began at `since`, with `was` selected ([`chosen`]): the
/// shown search selects them when it lists them. The index hears of them only later. Not when that took long, as
/// in a folder, nor over what the user has selected meanwhile.
pub fn expect(app: &mut App, paths: Vec<PathBuf>, since: std::time::Instant, was: u64) {
    let t = app.tab_mut();
    if matches!(t.loc, Loc::Search { .. }) && since.elapsed() < crate::shell::SOON && chosen(t) == was {
        t.find.expected = Some((paths, was, since));
    }
}

/// The number of the selection the user has made. It stays when the list changes under it.
pub fn chosen(t: &Tab) -> u64 {
    if t.find.own.0 == t.sel.rev() { t.find.own.1 } else { t.sel.rev() }
}

/// The selection was put on the rows of a new list: it is still `own`.
pub fn still_chosen(t: &mut Tab, own: u64) {
    t.find.own = (t.sel.rev(), own);
}

/// Drives went away. What was read on them goes too: its rows would be those of the next disk under that
/// letter, and that one would count as searched.
pub fn leave_drives(a: &mut App, left: &dyn Fn(&Path) -> bool) {
    drop_read(a, |_, p| left(p));
}

/// The same where the letter stayed and another disk may have come (a card reader).
pub fn check_disks(a: &mut App) {
    let read: HashSet<_> = a.tabs.iter().flat_map(|t| t.find.runs()).filter_map(|r| r.walk.as_ref()).flat_map(|w| w.disks.clone()).collect();
    if read.is_empty() {
        return;
    }
    crate::bg::run(a, move || crate::undo::swapped(read), |a, out| {
        if !out.is_empty() {
            drop_read(a, |disks, p| crate::undo::drive(p).and_then(|k| disks.get_key_value(&k)).is_some_and(|(k, n)| out.contains(&(k.clone(), *n))));
        }
    });
}

fn drop_read(a: &mut App, out: impl Fn(&Disks, &Path) -> bool) {
    let cur = a.cur;
    let on_screen: Vec<usize> = crate::panes::shown(a).collect();
    let mut any = false;
    for k in 0..a.tabs.len() {
        let t = &mut a.tabs[k];
        let mut gone = elsewhere::leave(&mut t.find.elsewhere, &out);
        // A search of that drive alone asks again: another one may be there.
        if let Some(s) = scope_of(t)
            && let Some(r) = t.find.running.as_mut().filter(|r| r.walk.as_ref().is_some_and(|w| out(&w.disks, &s)))
        {
            halt(r);
            r.walk = Some(Walk { fresh: true, progress: Progress { done: true, ..Default::default() }, ..Default::default() });
            if matches!(t.loc, Loc::Search { .. }) { t.stale = true } else { t.find.running = None }
            gone.insert(s);
        }
        if gone.is_empty() {
            continue;
        }
        any = true;
        if on_screen.contains(&k) {
            // A name that is being typed there would go to the other disk's file.
            if k == cur && t.selected_paths().iter().any(|p| p.ancestors().any(|d| gone.contains(d))) {
                crate::win::commit_rename(a, true);
            }
            continue;
        }
        a.cur = k;
        show(a);
        a.cur = cur;
    }
    if any {
        a.flush_deferred();
        a.invalidate();
    }
}

/// The folder a tab's search is limited to, also when one that was found is open beside it.
fn scope_of(t: &Tab) -> Option<PathBuf> {
    crate::views::places(t).find_map(|l| if let Loc::Search { scope, .. } = l { scope.clone() } else { None })
}

/// `paths` are there since a moment, put there by fm. What was read before has no index to tell of them: they are
/// looked at like the rest.
pub fn came(a: &mut App, paths: &[PathBuf]) {
    let mut read: Vec<(u64, CancelToken, String, Vec<PathBuf>)> = Vec::new();
    for t in &a.tabs {
        let text = crate::views::places(t).find_map(|l| if let Loc::Search { text, .. } = l { Some(text.clone()) } else { None });
        if let (Some(text), Some(dir), Some(r)) = (text, scope_of(t), t.find.running.as_ref().filter(|r| r.walk.is_some())) {
            read.push((r.generation, r.token.clone(), text, vec![dir]));
        }
        read.extend(t.find.elsewhere.asks());
    }
    if read.is_empty() || paths.is_empty() {
        return;
    }
    let (hidden, paths) = (a.prefs.show_hidden, paths.to_vec());
    let look = move || {
        use crate::shell::ops::key;
        let all: HashSet<String> = paths.iter().map(|p| key(p)).collect();
        let tops: Vec<&PathBuf> = paths.iter().filter(|p| !p.ancestors().skip(1).any(|d| all.contains(&key(d)))).collect();
        let of = |(generation, token, text, dirs): (u64, CancelToken, String, Vec<PathBuf>)| {
            let dirs: HashSet<String> = dirs.iter().map(|d| key(d)).collect();
            let here: Vec<PathBuf> = tops.iter().filter(|p| p.ancestors().any(|d| dirs.contains(&key(d)))).map(|p| p.to_path_buf()).collect();
            (generation, walk::among(&here, &parse_query(&text), hidden, &token))
        };
        read.into_iter().map(of).filter(|f| !f.1.is_empty()).collect::<Vec<_>>()
    };
    crate::bg::run(a, look, |a, found| {
        for (generation, v) in found {
            let Some(w) = a.tabs.iter_mut().flat_map(|t| t.find.runs_mut()).find(|r| r.generation == generation).and_then(|r| r.walk.as_mut()) else { continue };
            let have: HashSet<PathBuf> = w.found.iter().filter_map(|e| e.full.clone()).collect();
            w.found.extend(v.into_iter().filter(|e| e.full.as_ref().is_none_or(|p| !have.contains(p))));
            w.fresh = true;
        }
        crate::panes::each_shown(a, show_walk);
    });
}

/// `from` was renamed in place in a search tab. A reply already on its way, or a rerun due now,
/// would still have the old name (the index sees the rename 50-100 ms later): drop it and query
/// again later. A walk goes on; what it has already found follows here.
pub fn after_rename(app: &mut App, from: &Path, name: &str) {
    let find = &mut app.tab_mut().find;
    let renamed = |v: &mut Vec<Entry>| {
        for e in v.iter_mut().filter(|e| e.full.as_deref() == Some(from)) {
            e.name = name.to_string();
            e.full = Some(fsys::named(&from.with_file_name(name)));
        }
    };
    renamed(&mut find.elsewhere.indexed);
    find.runs_mut().filter_map(|r| r.walk.as_mut()).for_each(|w| renamed(&mut w.found));
    let Some(r) = find.running.as_mut().filter(|r| r.walk.is_none()) else { return };
    r.token = r.token.next();
    r.generation = next_gen();
    rerun_soon();
}

/// fm's own change will have reached the index by then: shown without the wait that others'
/// changes have. Restarts the timer when it is already armed (it could fire too early).
pub fn rerun_soon() {
    ST.with(|s| s.borrow_mut().rerun_armed = true);
    unsafe {
        SetTimer(Some(crate::win::hub()), TIMER_RERUN, 500, None);
    }
}

fn next_gen() -> u64 {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.next_gen += 1;
        s.next_gen
    })
}

/// The window is no longer busy: run a query whose results arrived meanwhile. Through the
/// rerun timer, not at once: a rename just applied reaches the index 50-100 ms later, and an
/// earlier query would bring the old name back.
pub fn replay(app: &mut App) {
    show_walk(app);
    let key = app.hwnd.0 as isize;
    if ST.with(|s| s.borrow_mut().deferred.remove(&key)) {
        rerun_soon();
    }
}

/// Hub message: the service came up, or an index event.
pub fn index_event(w: WPARAM, l: LPARAM) {
    if w.0 == ROOTS {
        let roots = *unsafe { Box::from_raw(l.0 as *mut Vec<String>) };
        ST.with(|s| s.borrow_mut().roots = roots.into_iter().map(PathBuf::from).collect());
        return;
    }
    if w.0 == NO_SERVICE {
        ST.with(|s| s.borrow_mut().scanning = false);
        rerun_all();
        return;
    }
    if w.0 == SERVICE_READY {
        let svc = unsafe { Box::from_raw(l.0 as *mut Service) };
        let scanning = svc.is_scanning();
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.svc = Some(Arc::new(*svc));
            s.scanning = scanning;
        });
        rerun_all();
        return;
    }
    let ev = unsafe { Box::from_raw(l.0 as *mut Event) };
    match *ev {
        Event::Progress { entries, .. } => {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.scanning = true;
                s.progress = entries;
            });
            crate::win::for_each_app(|a| {
                if crate::panes::shown(a).any(|k| matches!(a.tabs[k].loc, Loc::Search { .. } | Loc::Usage { .. })) {
                    a.invalidate();
                }
            });
        }
        Event::Ready { .. } => {
            let scanning = ST.with(|s| s.borrow().svc.as_ref().is_some_and(|v| v.is_scanning()));
            ST.with(|s| s.borrow_mut().scanning = scanning);
            rerun_all();
        }
        // A root that cannot be watched retries on its own and repeats this; log, no UI.
        Event::Error { root, message } => crate::prefs::log(&format!("index {root}: {message}")),
        Event::Changed => {
            // Live results.
            let arm = ST.with(|s| !std::mem::replace(&mut s.borrow_mut().rerun_armed, true));
            if arm {
                let mut after = rerun_after(Default::default());
                crate::win::for_each_app(|a| {
                    after = searches(a).map(|t| rerun_after(t.find.took)).fold(after, u32::max);
                });
                unsafe {
                    SetTimer(Some(crate::win::hub()), TIMER_RERUN, after, None);
                }
            }
        }
    }
}

/// The searches a window shows.
fn searches(a: &App) -> impl Iterator<Item = &Tab> {
    crate::panes::shown(a).map(|k| &a.tabs[k]).filter(|t| matches!(t.loc, Loc::Search { .. }))
}

/// Hub timer.
pub fn tick(id: usize) {
    if id == TIMER_RERUN {
        unsafe {
            let _ = KillTimer(Some(crate::win::hub()), TIMER_RERUN);
        }
        ST.with(|s| s.borrow_mut().rerun_armed = false);
        let mut later = None;
        crate::win::for_each_app(|a| {
            // Nobody sees a minimised window; the next change after it comes back brings it up
            // to date.
            if unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(a.hwnd).as_bool() } {
                return;
            }
            crate::panes::each_shown(a, |a| {
                match a.tab().loc {
                    Loc::Search { .. } => return rerun(a),
                    Loc::Usage { .. } => return later = later.max(crate::usage::tick(a)),
                    _ => {}
                }
                let ago = ST.with(|s| s.borrow().sized_at.get(&pane_key(a)).map(|t| t.elapsed()));
                match ago.and_then(|t| SIZES_EVERY.checked_sub(t)) {
                    Some(left) if !left.is_zero() => later = later.max(Some(left)),
                    _ => request_sizes(a),
                }
            });
        });
        if let Some(left) = later {
            ST.with(|s| s.borrow_mut().rerun_armed = true);
            unsafe {
                SetTimer(Some(crate::win::hub()), TIMER_RERUN, left.as_millis() as u32 + 1, None);
            }
        }
    }
}

fn rerun_all() {
    crate::win::for_each_app(|a| {
        crate::panes::each_shown(a, |a| match a.tab().loc {
            Loc::Search { .. } => rerun(a),
            Loc::Usage { .. } => crate::usage::index_ready(a),
            _ => request_sizes(a),
        });
    });
}

/// Live results. A walk is not started again: it would read every folder once more.
fn rerun(app: &mut App) {
    if app.tab().find.running.as_ref().is_none_or(|r| r.walk.is_none()) {
        run(app);
        app.invalidate();
    }
}

/// A file operation of fm's ended: walks have no index to tell them what is gone.
pub fn after_operation(a: &mut App) {
    crate::compare::again(a);
    crate::panes::each_shown(a, clean_up);
    crate::dups::after_operation(a);
}

/// fm renamed or moved something: what a walk has found leads to where it is now. When the searched folder
/// itself went, or one in it before the walk was over, it is searched again (in a column once that is the
/// active one). True: the tab shows it.
pub fn follow(t: &mut Tab, ways: &crate::follow::Ways) -> bool {
    if elsewhere::follow(&mut t.find.elsewhere, ways) {
        return matches!(t.loc, Loc::Search { .. });
    }
    let mut places = std::iter::once(&t.loc).chain(t.cols_left.iter().filter_map(|p| p.place.as_ref()));
    let Some(scope) = places.find_map(|l| if let Loc::Search { scope, .. } = l { scope.clone() } else { None }) else { return false };
    let walk = t.find.running.as_mut().and_then(|r| r.walk.as_mut());
    if ways.path(&scope).is_some() || walk.as_ref().is_some_and(|w| ways.spoils(&scope, w.ended)) {
        t.find.running = None;
        return matches!(t.loc, Loc::Search { .. });
    }
    let Some(w) = walk else { return false };
    w.found.retain_mut(|e| {
        let moved = led(e, ways);
        w.fresh |= moved;
        !moved || e.full.as_ref().is_some_and(|p| crate::usage::under(p, &scope))
    });
    false
}

/// `e` where fm has put it. True: that is somewhere else.
fn led(e: &mut Entry, ways: &crate::follow::Ways) -> bool {
    let Some(to) = e.full.as_ref().and_then(|p| ways.path(p)) else { return false };
    if to.file_name() != e.full.as_ref().and_then(|p| p.file_name()) {
        (e.name, e.label) = (crate::shell::ops::name(&to), None);
    }
    e.full.replace(to).is_some()
}

fn clean_up(a: &mut App) {
    // (`follow`.)
    show_walk(a);
    if crate::usage::after_operation(a) {
        rerun_soon();
    }
    if a.tab().find.running.as_ref().is_some_and(|r| r.walk.is_none()) {
        rerun_soon();
    }
    // (A search that waits behind an open folder is looked at on the way back.)
    if crate::views::places(a.tab()).any(|l| matches!(l, Loc::Search { .. })) {
        drop_gone(a);
    }
}

/// What the walks of the shown tab have found and is there no more.
fn drop_gone(a: &mut App) {
    let over: Vec<&Running> = a.tab().find.runs().filter(|r| r.walk.as_ref().is_some_and(|w| w.progress.done)).collect();
    if over.is_empty() {
        return;
    }
    let found = over.iter().filter_map(|r| r.walk.as_ref()).flat_map(|w| &w.found);
    let (generations, paths) = (over.iter().map(|r| r.generation).collect::<Vec<_>>(), found.filter_map(|e| e.full.clone()).collect::<Vec<_>>());
    let gone = move || paths.into_iter().filter(|p| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)).collect::<HashSet<_>>();
    crate::bg::run(a, gone, move |a, gone| {
        crate::panes::each_shown(a, |a| {
            if !gone.is_empty() {
                for w in a.tab_mut().find.runs_mut().filter(|r| generations.contains(&r.generation)).filter_map(|r| r.walk.as_mut()) {
                    w.found.retain(|e| e.full.as_ref().is_none_or(|p| !gone.contains(p)));
                    w.fresh = true;
                }
                show_walk(a);
            }
        });
    });
}

/// The index has what is in this folder, going by its name: on an indexed drive and in no folder
/// whose contents stay out. (A folder behind a link is found out by asking it.)
pub fn covered(dir: &Path) -> bool {
    let rel = ST.with(|s| s.borrow().roots.iter().find_map(|r| dir.strip_prefix(r).ok().map(|p| p.to_string_lossy().into_owned())));
    rel.is_some_and(|r| !fm_index::win::walker::skip_context(&r).0)
}

/// Which drives are indexed is still being found out (the first moments of fm).
pub fn starting() -> bool {
    ST.with(|s| s.borrow().scanning && s.borrow().roots.is_empty())
}

/// Where a new search looks first: where the last one did (Finder starts with the whole
/// computer). A folder outside the index is searched itself: the index would not have it.
pub fn default_scope(app: &App, from: &Loc) -> Option<PathBuf> {
    let dir = from.folder()?;
    (app.prefs.search_here != app.search_other || !covered(dir)).then(|| dir.to_path_buf())
}

/// Places whose items are not on a path of their own: the field narrows what is shown.
fn narrows(loc: &Loc) -> bool {
    matches!(loc, Loc::Shell { .. } | Loc::Tag(_) | Loc::Usage { .. } | Loc::Duplicates(_) | Loc::Shelf)
}

/// The tab shows a search, or its own items narrowed by one.
pub fn on(t: &Tab) -> bool {
    matches!(t.loc, Loc::Search { .. }) || !t.find.filter.is_empty()
}

/// Why nothing was found, when it is the text: a filter fm does not have.
pub fn problem(t: &Tab) -> Option<(String, &'static str)> {
    let q = parse_query(text_of(t));
    let p = q.problem()?;
    Some(match p.split_once(':').and_then(|(k, _)| fm_index::filter::key(k)) {
        Some(fm_index::filter::Key::Content) => ("Obsah souborů nejde hledat s OR ani NOT".into(), "Slova za obsah: musí v souboru být všechna."),
        Some(_) => (format!("Filtr „{p}“ nedává smysl"), "Možnosti nabízí tlačítko Filtr nad seznamem."),
        None => (format!("Filtr „{}:“ neznám", p.split(':').next().unwrap_or(p)), "Použít jde druh:, datum:, velikost:, přípona:, cesta: a obsah:."),
    })
}

/// The search field's text for the shown tab.
pub fn text_of(t: &Tab) -> &str {
    match &t.loc {
        Loc::Search { text, .. } => text,
        _ => &t.find.filter,
    }
}

/// The tab came to its place by itself (a click, Back, Forward), not by typing.
pub fn landed(t: &mut Tab) {
    let from = match &t.loc {
        Loc::Search { scope: Some(s), .. } => Some(Loc::Folder(s.clone())),
        Loc::Search { .. } => t.hist.entries_back().map(|h| &h.loc).find(|l| !matches!(l, Loc::Search { .. })).cloned(),
        _ => None,
    };
    let elsewhere = std::mem::take(&mut t.find.elsewhere).kept(t);
    t.find = Find { from, elsewhere, ..Default::default() };
    t.usage = Default::default();
    t.dups = Default::default();
}

/// The field's text changed.
pub fn typed(app: &mut App, text: &str) {
    if text.trim().is_empty() {
        leave(app);
        return;
    }
    let t = app.tab();
    if !matches!(t.loc, Loc::Search { .. }) && narrows(&t.loc) {
        narrow_to(app, text.to_string());
        return;
    }
    if let Loc::Search { scope, .. } = &t.loc {
        let whole = scope.is_none() || t.find.narrowed;
        let scope = contents_scope(app, text, scope.clone().filter(|_| !whole));
        let t = app.tab_mut();
        t.find.narrowed = whole && scope.is_some();
        t.loc = Loc::Search { text: text.to_string(), scope };
        (t.scroll, t.back, t.find.listed) = (0.0, None, false);
        run(app);
    } else {
        let from = t.loc.clone();
        let scope = default_scope(app, &from);
        app.search_other = false;
        begin(app, from, text.to_string(), scope);
    }
}

/// From a place into a search of it: Back returns to the place, however much was typed.
fn begin(app: &mut App, from: Loc, text: String, scope: Option<PathBuf>) {
    let whole = scope.is_none();
    let scope = scope.or_else(|| from.folder().filter(|_| !parse_query(&text).content().is_empty()).map(Path::to_path_buf));
    let t = app.tab_mut();
    let was = crate::app::Step::of(t);
    t.hist.push(was);
    // The place's rows stay until the first results: they must still know where they are.
    t.full_paths();
    t.back = None;
    t.find = Find { from: Some(from), narrowed: whole && scope.is_some(), ..Default::default() };
    t.loc = Loc::Search { text, scope };
    crate::viewstore::enter(t, false);
    t.groups.clear();
    t.scroll = 0.0;
    crate::views::reset_columns(app);
    app.relayout();
    run(app);
}

/// Contents are searched in a folder, never on the whole computer.
fn contents_scope(app: &App, text: &str, scope: Option<PathBuf>) -> Option<PathBuf> {
    match scope {
        None if !parse_query(text).content().is_empty() => app.tab().find.from.as_ref().and_then(Loc::folder).map(Path::to_path_buf),
        s => s,
    }
}

/// Esc, or the field emptied: back to where the search started.
pub fn leave(app: &mut App) {
    let t = app.tab_mut();
    if !t.find.filter.is_empty() {
        t.find.filter.clear();
        let all = std::mem::take(&mut t.find.all);
        put(app, all);
        app.relayout();
        return;
    }
    if !matches!(t.loc, Loc::Search { .. }) {
        return;
    }
    let from = t.find.from.clone().unwrap_or(Loc::Computer);
    // Past other searches as well: the place is then as it was left.
    let searches = t.hist.entries_back().take_while(|h| matches!(h.loc, Loc::Search { .. })).count();
    if t.hist.entries_back().nth(searches).is_some_and(|h| h.loc == from) {
        app.travel(true, searches + 1);
    } else {
        app.go(from);
    }
}

fn narrow_to(app: &mut App, text: String) {
    let t = app.tab_mut();
    if t.find.filter.is_empty() {
        t.find.all = crate::sieve::whole(t).clone();
    }
    t.find.filter = text;
    t.scroll = 0.0;
    let mut v = t.find.all.clone();
    fitting(&mut v, &t.find.filter);
    put(app, v);
    app.relayout();
}

fn fitting(v: &mut Vec<Entry>, text: &str) {
    let q = parse_query(text);
    v.retain(|e| q.matches(&e.name, || e.full.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()), e.attrs, e.size, e.modified as i64));
}

/// A narrowed place was listed again (`t.entries` is all of it).
pub fn narrow(t: &mut Tab) {
    if !t.find.filter.is_empty() {
        t.find.all = t.entries.clone();
        fitting(&mut t.entries, &t.find.filter);
    }
}

/// Puts `v` in a narrowed place's list, the selection on the same items.
fn put(app: &mut App, v: Vec<Entry>) {
    let folders_first = app.prefs.folders_first;
    let t = app.tab_mut();
    let id = |e: &Entry| (e.shell.clone(), e.full.clone(), e.name.clone());
    let keep: Vec<_> = t.sel.indices().into_iter().filter_map(|i| t.entries.get(i).map(id)).collect();
    let focus = t.sel.focus.and_then(|i| t.entries.get(i)).map(id);
    t.entries = v;
    crate::listsort::Order::of(t, folders_first).sort(&mut t.entries, Path::new(""));
    crate::sieve::narrow(t);
    crate::groups::apply(t, folders_first);
    t.icon_idx = vec![i32::MIN; t.entries.len()];
    t.sel = crate::sel::Selection::new(t.entries.len());
    if !keep.is_empty() {
        let again: Vec<usize> = (0..t.entries.len()).filter(|&i| keep.contains(&id(&t.entries[i]))).collect();
        t.sel.set_many(again, &[]);
    }
    t.sel.focus = focus.and_then(|f| t.entries.iter().position(|e| id(e) == f));
    t.sel.anchor = t.sel.focus;
    t.deselect_folded();
    app.clamp_scroll();
    app.invalidate();
}

/// One pill of the scope bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pill {
    Computer,
    /// The place the search started in: its folder, or its own items.
    Here,
    Contents,
    Filter,
    /// The button that reads what the index does not have, or stops that.
    Rest,
}

/// The scope bar's pills with their labels; the bool marks the scope in force.
pub fn pills(app: &App) -> Vec<(Pill, String, bool)> {
    let t = app.tab();
    let (scope, contents) = match &t.loc {
        Loc::Search { text, scope } => (scope.as_deref(), crate::filters::has_contents(text)),
        _ => (None, false),
    };
    let narrowed = !t.find.filter.is_empty();
    let mut v = vec![(Pill::Computer, "Tento počítač".to_string(), scope.is_none() && !contents && !narrowed)];
    if let Some(p) = scope.or_else(|| t.find.from.as_ref().and_then(Loc::folder)) {
        v.push((Pill::Here, format!("„{}“", fsys::display_name(p)), scope.is_some() && !contents));
        v.push((Pill::Contents, "Obsah souborů".into(), contents));
    } else if let Some(l) = if narrowed { Some(&t.loc) } else { t.find.from.as_ref().filter(|l| narrows(l)) } {
        v.push((Pill::Here, format!("„{}“", l.title()), narrowed));
    }
    v.push((Pill::Filter, "Filtr".into(), crate::filters::has_filters(text_of(t))));
    v.extend(elsewhere::button(t).map(|b| (Pill::Rest, b.to_string(), false)));
    v
}

/// A pill of the scope bar was clicked.
pub fn pick_pill(app: &mut App, k: usize) {
    let Some((pill, ..)) = pills(app).into_iter().nth(k) else { return };
    let text = text_of(app.tab()).to_string();
    match pill {
        Pill::Rest => elsewhere::press(app),
        Pill::Filter => {
            let Some(r) = app.scope_rects.borrow().get(k).copied() else { return };
            let at = crate::win::to_screen(app, r.x, r.b() + 4.0);
            crate::filters::menu(app, at);
        }
        Pill::Contents => {
            let folder = scope_folder(app.tab());
            let whole = app.tab().find.narrowed || matches!(app.tab().loc, Loc::Search { scope: None, .. });
            set_scope(app, crate::filters::to_contents(&text), folder);
            app.tab_mut().find.narrowed = whole;
        }
        Pill::Computer | Pill::Here => {
            let here = pill == Pill::Here;
            if !app.offscreen && scope_folder(app.tab()).is_some() {
                crate::prefs::change(app, |p| p.search_here = here);
            }
            let text = crate::filters::to_names(&text);
            if here && let Some(from) = app.tab().find.from.clone().filter(narrows) {
                // Back to the place itself, narrowed.
                app.tab_mut().scroll = 0.0;
                leave(app);
                if app.tab().loc == from {
                    app.tab_mut().find.filter = text;
                    app.tab_mut().find.all = crate::sieve::whole(app.tab()).clone();
                    app.reload(None);
                }
            } else {
                let folder = if here { scope_folder(app.tab()) } else { None };
                set_scope(app, text, folder);
            }
        }
    }
    app.invalidate();
}

/// The folder a search can be limited to.
fn scope_folder(t: &Tab) -> Option<PathBuf> {
    match &t.loc {
        Loc::Search { scope: Some(s), .. } => Some(s.clone()),
        _ => t.find.from.as_ref().and_then(Loc::folder).map(Path::to_path_buf),
    }
}

fn set_scope(app: &mut App, text: String, scope: Option<PathBuf>) {
    let t = app.tab_mut();
    if matches!(t.loc, Loc::Search { .. }) {
        t.loc = Loc::Search { text, scope };
        t.find.narrowed = false;
        t.scroll = 0.0;
        app.reload(None);
    } else {
        // From a narrowed place to the whole computer.
        let from = t.loc.clone();
        let all = std::mem::take(&mut t.find.all);
        t.find = Default::default();
        t.entries = all;
        begin(app, from, text, scope);
        crate::win::sync_search_field(app);
    }
}

/// The same search with other text (a filter picked from the menu, a recent search).
pub fn retype(app: &mut App, text: String) {
    typed(app, &text);
    crate::win::sync_search_field(app);
    crate::win::set_title(app);
}

/// What the scope bar says on its right: the index being built, or how far a walk is.
pub fn status(app: &App) -> Option<String> {
    let Some(p) = app.tab().find.running.as_ref().and_then(|r| r.walk.as_ref()).map(|w| &w.progress) else { return elsewhere::status(app.tab()).or_else(indexing) };
    let done = read_count(p);
    if !p.done {
        return Some(format!("Prohledávám „{}“… {done}", p.at));
    }
    let mut s = if p.cut { format!("Zobrazeno prvních {} výsledků", thousands(walk::LIMIT)) } else { format!("Prohledáno: {done}") };
    if p.online > 0 {
        s.push_str(&format!(", jen online: {}", thousands(p.online)));
    }
    if p.failed > 0 {
        s.push_str(&format!(", nepřečteno: {}", thousands(p.failed)));
    }
    Some(s)
}

fn read_count(p: &Progress) -> String {
    let count = |n: usize, forms: [&str; 3]| format!("{} {}", thousands(n), forms[match n { 1 => 0, 2..=4 => 1, _ => 2 }]);
    if p.files > 0 { count(p.files, ["soubor", "soubory", "souborů"]) } else { count(p.dirs, ["složka", "složky", "složek"]) }
}

/// A walk is still reading folders.
pub fn walking(t: &Tab) -> bool {
    t.find.runs().filter_map(|r| r.walk.as_ref()).any(|w| !w.progress.done)
}

/// The drive is about to be removed: walks on it end with what they have found, so that no open
/// folder or file of theirs holds it.
pub fn stop_walks_on(root: &str) {
    crate::win::for_each_app(|a| {
        a.tabs.iter_mut().for_each(|t| {
            stop_walk(t, root);
            crate::usage::leave_drive(t, root);
            crate::dups::leave_drive(t, root);
        });
        crate::usage::forget_drive(root);
        crate::compare::leave_drive(a, root);
        crate::dups::forget_drive(root);
        a.invalidate();
    });
}

fn stop_walk(t: &mut Tab, root: &str) {
    elsewhere::leave_drive(t, root);
    let Some(s) = scope_of(t) else { return };
    if !crate::links::on(&s, root) {
        return;
    }
    if let Some(r) = &mut t.find.running {
        halt(r);
    }
}

/// Ends a walk with what it has found. False: it was over.
fn halt(r: &mut Running) -> bool {
    let Some(w) = r.walk.as_mut().filter(|w| !w.progress.done) else { return false };
    r.token.cancel();
    // A report already on its way must not say that it goes on.
    r.generation = next_gen();
    (w.progress.done, w.ended) = (true, Some(std::time::Instant::now()));
    true
}

/// "48 312", with the space Czech uses.
pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

/// Index state for the scope bar, while there is something to say.
pub fn indexing() -> Option<String> {
    ST.with(|s| {
        let s = s.borrow();
        if !s.scanning {
            return None;
        }
        Some(if s.progress > 0 {
            format!("Indexuje se disk… {}", fsys::format_count(s.progress))
        } else {
            "Indexuje se disk…".to_string()
        })
    })
}

/// The order the tab shows, for picking the first LIMIT of more matches. None: by relevance, or
/// by creation time, which the index does not have. The same rules as fsys::sort.
fn order(t: &Tab, folders_first: bool) -> Option<impl Fn(&SortEntry, &SortEntry) -> std::cmp::Ordering + Sync + Send + 'static> {
    use fsys::SortKey;
    let (key, asc) = (t.sort, t.asc);
    (!t.by_rank && key != SortKey::Created).then_some(move |a: &SortEntry, b: &SortEntry| {
        if folders_first && a.is_dir != b.is_dir {
            return b.is_dir.cmp(&a.is_dir);
        }
        let primary = match key {
            SortKey::Modified => a.mtime.cmp(&b.mtime),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Kind => a.kind.cmp(&b.kind),
            _ => std::cmp::Ordering::Equal,
        };
        let o = primary.then_with(|| fsys::name_cmp(a.name, b.name));
        if asc { o } else { o.reverse() }
    })
}

/// What a kind sorts as, kept by extension: every query runs on a new thread and asks for
/// hundreds of them again.
fn kind_key(name: &str, is_dir: bool) -> Vec<u8> {
    static KEYS: std::sync::Mutex<Option<HashMap<String, Vec<u8>>>> = std::sync::Mutex::new(None);
    let e = Entry { name: name.to_string(), is_dir, size: 0, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None };
    let ext = if is_dir { "/".to_string() } else { e.ext().to_lowercase() };
    if let Some(k) = KEYS.lock().ok().and_then(|m| m.as_ref()?.get(&ext).cloned()) {
        return k;
    }
    let k = crate::listsort::collation_key(&fsys::kind_name(&e));
    if let Ok(mut m) = KEYS.lock() {
        m.get_or_insert_default().insert(ext, k.clone());
    }
    k
}

/// How long fm waits before it runs a search of this cost again because something changed
/// on the disk: at most twice a second, and a tenth of the time at most.
fn rerun_after(took: std::time::Duration) -> u32 {
    (took.as_millis() as u32).saturating_mul(10).clamp(500, 10_000)
}

/// Runs the tab's search. The answer comes to [`arrived`].
pub fn run(app: &mut App) {
    let loc = app.tab().loc.clone();
    let Loc::Search { text, scope } = loc.clone() else {
        return;
    };
    // The folder shown before is watched no longer: each change in it would run this again.
    crate::win::watch_current(app);
    // The old one is cancelled, whatever comes next.
    let (hidden, folders_first) = (app.prefs.show_hidden, app.prefs.folders_first);
    app.tab_mut().find.running = None;
    app.tab_mut().find.elsewhere.keep_for(&loc, hidden);
    // Back from another place, where something may have been deleted.
    if !app.tab().find.listed && app.tab().find.elsewhere.read() {
        drop_gone(app);
    }
    if app.offscreen {
        if cfg!(debug_assertions) && scope.is_none() && std::env::var_os("FM_FAKE_UNINDEXED").is_some() {
            app.tab_mut().find.elsewhere.set_missing(elsewhere::missing(None, hidden));
        }
        run_listing(app, &text, scope.as_deref());
        return;
    }
    let q = parse_query(&text);
    let contents = !q.content().is_empty();
    // Contents without a folder: the empty state says to pick one.
    if text.trim().is_empty() || contents && scope.is_none() {
        (app.tab_mut().find.rest, app.tab_mut().find.elsewhere) = Default::default();
        set_entries(app, Vec::new());
        return;
    }
    // No window yet: open_window runs the query again once it exists.
    if app.hwnd.is_invalid() {
        return;
    }
    let (svc, coming) = ST.with(|s| (s.borrow().svc.clone(), s.borrow().scanning));
    let (token, generation) = (CancelToken::new(), next_gen());
    // Known not to be in the index: the bar says so at once.
    let walk = scope.as_deref().is_some_and(|p| contents || svc.is_none() || !covered(p)).then(|| Walk {
        progress: Progress { at: fsys::display_name(scope.as_deref().unwrap_or(Path::new(""))), ..Default::default() },
        ..Default::default()
    });
    let t = app.tab_mut();
    t.find.running = Some(Running { token: token.clone(), generation, walk });
    let want_created = t.cols.iter().any(|c| c.0 == fsys::SortKey::Created) || t.sort == fsys::SortKey::Created || t.group == crate::groups::GroupKey::Created;
    let by_kind = t.sort == fsys::SortKey::Kind;
    let order = order(t, folders_first);
    let hub = crate::win::hub().0 as isize;
    elsewhere::start(app);
    std::thread::spawn(move || {
        let send = |kind: Results| reply(hub, generation, kind);
        // Asked before the search: what the index gets to know meanwhile is missing at most here.
        let missing = if scope.is_none() { elsewhere::missing(svc.as_deref(), hidden) } else { Vec::new() };
        if let Some(svc) = svc.filter(|_| !contents) {
            let dir = scope.as_ref().map(|p| p.to_string_lossy().into_owned());
            let start = std::time::Instant::now();
            let order = order.as_ref().map(|cmp| fm_index::Order { cmp, kind: by_kind.then_some(&kind_key) });
            let found = index_of(svc, scope.as_deref(), &token, |s| s.find(&text, dir.as_deref(), hidden, LIMIT, order.as_ref(), &token));
            let took = start.elapsed();
            let Some(found) = found else { return };
            if found.covered || scope.is_none() {
                // Attributes only (no file is opened, placeholders stay online), at most LIMIT.
                let mut created = Vec::new();
                if want_created {
                    for h in &found.hits {
                        if token.is_cancelled() {
                            return;
                        }
                        created.push(fsys::entry_of(Path::new(&h.path)).map_or(0, |e| e.created));
                    }
                }
                if !token.is_cancelled() {
                    send(Results::Index(found, created, took, missing));
                }
                return;
            }
        }
        if let Some(dir) = scope {
            send(Results::Disks(crate::undo::disks_of(std::iter::once(&*dir))));
            walk::run(&[dir], &q, hidden, &token, |v, p| send(Results::Walk(v, p.clone())));
        } else if !coming {
            send(Results::Index(Found { hits: Vec::new(), total: 0, covered: false }, Vec::new(), Default::default(), missing));
        }
    });
}

/// What the index finds in `scope`; None when the search was cancelled. The service is not held through what
/// comes after it (the stats, the walk): closing the app waits for every query's reference.
fn index_of(svc: Arc<Service>, scope: Option<&Path>, token: &CancelToken, ask: impl Fn(&Service) -> Option<Found>) -> Option<Found> {
    let mut found = ask(&svc)?;
    let svc = Arc::downgrade(&{ svc });
    // It has yet to hear that the folder has this name now.
    while let Some(dir) = scope.filter(|p| !found.covered && crate::usage::just_moved(p)) {
        if token.is_cancelled() {
            return None;
        }
        let svc = svc.upgrade()?;
        if !svc.covers(&dir.to_string_lossy()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        found = ask(&svc)?;
    }
    Some(found)
}

/// Hub message: results for the tab whose search asked, in whichever window it is now. Stale
/// ones (typed on, left the search) have no such tab.
pub fn arrived(l: LPARAM) {
    let reply = unsafe { Box::from_raw(l.0 as *mut Reply) };
    let mut reply = Some(*reply);
    crate::win::for_each_app(|app| take(app, &mut reply));
}

fn take(app: &mut App, reply: &mut Option<Reply>) {
    let mine = |t: &Tab| reply.as_ref().is_some_and(|r| t.find.runs().any(|x| x.generation == r.generation));
    let Some(k) = app.tabs.iter().position(mine) else { return };
    let Some(r) = reply.take() else { return };
    let shown = crate::panes::shown(app).any(|s| s == k);
    match r.kind {
        Results::Walk(v, p) => {
            let Some(x) = app.tabs[k].find.runs_mut().find(|x| x.generation == r.generation) else { return };
            let w = x.walk.get_or_insert_default();
            // The first report clears what the last query found.
            w.fresh |= !v.is_empty() || p.done || w.progress == Progress { at: w.progress.at.clone(), ..Default::default() };
            w.found.extend(v);
            w.ended = p.done.then(std::time::Instant::now);
            w.progress = p;
            if shown {
                crate::panes::with_pane(app, k, show_walk);
                app.invalidate();
            }
        }
        Results::Disks(d) => {
            if let Some(x) = app.tabs[k].find.runs_mut().find(|x| x.generation == r.generation) {
                x.walk.get_or_insert_default().disks = d;
            }
        }
        // A hidden tab asks again when it is shown, a column when it is the active one again.
        Results::Index(..) if !shown || !matches!(app.tabs[k].loc, Loc::Search { .. }) => {}
        // Never replace the list under a press, drag or open rename field: the drag, click
        // or rename would act on whatever moved into that row. flush_deferred runs it again.
        Results::Index(..) if app.busy() => ST.with(|s| {
            s.borrow_mut().deferred.insert(app.hwnd.0 as isize);
        }),
        Results::Index(found, created, took, missing) => {
            let rest = found.total - found.hits.len();
            let mut entries: Vec<Entry> = found
                .hits
                .into_iter()
                .enumerate()
                .map(|(k, h)| Entry {
                    name: h.name,
                    is_dir: h.is_dir,
                    size: h.size,
                    modified: h.mtime.max(0) as u64,
                    created: created.get(k).copied().unwrap_or(0),
                    attrs: h.attrs,
                    full: Some(fsys::named(Path::new(&h.path))),
                    shell: None,
                    origin: None,
                    sized: false,
                    label: None,
                })
                .collect();
            let find = &mut app.tabs[k].find;
            find.elsewhere.set_missing(missing);
            if find.elsewhere.read() {
                find.elsewhere.indexed = entries;
                entries = elsewhere::listed(&find.elsewhere);
            }
            (find.rest, find.took) = (rest, took);
            crate::panes::with_pane(app, k, |app| set_entries(app, entries));
            app.invalidate();
        }
    }
}

/// Brings the list up to what the shown tab's walk has found. In Columns the rows may be those of a
/// folder that was opened from it: they are never touched.
pub fn show_walk(app: &mut App) {
    if !app.busy() {
        show(app);
    }
}

fn show(app: &mut App) {
    if !matches!(app.tab().loc, Loc::Search { .. }) {
        return;
    }
    let find = &mut app.tab_mut().find;
    let fresh = find.runs_mut().filter_map(|r| r.walk.as_mut()).filter_map(|w| std::mem::take(&mut w.fresh).then_some(())).count();
    if !std::mem::take(&mut find.elsewhere.fresh) && fresh == 0 {
        return;
    }
    let v = match find.running.as_ref().and_then(|r| r.walk.as_ref()) {
        Some(w) => {
            find.rest = 0;
            // (What came to a place that is still being read is found there once more.)
            let mut have = HashSet::new();
            w.found.iter().filter(|e| e.full.as_ref().is_none_or(|p| have.insert(p))).cloned().collect()
        }
        None => elsewhere::listed(&find.elsewhere),
    };
    set_entries(app, v);
    app.invalidate();
}

/// The tab's walk goes on (or is done) while it is hidden: showing it must not start it again.
pub fn keeps(t: &Tab) -> bool {
    matches!(t.loc, Loc::Search { .. }) && t.find.running.as_ref().is_some_and(|r| r.walk.is_some())
}

/// The column of a place is the active one again: nobody told it what changed meanwhile. Its rows
/// wait until the press that came here is over, which goes by their numbers. `due`: something did.
pub fn returned(app: &mut App, due: bool) {
    let t = app.tab_mut();
    if keeps(t) {
        // In the order of now.
        t.find.running.as_mut().and_then(|r| r.walk.as_mut()).unwrap().fresh |= due;
    } else {
        t.stale |= due || matches!(t.loc, Loc::Search { .. } | Loc::Usage { .. } | Loc::Shell { .. } | Loc::Tag(_));
    }
    crate::bg::run(app, || (), |a, ()| a.flush_deferred());
    if due {
        clean_up(app);
    }
}

/// The index has more matches than the list holds.
fn beyond(t: &Tab) -> bool {
    matches!(t.loc, Loc::Search { .. }) && t.find.rest > 0 && !keeps(t)
}

/// How much was found when the list holds only a part of it: "48 312", or "více" where a walk stopped at its limit.
pub fn cut(t: &Tab) -> Option<String> {
    let stopped = || matches!(t.loc, Loc::Search { .. }) && t.find.runs().filter_map(|r| r.walk.as_ref()).any(|w| w.progress.cut);
    if beyond(t) { Some(thousands(crate::sieve::whole(t).len() + t.find.rest)) } else { stopped().then(|| "více".into()) }
}

#[cfg(test)]
thread_local! {
    /// The user says yes, so many times by now.
    static ASKED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Asked by what is done with the selected files. All of a list that is only a part was selected, whatever came to it
/// since: the rest stays out of it, and the user knows. True: he does not go on.
pub fn declines_part(app: &mut App) -> bool {
    let t = app.tab();
    let n = t.sel.count();
    // (One row alone was clicked, not taken for the whole list.)
    let all = n > 1 && n == t.entries.len() || n > 0 && t.find.whole == Some(chosen(t));
    let Some(of) = cut(t).filter(|_| all) else { return false };
    let ask = format!("Vybráno je {} z {of} nalezených položek. Ostatní v seznamu nejsou a nic se s nimi nestane.\n\nPokračovat s vybranými?", thousands(n));
    #[cfg(test)]
    if let Some(n) = ASKED.get() {
        ASKED.set(Some(n + 1));
        return false;
    }
    if app.offscreen {
        app.fail(&ask);
        return true;
    }
    !crate::win::confirm(app, &ask)
}

/// A column header was clicked: sort the results in place, or pick the first ones anew when
/// there are more than the list holds.
pub fn resort(app: &mut App) {
    if beyond(app.tab()) {
        run(app);
        return;
    }
    // A copy: set_entries maps the old selection through the old list.
    let entries = crate::sieve::whole(app.tab()).clone();
    set_entries(app, entries);
}

/// Replaces the results, keeping the selection on the same paths (live updates).
fn set_entries(app: &mut App, mut entries: Vec<Entry>) {
    let folders_first = app.prefs.folders_first;
    // Hidden ones the index has left out already, where they were not wanted.
    entries.retain(|e| !fsys::left_out(e.attrs, true));
    if let Some(f) = crate::pick::filter_of(app) {
        entries.retain(|e| crate::pick::shows(&f, e));
    }
    known_sizes(&mut entries, Path::new(""));
    let t = app.tab_mut();
    let (own, n) = (chosen(t), t.sel.count());
    // (One row alone was clicked, not taken for the whole list.)
    let mut whole = t.find.listed && (t.find.whole == Some(own) || n > 1 && n == t.entries.len());
    if !t.by_rank {
        fsys::sort(&mut entries, t.sort, t.asc, folders_first);
    }
    let mut keep: HashSet<PathBuf> = t
        .sel
        .indices()
        .into_iter()
        .filter_map(|i| t.entries.get(i).and_then(|e| e.full.clone()))
        .collect();
    let listed = std::mem::replace(&mut t.find.listed, true);
    let was = t.sel.focus.filter(|_| listed);
    let mut focus = t.sel.focus.and_then(|i| t.entries.get(i)).and_then(|e| e.full.clone());
    let mut made: Vec<String> = Vec::new();
    t.find.expected.take_if(|x| x.1 != own || x.2.elapsed() >= crate::shell::SOON);
    if let Some((v, ..)) = &t.find.expected {
        let listed: HashSet<&PathBuf> = entries.iter().filter_map(|e| e.full.as_ref()).collect();
        let there: Vec<&PathBuf> = v.iter().filter(|p| listed.contains(p)).collect();
        if let Some(&first) = there.first() {
            if focus.as_ref().is_none_or(|f| !there.contains(&f)) {
                (focus, t.reveal_on_load) = (Some(first.clone()), true);
            }
            (keep, whole) = (there.iter().map(|&p| p.clone()).collect(), false);
            made = there.iter().filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned())).collect();
        }
        // (A walk brings them one after another.)
        if there.len() == v.len() {
            t.find.expected = None;
        }
    }
    t.entries = entries;
    made.iter().for_each(|n| crate::sieve::also(t, n));
    crate::sieve::narrow(t);
    crate::groups::apply(t, folders_first);
    t.icon_idx = vec![i32::MIN; t.entries.len()];
    t.sel = crate::sel::Selection::new(t.entries.len());
    let again: Vec<usize> = t
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.full.as_ref().is_some_and(|p| keep.contains(p)))
        .map(|(i, _)| i)
        .collect();
    if !again.is_empty() {
        t.sel.set_many(again, &[]);
    }
    if let Some(i) = focus.and_then(|p| t.entries.iter().position(|e| e.full.as_ref() == Some(&p))) {
        t.sel.focus = Some(i);
        t.sel.anchor = Some(i);
    }
    app.clamp_scroll();
    app.stay_near(was);
    let t = app.tab_mut();
    if t.sel.focus.is_some() || t.scroll != 0.0 {
        // The user is somewhere in these results already.
        t.back = None;
    } else if !walking(t) || t.back.as_ref().is_some_and(|b| b.find(&t.entries).is_some()) {
        app.come_back();
    }
    if std::mem::take(&mut app.tab_mut().reveal_on_load) {
        app.reveal_focus();
    }
    app.deselect_folded();
    still_chosen(app.tab_mut(), own);
    app.tab_mut().find.whole = whole.then_some(own);
    request_sizes(app);
    crate::trace::look(app);
}

/// Offscreen renders: the scope folder's own items, without index and thread.
fn run_listing(app: &mut App, text: &str, scope: Option<&Path>) {
    let mut hits = Vec::new();
    if let Some(dir) = scope {
        hits = fsys::list_dir(dir, app.prefs.show_hidden).unwrap_or_default();
        hits.iter_mut().for_each(|e| e.full = Some(dir.join(&e.name)));
        let q = parse_query(text);
        hits.retain(|e| !q.is_empty() && q.matches(&e.name, String::new, e.attrs, e.size, e.modified as i64));
    }
    set_entries(app, hits);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::View;
    use crate::shell::ops::{Fact, Report};

    /// The walk has folders open on the drive the link leads to.
    #[test]
    fn a_walk_behind_a_link_ends_with_its_drive() {
        let (_d, link) = crate::links::tests::elsewhere("walk");
        let mut app = App::new(Loc::Computer);
        let t = app.tab_mut();
        t.loc = Loc::Search { text: "x".into(), scope: Some(link.join("a")) };
        let token = CancelToken::new();
        t.find.running = Some(Running { token: token.clone(), generation: 1, walk: Some(Walk::default()) });
        stop_walk(t, r"M:\");
        assert!(!token.is_cancelled());
        stop_walk(t, r"N:\");
        assert!(token.is_cancelled());
    }

    /// Nobody walks a second time for what fm itself renamed: the hits lead where their files are now.
    #[test]
    fn what_a_walk_has_found_goes_with_the_folder() {
        let (mut app, d) = crate::panes::tests::real("find-follow");
        std::fs::create_dir_all(d.join(r"p\2024")).unwrap();
        ["x.txt", r"2024\f1.txt", r"2024\f2.txt"].iter().for_each(|n| std::fs::write(d.join("p").join(n), "faktura").unwrap());
        let search = Loc::Search { text: "obsah:faktura".into(), scope: Some(d.join("p")) };
        let found = || {
            let mut v = fsys::list_dir(&d.join("p"), false).unwrap();
            v.retain(|e| !e.is_dir);
            v.iter_mut().for_each(|e| e.full = Some(d.join("p").join(&e.name)));
            let sub = fsys::list_dir(&d.join(r"p\2024"), false).unwrap();
            v.extend(sub.into_iter().map(|e| Entry { full: Some(d.join(r"p\2024").join(&e.name)), ..e }));
            Some(Running { token: CancelToken::new(), generation: 7, walk: Some(Walk { found: v, progress: Progress { done: true, ..Default::default() }, fresh: true, ended: Some(std::time::Instant::now()), ..Default::default() }) })
        };
        let t = app.tab_mut();
        (t.loc, t.find.running) = (search.clone(), found());
        show_walk(&mut app);
        let rows = |app: &App| {
            let mut v: Vec<String> = app.tab().entries.iter().map(|e| e.full.as_ref().unwrap().strip_prefix(&d).unwrap().display().to_string()).collect();
            v.sort();
            v
        };
        let rename = |app: &mut App, from: &str, to: &str| crate::shell::rename(app, &d.join(from), to, |_, _, _, r| assert_eq!(r, Ok(())));
        assert_eq!(rows(&app), [r"p\2024\f1.txt", r"p\2024\f2.txt", r"p\x.txt"]);
        rename(&mut app, r"p\2024", "archiv");
        assert_eq!(rows(&app), [r"p\archiv\f1.txt", r"p\archiv\f2.txt", r"p\x.txt"]);
        // (Undo in this window searches again by itself, `select_back`.)
        rename(&mut app, r"p\archiv", "2024");
        assert_eq!(rows(&app), [r"p\2024\f1.txt", r"p\2024\f2.txt", r"p\x.txt"]);
        // Out of the searched folder.
        std::fs::rename(d.join(r"p\2024\f1.txt"), d.join(r"a\f1.txt")).unwrap();
        crate::follow::done(Some(&mut app), &Report::of(&[Fact::Moved(d.join(r"p\2024\f1.txt"), d.join(r"a\f1.txt"))]));
        crate::undo::refresh(&mut app);
        assert_eq!(rows(&app), [r"p\2024\f2.txt", r"p\x.txt"]);
        // In a column, and the searched folder itself: it is searched again where it is now.
        let t = app.tab_mut();
        (t.loc, t.view, t.find.running) = (Loc::Folder(d.join(r"p\2024")), View::Columns, found());
        t.cols_left = vec![crate::views::Pane::new("".into())];
        t.cols_left[0].place = Some(search);
        crate::follow::done(Some(&mut app), &Report::of(&[Fact::Moved(d.join("p"), d.join("q"))]));
        assert!(app.tab().find.running.is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A walk that is under way has the old paths of what it is still to read: it begins anew.
    #[test]
    fn a_walk_begins_anew_when_a_folder_in_it_is_renamed() {
        let (mut app, d) = crate::panes::tests::real("find-anew");
        std::fs::create_dir_all(d.join(r"p\2024")).unwrap();
        ["x.txt", r"2024\f.txt"].iter().for_each(|n| std::fs::write(d.join("p").join(n), "faktura").unwrap());
        let start = |app: &mut App| {
            let token = CancelToken::new();
            let x = Entry { full: Some(d.join(r"p\x.txt")), ..fsys::entry_of(&d.join(r"p\x.txt")).unwrap() };
            let t = app.tab_mut();
            t.loc = Loc::Search { text: "obsah:faktura".into(), scope: Some(d.join("p")) };
            t.find.running = Some(Running { token: token.clone(), generation: 7, walk: Some(Walk { found: vec![x], ..Default::default() }) });
            token
        };
        let rename = |app: &mut App, from: &str, to: &str| crate::shell::rename(app, &d.join(from), to, |_, _, _, r| assert_eq!(r, Ok(())));
        let token = start(&mut app);
        rename(&mut app, r"p\2024", "archiv");
        assert!(token.is_cancelled(), "the renamed folder is never searched");
        // One file: what was found goes along, and the walk goes on.
        let token = start(&mut app);
        rename(&mut app, r"p\x.txt", "y.txt");
        assert!(!token.is_cancelled());
        assert_eq!(app.tab().find.running.as_ref().unwrap().walk.as_ref().unwrap().found[0].name, "y.txt");
        rename(&mut app, r"p\y.txt", "x.txt");
        // Its last word may come before that of the operation: only what was over before that one began counts.
        for (over_before, stays) in [(true, true), (false, false)] {
            let token = start(&mut app);
            let earlier = std::time::Instant::now();
            std::thread::sleep(std::time::Duration::from_millis(5));
            let w = app.tab_mut().find.running.as_mut().unwrap().walk.as_mut().unwrap();
            (w.progress.done, w.ended) = (true, Some(std::time::Instant::now()));
            std::thread::sleep(std::time::Duration::from_millis(5));
            let began = if over_before { std::time::Instant::now() } else { earlier };
            crate::follow::done(Some(&mut app), &Report { began: Some(began), folders: [d.join(r"p\archiv")].into(), ..Report::of(&[Fact::Moved(d.join(r"p\2024"), d.join(r"p\archiv"))]) });
            assert_eq!(token.is_cancelled(), !stays);
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The index hears of a rename a moment after fm has made it, and until then a search there waits. What
    /// it never hears of is walked.
    #[test]
    fn a_search_in_a_renamed_folder_waits_for_the_index() {
        let d = std::env::temp_dir().join(format!("fm-find-heard-{}", std::process::id()));
        std::fs::create_dir_all(d.join(r"disk\data")).unwrap();
        std::fs::write(d.join(r"disk\data\smlouva.txt"), "x").unwrap();
        let disk = d.join("disk");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let heard = move |e| if matches!(e, Event::Ready { .. }) { _ = tx.lock().unwrap().send(()) };
        let svc = Arc::new(Service::start(vec![disk.to_string_lossy().into_owned()], d.join("data"), Box::new(heard)));
        rx.recv_timeout(std::time::Duration::from_secs(300)).expect("the index is ready");
        let letter = disk.to_string_lossy().chars().next().unwrap();
        // It is deaf from here on.
        assert!(svc.release(letter, std::time::Duration::from_secs(300)));
        let token = CancelToken::new();
        let find = |svc: &Arc<Service>, dir: &Path, token: &CancelToken| {
            let at = dir.to_string_lossy().into_owned();
            index_of(svc.clone(), Some(dir), token, |s| s.find("smlouva", Some(&at), false, 10, None, token)).map(|f| (f.covered, f.total))
        };
        std::fs::rename(disk.join("data"), disk.join("data1")).unwrap();
        assert_eq!(find(&svc, &disk.join("data1"), &token), Some((false, 0)));
        std::fs::rename(disk.join("data1"), disk.join("data2")).unwrap();
        crate::usage::changed(&crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::Moved(disk.join("data1"), disk.join("data2"))], ..Default::default() });
        let (s, at) = (svc.clone(), disk.join("data2"));
        let t = std::thread::spawn(move || find(&s, &at, &CancelToken::new()));
        std::thread::sleep(std::time::Duration::from_millis(300));
        svc.resume(letter);
        assert_eq!(t.join().unwrap(), Some((true, 1)));
        // It will never know what is not on its disk or is left out, nor what is gone.
        let asked = |dir: PathBuf| {
            let (at, n) = (dir.to_string_lossy().into_owned(), std::cell::Cell::new(0));
            crate::usage::changed(&crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::NewDir(dir.clone())], ..Default::default() });
            let found = index_of(svc.clone(), Some(&dir), &token, |s| {
                n.set(n.get() + 1);
                s.find("smlouva", Some(&at), false, 10, None, &token)
            });
            (found.map(|f| f.covered), n.get())
        };
        std::fs::create_dir_all(d.join("flash")).unwrap();
        std::fs::create_dir_all(disk.join(r"node_modules\m")).unwrap();
        assert_eq!([d.join("flash"), disk.join(r"node_modules\m"), disk.join("pryc")].map(asked), [(Some(false), 1); 3]);
        // Typed on: nobody waits.
        assert!(svc.release(letter, std::time::Duration::from_secs(300)));
        std::fs::create_dir(disk.join("neni")).unwrap();
        crate::usage::changed(&crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::NewDir(disk.join("neni"))], ..Default::default() });
        token.cancel();
        assert_eq!(find(&svc, &disk.join("neni"), &token), None);
        Arc::into_inner(svc).unwrap().stop();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_answer_goes_to_the_pane_that_searched() {
        let (mut app, d) = crate::panes::tests::real("find");
        for (k, generation) in [(0, u64::MAX - 1), (1, u64::MAX)] {
            let t = &mut app.tabs[k];
            t.loc = Loc::Search { text: "x".into(), scope: None };
            (t.entries, t.sel) = (Vec::new(), crate::sel::Selection::new(0));
            t.find.running = Some(Running { token: CancelToken::new(), generation, walk: None });
        }
        app.relayout();
        let rows = |app: &App| [0, 1].map(|k| (app.tabs[k].entries.len(), app.tabs[k].find.rest));
        let hit = |p: &str| fm_index::win::service::Hit { path: p.into(), name: p[3..].into(), is_dir: false, size: 1, mtime: 1, attrs: 0x20 };
        let found = Found { hits: vec![hit(r"X:\1"), hit(r"X:\2")], total: 7, covered: true };
        take(&mut app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), Vec::new()) }));
        assert_eq!((rows(&app), app.cur), ([(0, 0), (2, 5)], 0));
        // From a walk, under a press: the other pane waits as well, and has it once it is over.
        let e = fsys::list_dir(&d.join("a"), false).unwrap();
        app.pressed = crate::app::Hit::Row(0);
        take(&mut app, &mut Some(Reply { generation: u64::MAX, kind: Results::Walk(e, Progress { done: true, ..Default::default() }) }));
        assert_eq!(rows(&app), [(0, 0), (2, 5)]);
        app.pressed = crate::app::Hit::None;
        app.flush_deferred();
        assert_eq!(rows(&app), [(0, 0), (3, 0)]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn both_panes_take_the_sizes_of_their_folders() {
        let (mut app, d) = crate::panes::tests::real("sizes");
        for n in ["x", "y"] {
            std::fs::create_dir_all(d.join("a").join(n)).unwrap();
        }
        crate::panes::open(&mut app, folder(&d.join("a").to_string_lossy()));
        app.tabs[1].sort = fsys::SortKey::Size;
        crate::panes::each_shown(&mut app, |a| a.reload(None));
        let r = Sizes { loc: app.tab().loc.clone(), paths: vec![d.join("a").join("x"), d.join("a").join("y")], sizes: vec![Some(5), Some(3)] };
        sizes_message(&mut app, LPARAM(Box::into_raw(Box::new(r)) as isize));
        let top = |app: &App| [0, 1].map(|k| app.tabs[k].entries.iter().take(2).map(|e| (e.name.clone(), e.size)).collect::<Vec<_>>());
        let (x, y) = (("x".to_string(), 5), ("y".to_string(), 3));
        // By name, and by size, smallest first or largest first as that column starts.
        let [by_name, by_size] = top(&app);
        assert_eq!(by_name, [x.clone(), y.clone()]);
        assert_eq!(by_size, if app.tabs[1].asc { [y, x] } else { [x, y] });
        assert!(!app.tabs[1].resort_pending);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn folder(p: &str) -> Loc {
        Loc::Folder(PathBuf::from(p))
    }

    fn query(app: &App) -> Option<(&str, Option<&Path>)> {
        match &app.tab().loc {
            Loc::Search { text, scope } => Some((text, scope.as_deref())),
            _ => None,
        }
    }

    #[test]
    fn each_tab_goes_back_to_where_its_own_search_began() {
        let mut app = App::new(folder(r"X:\start"));
        app.go(folder(r"X:\a"));
        app.new_tab(folder(r"X:\b"));
        // Letter by letter is one step for Back, however much was typed.
        for s in ["f", "fa", "fak"] {
            typed(&mut app, s);
        }
        app.switch_tab(0);
        typed(&mut app, "x");
        typed(&mut app, "xy");
        assert_eq!(query(&app).unwrap().0, "xy");
        assert_eq!(pills(&app)[1].1, "„a“");
        app.switch_tab(1);
        assert_eq!(pills(&app)[1].1, "„b“");
        leave(&mut app);
        assert_eq!(app.tab().loc, folder(r"X:\b"));
        app.switch_tab(0);
        app.back();
        assert_eq!(app.tab().loc, folder(r"X:\a"));
        // The results are one step forward, and know where they came from.
        app.forward();
        assert_eq!(query(&app).unwrap().0, "xy");
        assert_eq!(app.tab().find.from, Some(folder(r"X:\a")));
        typed(&mut app, "");
        assert_eq!(app.tab().loc, folder(r"X:\a"));
        app.back();
        assert_eq!(app.tab().loc, folder(r"X:\start"));
    }

    #[test]
    fn a_search_from_a_result_has_its_own_beginning() {
        let mut app = App::new(folder(r"X:\a"));
        typed(&mut app, "one");
        app.go(folder(r"X:\a\found"));
        typed(&mut app, "two");
        leave(&mut app);
        assert_eq!(app.tab().loc, folder(r"X:\a\found"));
        app.back();
        assert_eq!(query(&app).unwrap().0, "one");
        leave(&mut app);
        assert_eq!(app.tab().loc, folder(r"X:\a"));
        // A saved search of a folder ends in that folder.
        app.open_search("two".into(), Some(r"X:\saved".into()));
        leave(&mut app);
        assert_eq!(app.tab().loc, folder(r"X:\saved"));
        // One opened in a new tab knows where it was opened.
        app.new_tab(Loc::Search { text: "x".into(), scope: None });
        assert_eq!(pills(&app)[1].1, "„saved“");
    }

    #[test]
    fn scope_pills_change_the_search() {
        let mut app = App::new(folder(r"X:\a"));
        app.offscreen = true;
        // Not on an indexed drive: the folder itself, not a computer that has no such files.
        typed(&mut app, "faktura 2026");
        assert_eq!(query(&app), Some(("faktura 2026", Some(Path::new(r"X:\a")))));
        pick_pill(&mut app, 0);
        assert_eq!(query(&app), Some(("faktura 2026", None)));
        pick_pill(&mut app, 2);
        assert_eq!(query(&app), Some(("obsah:\"faktura 2026\"", Some(Path::new(r"X:\a")))));
        assert_eq!(pills(&app).iter().map(|p| p.2).collect::<Vec<_>>(), [false, false, true, false]);
        pick_pill(&mut app, 1);
        assert_eq!(query(&app), Some(("faktura 2026", Some(Path::new(r"X:\a")))));
        // Contents typed by hand have to have a folder.
        pick_pill(&mut app, 0);
        typed(&mut app, "obsah:x");
        assert_eq!(query(&app), Some(("obsah:x", Some(Path::new(r"X:\a")))));
    }

    #[test]
    fn a_place_without_a_folder_is_narrowed_in_place() {
        let mut app = App::new(folder(r"X:\a"));
        app.offscreen = true;
        app.go(Loc::Tag(0));
        let file = |p: &str| Entry { name: p.rsplit('\\').next().unwrap().into(), is_dir: false, size: 1, modified: 0, created: 0, attrs: 0, full: Some(p.into()), shell: None, origin: None, sized: false, label: None };
        app.tab_mut().entries = vec![file(r"X:\q\plán.txt"), file(r"X:\w\rozpočet.xlsx"), file(r"X:\e\Plány.docx")];
        let names = |app: &App| app.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        typed(&mut app, "plan");
        assert_eq!(names(&app), ["plán.txt", "Plány.docx"]);
        typed(&mut app, "plan *.txt");
        assert_eq!(names(&app), ["plán.txt"]);
        assert!(on(app.tab()) && app.lay.scope.is_some());
        assert_eq!(app.tab().loc, Loc::Tag(0));
        // The whole computer, and Back to the place with everything in it.
        pick_pill(&mut app, 0);
        assert_eq!(query(&app), Some(("plan *.txt", None)));
        leave(&mut app);
        assert!(app.tab().loc == Loc::Tag(0) && !on(app.tab()));
        // Leaving a narrowed place forgets the text.
        app.tab_mut().entries = vec![file(r"X:\q\plán.txt")];
        typed(&mut app, "nic");
        assert!(names(&app).is_empty());
        typed(&mut app, "");
        assert_eq!(names(&app), ["plán.txt"]);
        typed(&mut app, "nic");
        app.back();
        assert!(!on(app.tab()));
        app.tab_mut().view = View::List;
    }

    /// Results usually come before any of them has the keyboard; the one the user went to may then
    /// be the first to disappear.
    #[test]
    fn the_first_result_that_disappears_leaves_the_keyboard_next_to_it() {
        let mut app = App::new(folder(r"X:\a"));
        app.offscreen = true;
        app.tab_mut().loc = Loc::Search { text: "soubor".into(), scope: None };
        app.tab_mut().find = Find::default();
        let file = |k: usize| Entry { name: format!("soubor{k:02}"), is_dir: false, size: 1, modified: 0, created: 0, attrs: 0, full: Some(format!(r"X:\a\soubor{k:02}").into()), shell: None, origin: None, sized: false, label: None };
        let all = |gone: &[usize]| (0..20).filter(|k| !gone.contains(k)).map(file).collect::<Vec<_>>();
        set_entries(&mut app, all(&[]));
        assert_eq!(app.tab().sel.focus, None);
        app.tab_mut().sel.select_only(10);
        set_entries(&mut app, all(&[10]));
        assert_eq!(app.tab().focused_name().as_deref(), Some("soubor11"));
        set_entries(&mut app, all(&[10, 11]));
        assert_eq!(app.tab().focused_name().as_deref(), Some("soubor12"));
    }

    /// In Columns a folder that was found opens beside the hits, while the search goes on.
    #[test]
    fn what_a_search_finds_never_replaces_the_rows_of_an_open_folder() {
        let (mut app, d) = crate::panes::tests::real("walkcol");
        let hit = |n: &str| Entry { is_dir: true, full: Some(d.join(n)), ..crate::app::tests::test_entry(n) };
        let search = |app: &mut App, generation, walk| {
            let t = app.tab_mut();
            (t.view, t.loc) = (View::Columns, Loc::Search { text: "a".into(), scope: Some(d.clone()) });
            t.find.running = Some(Running { token: CancelToken::new(), generation, walk });
        };
        let came = |app: &mut App, v: Vec<Entry>, done| take(app, &mut Some(Reply { generation: u64::MAX, kind: Results::Walk(v, Progress { done, ..Default::default() }) }));
        let rows = |app: &App| app.tab().entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let into_a = |app: &mut App| {
            let k = app.tab().entries.iter().position(|e| e.name == "a").unwrap();
            app.tab_mut().sel.select_only(k);
            crate::views::sync_columns(app);
            assert!(crate::views::column_right(app, true));
            assert_eq!(app.tab().loc, Loc::Folder(d.join("a")));
        };
        search(&mut app, u64::MAX, Some(Walk::default()));
        came(&mut app, vec![hit("a")], false);
        into_a(&mut app);
        came(&mut app, vec![hit("b"), hit("c")], false);
        assert_eq!(rows(&app), ["a0.txt", "a1.txt", "a2.txt"]);
        // Shown again after another tab: the folder is listed, the search is not in its place.
        std::fs::remove_file(d.join("a/a0.txt")).unwrap();
        app.bring_up();
        assert_eq!(rows(&app), ["a1.txt", "a2.txt"]);
        came(&mut app, Vec::new(), true);
        // "c" was never there; fm finds that out after an operation.
        after_operation(&mut app);
        assert_eq!(rows(&app), ["a1.txt", "a2.txt"]);
        assert!(crate::views::column_left(&mut app));
        assert_eq!((rows(&app), app.tab().focused_name().as_deref()), (["a", "b"].map(String::from).to_vec(), Some("a")));
        assert_eq!(app.tab().find.running.as_ref().unwrap().generation, u64::MAX, "not walked again");
        // The answer of the index comes too late for the same reason.
        into_a(&mut app);
        app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: u64::MAX, walk: None });
        let found = Found { hits: vec![fm_index::win::service::Hit { path: r"X:\1".into(), name: "1".into(), is_dir: false, size: 1, mtime: 1, attrs: 0x20 }], total: 1, covered: true };
        take(&mut app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), Vec::new()) }));
        assert_eq!(rows(&app), ["a1.txt", "a2.txt"]);
        // It is asked again on the way back.
        assert!(crate::views::column_left(&mut app));
        assert_eq!(rows(&app), ["a"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What the field does in the places to come: „Domů“ searches the computer, like "Tento počítač".
    #[test]
    fn places_to_come_are_narrowed_or_searched_from() {
        let mut app = App::new(Loc::Home);
        app.offscreen = true;
        assert!(!narrows(&Loc::Home) && default_scope(&app, &Loc::Home).is_none());
        for loc in [Loc::Shelf, Loc::Duplicates(r"X:\".into())] {
            app.go(loc.clone());
            app.tab_mut().entries = ["b", "ab", "c"].map(|n| Entry { name: n.into(), full: Some(format!(r"X:\{n}").into()), ..crate::app::tests::test_entry(n) }).to_vec();
            typed(&mut app, "b");
            assert_eq!((app.tab().entries.len(), &app.tab().loc), (2, &loc));
        }
    }

    #[test]
    fn a_walk_ends_when_its_drive_is_removed() {
        let mut t = Tab::new(Loc::Search { text: "a".into(), scope: Some(r"X:\a".into()) }, View::List);
        let token = CancelToken::new();
        t.find.running = Some(Running { token: token.clone(), generation: 99, walk: Some(Walk::default()) });
        // A folder that was found is open beside it.
        let search = std::mem::replace(&mut t.loc, Loc::Folder(r"X:\a\b".into()));
        t.cols_left.push(crate::views::Pane::new("".into()));
        t.cols_left[0].place = Some(search);
        stop_walk(&mut t, r"Y:\");
        assert!(walking(&t) && !token.is_cancelled());
        stop_walk(&mut t, r"X:\");
        assert!(!walking(&t) && token.is_cancelled());
        assert_ne!(t.find.running.as_ref().unwrap().generation, 99, "late reports are not taken");
    }

    #[test]
    fn a_dear_search_runs_again_less_often() {
        let ms = std::time::Duration::from_millis;
        assert_eq!([0, 30, 200, 60_000].map(|n| rerun_after(ms(n))), [500, 500, 2000, 10_000]);
        // Kinds sort by their names, not by the extension.
        assert_eq!(kind_key("a.JPG", false), kind_key("b.jpg", false));
        assert_ne!(kind_key("a", true), kind_key("a", false));
    }

    #[test]
    fn numbers_and_cut_lists_read_as_czech() {
        assert_eq!(thousands(48_312), "48\u{a0}312");
        assert_eq!(thousands(1_234_567), "1\u{a0}234\u{a0}567");
        assert_eq!(thousands(999), "999");
        let mut t = Tab::new(Loc::Search { text: "a".into(), scope: None }, View::List);
        t.entries = vec![Entry { name: "a".into(), is_dir: false, size: 0, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None }; LIMIT];
        assert_eq!(cut(&t), None);
        t.find.rest = 38_312;
        assert_eq!(cut(&t).unwrap(), "48\u{a0}312");
        // Every answer of the index hides protected files: that does not make the list whole.
        t.entries.pop();
        assert!(cut(&t).is_some());
        t.find.running = Some(Running { token: CancelToken::new(), generation: 1, walk: Some(Walk { progress: Progress { cut: true, done: true, ..Default::default() }, ..Default::default() }) });
        assert_eq!(cut(&t).unwrap(), "více");
    }

    /// All of a list that is a part of what was found: nothing is done with it as if it were everything.
    #[test]
    fn what_is_done_with_a_cut_list_asks_first() {
        let (mut app, d) = crate::panes::tests::real("find-part");
        let search = |app: &mut App, rest: usize| {
            let t = app.tab_mut();
            t.loc = Loc::Search { text: "txt".into(), scope: None };
            t.find.running = Some(Running { token: CancelToken::new(), generation: u64::MAX, walk: None });
            let hits: Vec<_> = ["a1.txt", "a2.txt"].iter().map(|n| fm_index::win::service::Hit { path: d.join("a").join(n).to_string_lossy().into_owned(), name: n.to_string(), is_dir: false, size: 1, mtime: 1, attrs: 0x20 }).collect();
            let found = Found { total: hits.len() + rest, hits, covered: true };
            take(app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), Vec::new()) }));
        };
        search(&mut app, 600);
        app.tab_mut().sel.select_all();
        assert!(crate::paint::status_text(&app, app.cur).starts_with("Vybráno 2 z 602"));
        let doors: [(&str, fn(&mut App)); 9] = [
            ("delete", |a| crate::shell::delete(a, true)),
            ("rename", crate::win::begin_rename),
            ("copy", |a| crate::shell::verb_on_selection(a, "copy")),
            ("pack", crate::archive::pack),
            ("beside", |a| crate::panes::send(a, false)),
            ("shelf", crate::shelf::add_selection),
            ("tag", |a| crate::shell::toggle_tag(a, 0)),
            ("duplicate", crate::shell::duplicate),
            ("properties", crate::shell::properties),
        ];
        for (name, door) in doors {
            app.status_note = None;
            door(&mut app);
            assert!(app.status_note.as_ref().is_some_and(|n| n.text.starts_with("Vybráno je 2 z 602 nalezených")), "{name}: {:?}", app.status_note.as_ref().map(|n| &n.text));
        }
        assert!(d.join(r"a\a1.txt").exists() && app.batch.is_none());
        // A part the user picked himself, and a list with everything in it.
        app.tab_mut().sel.select_only(0);
        assert!(!declines_part(&mut app));
        search(&mut app, 0);
        app.tab_mut().sel.select_all();
        assert!(!declines_part(&mut app) && crate::paint::status_text(&app, app.cur).starts_with("Vybráno 2 z 2"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Something changes on the disk between Ctrl+A and Delete: the user still means everything.
    #[test]
    fn everything_stays_everything_when_the_list_changes() {
        let (mut app, d) = crate::panes::tests::real("find-part-live");
        let answer = |app: &mut App, names: &[&str]| {
            app.tab_mut().loc = Loc::Search { text: "txt".into(), scope: None };
            index_answers(app, &d.join("a"), names, 600);
        };
        answer(&mut app, &["a0.txt", "a1.txt", "a2.txt"]);
        app.tab_mut().sel.select_all();
        // One more takes a place among the first ones, twice, and the folders' sizes come.
        answer(&mut app, &["a.txt", "a0.txt", "a1.txt"]);
        app.tab_mut().resort(true);
        answer(&mut app, &["a.txt", "a.0.txt", "a0.txt"]);
        assert_eq!(app.tab().sel.count(), 1);
        assert!(declines_part(&mut app), "a part of them is all that is left");
        assert!(app.status_note.as_ref().unwrap().text.starts_with("Vybráno je 1 z 603 nalezených"));
        // One row alone is no whole list (a filter in the header has left it).
        answer(&mut app, &["a0.txt"]);
        app.tab_mut().sel.clear();
        app.tab_mut().sel.select_only(0);
        assert!(!declines_part(&mut app));
        // The user picks some himself.
        app.tab_mut().sel.select_only(0);
        answer(&mut app, &["a.0.txt", "a0.txt", "a1.txt"]);
        assert!(!declines_part(&mut app));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_cut_list_asks_once() {
        let (mut app, d) = crate::panes::tests::real("find-part-once");
        app.tab_mut().loc = Loc::Search { text: "txt".into(), scope: None };
        index_answers(&mut app, &d.join("a"), &["a1.txt", "a2.txt"], 600);
        app.tab_mut().sel.select_all();
        for (name, door) in [("rename", crate::win::begin_rename as fn(&mut App)), ("shortcut", |a| {
            // As the item menu does it.
            let paths = a.tab().selected_paths();
            if !crate::shell::own_verb(a, "link", &paths) {
                declines_part(a);
            }
        })] {
            ASKED.set(Some(0));
            door(&mut app);
            assert_eq!(ASKED.take(), Some(1), "{name}");
            app.batch = None;
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn index_answers(app: &mut App, dir: &Path, names: &[&str], rest: usize) {
        app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: u64::MAX, walk: None });
        let hits: Vec<_> = names.iter().map(|n| fm_index::win::service::Hit { path: dir.join(n).to_string_lossy().into_owned(), name: n.to_string(), is_dir: false, size: 1, mtime: 1, attrs: 0x20 }).collect();
        let found = Found { total: hits.len() + rest, hits, covered: true };
        take(app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), Vec::new()) }));
    }

    /// The command takes its time. What the user selects meanwhile is his, the live results are not.
    #[test]
    fn what_a_command_brings_does_not_take_the_selection_made_meanwhile() {
        let (mut app, d) = crate::panes::tests::real("find-meanwhile");
        let a = d.join("a");
        let picked = |app: &App| app.tab().selected_paths().iter().map(|p| crate::shell::ops::name(p)).collect::<Vec<_>>();
        for (moves, then) in [(true, ["b.txt"]), (false, ["a - kopie.txt"])] {
            app.tab_mut().loc = Loc::Search { text: "txt".into(), scope: None };
            index_answers(&mut app, &a, &["a.txt", "b.txt"], 0);
            app.tab_mut().sel.select_only(0);
            let (since, was) = (std::time::Instant::now(), chosen(app.tab()));
            index_answers(&mut app, &a, &["a.txt", "b.txt", "c.txt"], 0);
            if moves {
                app.tab_mut().sel.select_only(1);
            }
            expect(&mut app, vec![a.join("a - kopie.txt")], since, was);
            index_answers(&mut app, &a, &["a - kopie.txt", "a.txt", "b.txt", "c.txt"], 0);
            assert_eq!(picked(&app), then);
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The next Delete is about all that came back, not about those that were listed first.
    #[test]
    fn what_comes_back_in_parts_is_selected_whole() {
        let (mut app, d) = crate::panes::tests::real("find-parts");
        let a = d.join("a");
        let count = |app: &App| (app.tab().sel.count(), app.tab().focused_name().unwrap());
        app.tab_mut().loc = Loc::Search { text: "txt".into(), scope: None };
        index_answers(&mut app, &a, &["x.txt"], 0);
        let was = chosen(app.tab());
        expect(&mut app, ["a0.txt", "a1.txt", "a2.txt"].map(|n| a.join(n)).to_vec(), std::time::Instant::now(), was);
        index_answers(&mut app, &a, &["a1.txt", "x.txt"], 0);
        assert_eq!(count(&app), (1, "a1.txt".into()));
        index_answers(&mut app, &a, &["a0.txt", "a1.txt", "x.txt"], 0);
        assert_eq!(count(&app), (2, "a1.txt".into()));
        // Once the user has picked something, that is it.
        app.tab_mut().sel.select_only(2);
        index_answers(&mut app, &a, &["a0.txt", "a1.txt", "a2.txt", "x.txt"], 0);
        assert_eq!(count(&app), (1, "x.txt".into()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Inside files nothing but the walk finds a copy.
    #[test]
    fn a_copy_beside_a_walked_file_is_listed() {
        let (mut app, d) = crate::panes::tests::real("find-walked-copy");
        let p = |n: &str| d.join("a").join(n);
        ["a0.txt", "a1.txt"].iter().for_each(|n| std::fs::write(p(n), if *n == "a0.txt" { "faktura" } else { "nic" }).unwrap());
        app.tab_mut().loc = Loc::Search { text: "obsah:faktura".into(), scope: Some(d.join("a")) };
        app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: 7, walk: Some(Walk::default()) });
        let hit = Entry { full: Some(p("a0.txt")), ..fsys::entry_of(&p("a0.txt")).unwrap() };
        take(&mut app, &mut Some(Reply { generation: 7, kind: Results::Walk(vec![hit], Progress { done: true, ..Default::default() }) }));
        app.tab_mut().sel.select_all();
        crate::shell::duplicate(&mut app);
        assert!(p("a0 - kopie.txt").exists());
        assert_eq!(app.tab().selected_paths(), [p("a0 - kopie.txt")]);
        app.tab_mut().sel.select_all();
        assert_eq!(app.tab().sel.count(), 2);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Contents are looked for in a folder only; that does not take the whole computer from the next name.
    #[test]
    fn the_whole_computer_comes_back_after_contents() {
        let (mut app, d) = crate::panes::tests::real("find-scope");
        let scope = |app: &App| if let Loc::Search { scope, .. } = &app.tab().loc { scope.clone() } else { panic!() };
        // (Outside the index a search begins in the folder.)
        typed(&mut app, "faktura");
        let whole = pills(&app).iter().position(|p| p.0 == Pill::Computer).unwrap();
        pick_pill(&mut app, whole);
        assert_eq!(scope(&app), None);
        for text in ["obsah:zluty", "obsah:zlutý kůň"] {
            typed(&mut app, text);
            assert_eq!(scope(&app), Some(d.join("a")));
        }
        typed(&mut app, "faktura");
        assert_eq!(scope(&app), None);
        // The folder picked by hand meanwhile stays.
        typed(&mut app, "obsah:zluty");
        let here = pills(&app).iter().position(|p| p.0 == Pill::Here).unwrap();
        pick_pill(&mut app, here);
        typed(&mut app, "faktura");
        assert_eq!(scope(&app), Some(d.join("a")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What undo brought back is selected once the search lists it, unless the user is elsewhere by then.
    #[test]
    fn what_came_back_is_selected_in_the_results() {
        let (mut app, d) = crate::panes::tests::real("find-back");
        let answer = |app: &mut App, names: &[&str]| {
            app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: u64::MAX, walk: None });
            let hits: Vec<_> = names.iter().map(|n| fm_index::win::service::Hit { path: d.join("a").join(n).to_string_lossy().into_owned(), name: n.to_string(), is_dir: false, size: 1, mtime: 1, attrs: 0x20 }).collect();
            let found = Found { total: hits.len(), hits, covered: true };
            take(app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), Vec::new()) }));
        };
        let picked = |app: &App| app.tab().selected_paths().iter().map(|p| crate::shell::ops::name(p)).collect::<Vec<_>>();
        let undone = |app: &mut App| {
            let was = chosen(app.tab());
            crate::undo::select_back(Some(app), &Report::of(&[Fact::Moved(d.join(r"a\x.txt"), d.join(r"a\a1.txt"))]), std::time::Instant::now(), was);
        };
        for elsewhere in [false, true] {
            app.tab_mut().loc = Loc::Search { text: "a".into(), scope: None };
            answer(&mut app, &["a2.txt", "x.txt"]);
            app.tab_mut().sel.select_only(1);
            undone(&mut app);
            // The index has yet to hear of it.
            answer(&mut app, &["a2.txt"]);
            assert!(picked(&app).is_empty());
            if elsewhere {
                app.tab_mut().sel.select_only(0);
            }
            answer(&mut app, &["a1.txt", "a2.txt"]);
            assert_eq!((picked(&app), app.tab().focused_name().unwrap()), if elsewhere { (vec!["a2.txt".to_string()], "a2.txt".to_string()) } else { (vec!["a1.txt".into()], "a1.txt".into()) });
        }
        // Brought back, but never listed: a search made later is not about it.
        app.tab_mut().find.expected = Some((vec![d.join(r"a\a1.txt")], app.tab().sel.rev(), std::time::Instant::now() - crate::shell::SOON));
        answer(&mut app, &["a1.txt", "a2.txt"]);
        assert_eq!(picked(&app), ["a2.txt"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[ignore = "a measurement"]
    fn how_long_many_hits_take() {
        let (mut app, d) = crate::panes::tests::real("find-many");
        crate::panes::toggle(&mut app);
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let g = crate::gfx::Gfx::new().unwrap();
        let memory = || unsafe {
            let mut m = windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS::default();
            _ = windows::Win32::System::ProcessStatus::K32GetProcessMemoryInfo(windows::Win32::System::Threading::GetCurrentProcess(), &mut m, size_of_val(&m) as u32);
            m.PagefileUsage >> 20
        };
        for by_rank in [true, false] {
            for n in [2_000, 10_000, 50_000, 100_000] {
                app.tab_mut().loc = Loc::Search { text: "x".into(), scope: None };
                app.tab_mut().by_rank = by_rank;
                let hits = |g: usize| (0..n).map(|i| fm_index::win::service::Hit { path: format!(r"C:\Users\nekdo\Dokumenty\slozka {}\faktura-{:06}-{g}.pdf", i % 97, i * 7919 % 100_003), name: format!("faktura-{:06}-{g}.pdf", i * 7919 % 100_003), is_dir: false, size: i as u64, mtime: i as i64, attrs: 0x20 }).collect();
                let mut ms = Vec::new();
                for (g, all) in [(0, false), (0, false), (1, false), (1, true), (1, true)] {
                    app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: u64::MAX, walk: None });
                    if all {
                        app.tab_mut().sel.select_all();
                    }
                    let found = Found { hits: hits(g), total: n, covered: true };
                    let t = std::time::Instant::now();
                    take(&mut app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), Vec::new()) }));
                    ms.push(t.elapsed().as_micros() as f64 / 1000.0);
                }
                let t = std::time::Instant::now();
                let line = crate::paint::status_text(&app, app.cur);
                let status = t.elapsed();
                app.tab_mut().sel.clear();
                let mut paint = || {
                    let mut took = std::time::Duration::ZERO;
                    g.render_png(&d.join("x.png"), 1100.0, 700.0, 1.0, |c| {
                        let t = std::time::Instant::now();
                        crate::paint::paint(&mut app, c);
                        took = t.elapsed();
                    }).unwrap();
                    took
                };
                println!("first paint {:.1?}, next {:.1?}", paint(), paint());
                println!("rank {by_rank} {n}: take {ms:.1?} ms, status all {:.1} ms ({line}), memory {} MB", status.as_micros() as f64 / 1000.0, memory());
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
