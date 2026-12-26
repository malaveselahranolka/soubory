//! "Co zabírá místo": the direct children of a drive or folder with everything below them, the
//! biggest first, or the biggest files anywhere below. The numbers come from the index; folders it
//! leaves out (node_modules, WinSxS) and places it does not cover (USB sticks, network folders) are
//! walked here. A worker measures and hands over whole states of the overview ([`News`]); the tab
//! shows the newest one as an ordinary list through `App::reload`.
use crate::app::{App, Loc, Tab};
use crate::fsys::{self, Entry};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::overlay::LINK;
use crate::search::thousands;
use crate::theme::{Color, Mode, Theme};
use fm_index::usage::{Big, Counting, Sum, Usage, sort_big};
use fm_index::win::service::{Answer, Service};
use fm_index::win::walker::{DirEntryRef, DirSource, RootInfo, WalkBatch, WalkOptions, Win32DirSource, unique_ids, walk_with_source_streaming};
use fm_index::{CancelToken, Index};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::core::PCWSTR;

/// The biggest files shown.
const TOP: usize = 200;
/// The index is asked again at most this often: something on the disk changes all the time.
const REFRESH: Duration = Duration::from_secs(5);
/// A walk repaints the list at most this often.
const SEND_EVERY: Duration = Duration::from_secs(1);
/// A walk that got no further for this long: the bar says that the disk does not answer.
const SILENT: Duration = Duration::from_secs(5);
/// What a skipped folder held is believed for this long (nothing reports changes in it).
const REMEMBER: Duration = Duration::from_secs(600);

// ---- what a tab knows -----------------------------------------------------------------------------

/// A tab's overview. Empty in every other place.
#[derive(Default)]
pub struct State {
    job: Option<Job>,
    news: Option<News>,
    /// What the rows are about, by path.
    marks: HashMap<PathBuf, (Is, Sum)>,
    /// The user ended the measuring: only F5 starts it again.
    stopped: bool,
    /// When the last question to the index began or ended.
    asked: Option<Instant>,
    /// fm changed something itself: the next look at the index does not wait for [`REFRESH`].
    due: bool,
    /// When a place without live updates was measured, "14:05".
    at: Option<String>,
    /// [`demo`]: taken on the drive, whatever the real one says.
    taken: Option<u64>,
}

/// The worker under way. Dropped (left, closed, stopped, measured again), it ends.
struct Job {
    s: Arc<Shared>,
    /// The window its news goes to; the tab may have moved to another one.
    hwnd: isize,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.s.stop.store(true, Ordering::Relaxed);
        self.s.token.cancel();
    }
}

struct Shared {
    slot: Mutex<Slot>,
    stop: AtomicBool,
    token: CancelToken,
    /// Something changed: the index is asked again, `due` at once, else when its time comes.
    again: AtomicBool,
    due: AtomicBool,
}

/// The newest state not shown yet, and the way to the window, which is there once the last one was
/// shown: a slow window skips states instead of falling behind.
#[derive(Default)]
struct Slot {
    news: Option<News>,
    way: Option<crate::bg::Reply<()>>,
}

impl Shared {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, n: News) {
        let mut s = self.slot();
        s.news = Some(n);
        if let Some(w) = s.way.take() {
            w.send(());
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Something changed and the index may be asked, `since` its last answer. What fm did itself does
    /// not wait; on a busy disk something changes all the time.
    fn ask_now(&self, since: Duration) -> bool {
        let now = self.again.load(Ordering::Relaxed) && (since >= REFRESH || self.due.load(Ordering::Relaxed));
        if now {
            self.again.store(false, Ordering::Relaxed);
            self.due.store(false, Ordering::Relaxed);
        }
        now
    }
}

/// A whole state of the overview.
#[derive(Clone, Default)]
struct News {
    lines: Vec<Line>,
    big: Vec<Big>,
    phase: Phase,
    /// The disk has not answered for a while.
    silent: bool,
    /// Folders that refused access, and whether the one with the restore points is among them.
    denied: usize,
    restore: bool,
    /// Skipped folders not measured.
    left: usize,
    /// From the index, which follows changes.
    live: bool,
    /// The folder did not open (a Windows error).
    error: Option<i32>,
    /// The worker has nothing more to say.
    done: bool,
}

#[derive(Clone, Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    /// The first walk of the index is not over.
    Indexing,
    Skipped { done: usize, of: usize },
    Walk { at: String, seen: usize },
}

#[derive(Clone)]
struct Line {
    e: Entry,
    sum: Sum,
    is: Is,
}

/// How much is known about a row.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Is {
    Known,
    Measuring,
    /// Something below it was not measured or refused access.
    AtLeast,
    Denied,
    Link,
    /// Empty, or a folder that refused access: the index cannot tell yet.
    Unsure,
}

impl Loc {
    /// The folder on show: opened, measured here, or searched for duplicates.
    pub fn dir_shown(&self) -> Option<&Path> {
        match self {
            Loc::Usage { dir, .. } | Loc::Duplicates(dir) => Some(dir),
            l => l.folder(),
        }
    }

    /// The sidebar's `place` is what is on show: the place itself, or an overview of it.
    pub fn shows(&self, place: &Loc) -> bool {
        self == place || matches!((self, place), (Loc::Usage { dir, .. }, Loc::Folder(p)) if dir == p)
    }
}

impl Loc {
    /// The folder `p` the way this place shows folders: opened, or measured.
    pub fn alike(&self, p: PathBuf) -> Loc {
        if matches!(self, Loc::Usage { .. }) { Loc::Usage { dir: p, files: false } } else { Loc::Folder(p) }
    }
}

impl Tab {
    /// Row `i` stands for the Bin, not for the folder its files are in: nothing may touch that.
    pub fn bin_row(&self, i: usize) -> bool {
        matches!(self.loc, Loc::Usage { .. }) && self.entries.get(i).is_some_and(|e| e.shell.is_some())
    }

    /// Where a row of an overview leads: folders to their own overviews; links and folders that
    /// refused access to the ordinary view, which says what is wrong.
    pub fn usage_of(&self, i: usize) -> Option<Loc> {
        let (Loc::Usage { .. }, Some(e)) = (&self.loc, self.entries.get(i).filter(|e| e.is_dir)) else { return None };
        if let Some(id) = &e.shell {
            return Some(Loc::Shell { id: id.clone(), name: "Koš".into() });
        }
        let plain = e.attrs & LINK != 0 || mark(self, e).0 == Is::Denied;
        Some(if plain { Loc::Folder(self.path_of(i)) } else { self.loc.alike(self.path_of(i)) })
    }
}

/// `Tab::loaded_dir` of an overview; no real path.
pub fn key(dir: &Path, files: bool) -> PathBuf {
    format!("::usage{}|{}", files as u8, dir.display()).into()
}

pub fn title(dir: &Path) -> String {
    format!("{} – co zabírá místo", fsys::display_name(dir))
}

fn place(t: &Tab) -> Option<(PathBuf, bool)> {
    match &t.loc {
        Loc::Usage { dir, files } => Some((dir.clone(), *files)),
        _ => None,
    }
}

/// `App::reload` of an overview. True: its rows are in `Tab::pending_list`. False: they are on
/// their way, or shown already.
pub fn list(app: &mut App, select: Option<&str>) -> bool {
    let Some((dir, files)) = place(app.tab()) else { return true };
    let key = key(&dir, files);
    rehook(app);
    let u = &app.tab().usage;
    if let Some(n) = &u.news {
        let rows = match n.error {
            Some(c) => Err(std::io::Error::from_raw_os_error(c)),
            None => Ok(entries(n, files)),
        };
        let old = u.job.is_none() && u.asked.is_some_and(|a| if n.live { a.elapsed() > REFRESH } else { !changed_since(a, &dir).0.is_empty() });
        app.tab_mut().pending_list = Some((key, rows));
        if old && !app.offscreen && !app.hwnd.is_invalid() {
            start(app);
        }
        return true;
    }
    app.mark_dir_loading(&key, select);
    // Without a window yet: listed again once there is one.
    let early = app.hwnd.is_invalid() && !app.offscreen && !crate::win::hub().is_invalid();
    if u_idle(app) && !early {
        start(app);
    }
    false
}

fn u_idle(app: &App) -> bool {
    app.tab().usage.job.is_none()
}

/// F5: everything known about the folder is measured anew.
pub fn ask_again(app: &mut App) {
    let Some((dir, _)) = place(app.tab()) else { return };
    fsys::retry(&dir);
    TREES.lock().unwrap().retain(|t| !under(&dir, &t.0) && !under(&t.0, &dir));
    TOTALS.lock().unwrap().retain(|p, _| !under(Path::new(p), &dir));
    let u = &mut app.tab_mut().usage;
    // The rows stay until the new ones come.
    (u.job, u.news, u.stopped) = (None, None, false);
}

fn entries(n: &News, files: bool) -> Vec<Entry> {
    if !files {
        return n.lines.iter().map(|l| l.e.clone()).collect();
    }
    let big = |b: &Big| Entry { size: b.bytes, sized: true, ..entry(Path::new(&b.path), false, b.attrs, b.mtime) };
    n.big.iter().map(big).collect()
}

pub fn entry(p: &Path, is_dir: bool, attrs: u32, mtime: i64) -> Entry {
    Entry {
        name: p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        is_dir,
        size: 0,
        modified: mtime.max(0) as u64,
        created: 0,
        attrs,
        full: Some(fsys::named(p)),
        shell: None,
        origin: None,
        sized: false,
        label: None,
    }
}

/// `p` is `dir` or lies in it.
pub fn under(p: &Path, dir: &Path) -> bool {
    let low = |p: &Path| PathBuf::from(crate::shell::ops::key(p));
    low(p).starts_with(low(dir))
}

fn start(app: &mut App) {
    let Some((dir, _)) = place(app.tab()) else { return };
    let ask = Ask {
        svc: crate::search::service().map(|s| Arc::downgrade(&s)),
        covered: crate::search::covered(&dir) || crate::search::starting(),
        skipped: !app.tab().usage.stopped,
        // (As the index and a tree write it.)
        dir: crate::shell::plain(&dir),
    };
    let s = Arc::new(Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) });
    let id = app.tab().id;
    // Tests and offscreen renders have no message loop: bg::run measures at once.
    if !app.offscreen && !crate::win::hub().is_invalid() {
        s.slot().way = Some(way(app, id, &s));
    }
    let hwnd = app.hwnd.0 as isize;
    let u = &mut app.tab_mut().usage;
    (u.job, u.asked, u.due) = (Some(Job { s: s.clone(), hwnd }), Some(Instant::now()), false);
    let worker = s.clone();
    crate::bg::run(app, move || measure(&ask, &worker), move |app, ()| arrived(app, id, &s));
}

fn way(app: &App, id: u64, s: &Arc<Shared>) -> crate::bg::Reply<()> {
    let s = s.clone();
    crate::bg::reply(app, move |app, ()| arrived(app, id, &s))
}

/// The tab came from another window: its news comes here from now on.
fn rehook(app: &mut App) {
    let (here, id) = (app.hwnd.0 as isize, app.tab().id);
    let Some(s) = app.tab_mut().usage.job.as_mut().filter(|j| j.hwnd != here).map(|j| {
        j.hwnd = here;
        j.s.clone()
    }) else {
        return;
    };
    let w = way(app, id, &s);
    let mut slot = s.slot();
    if slot.news.is_some() { w.send(()) } else { slot.way = Some(w) }
}

/// The worker has said something.
fn arrived(app: &mut App, id: u64, s: &Arc<Shared>) {
    let mine = |t: &Tab| t.id == id && t.usage.job.as_ref().is_some_and(|j| Arc::ptr_eq(&j.s, s));
    if !app.tabs.iter().any(mine) {
        return;
    }
    let next = way(app, id, s);
    let mut slot = s.slot();
    let mut news = slot.news.take();
    if news.as_ref().is_none_or(|n| !n.done) {
        slot.way = Some(next);
    }
    drop(slot);
    crate::panes::each_shown(app, |app| {
        if mine(app.tab())
            && let Some(n) = news.take()
        {
            take(app.tab_mut(), n);
            show(app);
            // A change the worker did not get to ask about.
            if app.tab().usage.job.is_none() && s.again.load(Ordering::Relaxed) {
                app.tab_mut().usage.due |= s.due.load(Ordering::Relaxed);
                crate::search::rerun_soon();
            }
            // The index came up while its answer "not yet" was on the way.
            let u = &app.tab().usage;
            if u.due && u.job.is_none() && u.news.as_ref().is_some_and(|n| n.phase == Phase::Indexing) {
                start(app);
            }
        }
    });
    if let Some(n) = news
        && let Some(t) = app.tabs.iter_mut().find(|t| mine(t))
    {
        take(t, n);
        t.stale = true;
    }
}

fn take(t: &mut Tab, n: News) {
    let u = &mut t.usage;
    if n.done {
        u.job = None;
        // Counted from here too: a question that takes longer than the pause would be asked for ever. What was
        // walked is as of when that began: what fm changed since then is asked about once more (`list`).
        if n.live {
            u.asked = Some(Instant::now());
        }
        u.at = (!n.live && n.error.is_none()).then(fsys::clock);
    }
    u.marks = n.lines.iter().filter_map(|l| Some((l.e.full.clone()?, (l.is, l.sum)))).collect();
    u.news = Some(n);
}

fn show(app: &mut App) {
    app.reload(None);
    app.picked_sum.take();
    app.invalidate();
}

/// "Zastavit": what is measured stays.
pub fn stop(app: &mut App) {
    halt(app.tab_mut());
    show(app);
}

fn halt(t: &mut Tab) {
    if t.usage.job.take().is_none() {
        return;
    }
    t.usage.stopped = true;
    let mut n = t.usage.news.take().unwrap_or_default();
    (n.done, n.phase, n.silent) = (true, Phase::Idle, false);
    for l in n.lines.iter_mut().filter(|l| l.is == Is::Measuring) {
        l.is = if l.sum.is_empty() { Is::Unsure } else { Is::AtLeast };
        n.left += usize::from(!n.live);
    }
    take(t, n);
    // Nothing goes on by itself.
    t.usage.asked = Some(Instant::now());
}

/// The drive is about to be removed: nothing here holds it or knows it any more.
pub fn leave_drive(t: &mut Tab, root: &str) {
    if crate::views::places(t).any(|l| matches!(l, Loc::Usage { dir, .. } if crate::links::on(dir, root))) {
        halt(t);
    }
}

/// Forgets what was walked on a drive that goes away.
pub fn forget_drive(root: &str) {
    forget(|p| crate::links::on(p, root));
}

/// The same for what is on any drive that `left`.
pub fn forget(left: impl Fn(&Path) -> bool) {
    TREES.lock().unwrap().retain(|t| !left(&t.0));
    TOTALS.lock().unwrap().retain(|p, _| !left(Path::new(p)));
}

/// The index changed or came up: shown now, or after the returned time.
pub fn tick(app: &mut App) -> Option<Duration> {
    let u = &mut app.tab_mut().usage;
    if !u.news.as_ref().is_some_and(|n| n.live) {
        return None;
    }
    if let Some(j) = &u.job {
        if std::mem::take(&mut u.due) {
            j.s.due.store(true, Ordering::Relaxed);
        }
        j.s.again.store(true, Ordering::Relaxed);
        return None;
    }
    let left = u.asked.filter(|_| !u.due).and_then(|a| REFRESH.checked_sub(a.elapsed())).filter(|l| !l.is_zero());
    if left.is_none() {
        start(app);
    }
    left
}

/// The index finished its first walk: asked at once.
pub fn index_ready(app: &mut App) {
    app.tab_mut().usage.due = true;
    tick(app);
}

/// A file operation of fm's ended. What is gone leaves the list now; the numbers follow from the
/// index in a moment, or from the walked tree, which knows where something changed (`changed`).
/// True: the index is to be asked soon.
pub fn after_operation(app: &mut App) -> bool {
    let Some((dir, _)) = place(app.tab()) else { return false };
    let Some(n) = &app.tab().usage.news else { return false };
    let (id, live) = (app.tab().id, n.live);
    let paths: Vec<PathBuf> = entries(n, false).into_iter().chain(entries(n, true)).filter_map(|e| e.full).collect();
    let work = move || {
        let lost = |p: &PathBuf| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if fsys::hung(&dir) { HashSet::new() } else { paths.into_iter().filter(lost).collect::<HashSet<PathBuf>>() }
    };
    crate::bg::run(app, work, move |app, gone| {
        let mut done = false;
        crate::panes::each_shown(app, |app| {
            let t = app.tab_mut();
            if t.id != id || done {
                return;
            }
            done = true;
            if let Some(n) = t.usage.news.as_mut().filter(|_| !gone.is_empty()) {
                n.lines.retain(|l| l.e.full.as_ref().is_none_or(|p| !gone.contains(p)));
                n.big.retain(|b| !gone.iter().any(|g| under(Path::new(&b.path), g)));
                show(app);
            }
            // The tree has it: an answer without waiting.
            if !live && app.tab().usage.job.is_none() {
                start(app);
            }
        });
    });
    app.tab_mut().usage.due = live;
    live
}

/// `from` was renamed in place; the index sees it a moment later, a walked tree goes along by itself.
pub fn after_rename(app: &mut App, from: &Path, name: &str) {
    let to = crate::fsys::named(&from.with_file_name(name));
    let u = &mut app.tab_mut().usage;
    if let Some(m) = u.marks.remove(from) {
        u.marks.insert(to.clone(), m);
    }
    let Some(n) = &mut u.news else { return };
    for l in n.lines.iter_mut().filter(|l| l.e.full.as_deref() == Some(from)) {
        (l.e.name, l.e.label, l.e.full) = (name.to_string(), None, Some(to.clone()));
    }
    for b in &mut n.big {
        if let Ok(rest) = Path::new(&b.path).strip_prefix(from) {
            b.path = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) }.to_string_lossy().into_owned();
        }
    }
    u.due = n.live;
}

// ---- measuring (on the worker) ----------------------------------------------------------------------

struct Ask {
    dir: PathBuf,
    /// Held only while it answers: closing fm waits for the service to be let go of.
    svc: Option<Weak<Service>>,
    /// The index has what is in `dir`, going by its name.
    covered: bool,
    /// Measure the folders the index leaves out as well.
    skipped: bool,
}

impl Ask {
    fn index(&self, s: &Shared) -> Answer {
        match &self.svc {
            Some(v) => v.upgrade().map_or(Answer::Cancelled, |v| v.usage(&self.dir.to_string_lossy(), TOP, &s.token)),
            // Its snapshot is still being read.
            None => Answer::Partial,
        }
    }
}

fn measure(ask: &Ask, s: &Shared) {
    // (What the index has is more than a tree that was walked while it had not.)
    if ask.covered {
        let mut answer = ask.index(s);
        while answer == Answer::Unknown && !s.stopped() && just_moved(&ask.dir) {
            std::thread::sleep(Duration::from_millis(50));
            answer = ask.index(s);
        }
        match answer {
            Answer::Cancelled => return,
            Answer::Ready(u) => return indexed(ask, s, u),
            Answer::Partial => {
                return s.send(match fsys::list_guarded(&ask.dir, true, true) {
                    Ok(v) => News { lines: listed(v, &ask.dir), phase: Phase::Indexing, live: true, done: true, ..Default::default() },
                    Err(e) => failed(&e),
                });
            }
            Answer::Unknown => {}
        }
    }
    if let Some(u) = from_tree(&ask.dir, s) {
        return s.send(News { done: true, ..news_of(ask, &u, &Skipped::default(), 0, false) });
    }
    walk(ask, s);
}

/// How long the index may take to hear what fm did. It mostly takes a tenth of a second. (More where
/// tests run, on a computer that is busy with them.)
const HEARS: Duration = Duration::from_secs(if cfg!(test) { 20 } else { 5 });

/// fm changed something in a folder above `dir` a moment ago, so `dir` may have its name only since then.
/// The index does not know it yet, and to read the whole folder for that would be far slower. (Not when it
/// is gone by now.)
pub fn just_moved(dir: &Path) -> bool {
    let all = CHANGED.lock().unwrap();
    let new = dir.ancestors().skip(1).any(|d| all.dirs.get(d).is_some_and(|at| at.elapsed() < HEARS));
    drop(all);
    new && dir.exists()
}

fn failed(e: &std::io::Error) -> News {
    News { error: Some(e.raw_os_error().unwrap_or(1117)), done: true, ..Default::default() }
}

/// The index's answer, then the folders it leaves out, one after another.
fn indexed(ask: &Ask, s: &Shared, mut base: Usage) {
    let mut got = Skipped::default();
    remembered(&ask.dir).into_iter().for_each(|(p, t)| got.add(p, t));
    let (mut sent, mut asked) = (None::<Instant>, Instant::now());
    loop {
        if s.ask_now(asked.elapsed()) {
            if let Answer::Ready(u) = ask.index(s) {
                base = u;
            }
            asked = Instant::now();
        }
        let missing = |base: &Usage, got: &mut Skipped| -> Vec<String> {
            // Another tab may have measured one meanwhile.
            let mut known = |p: &str| {
                let new = if got.get(p).is_none() { TOTALS.lock().unwrap().get(&p.to_lowercase()).filter(|t| t.fresh()).cloned() } else { None };
                new.into_iter().for_each(|t| got.add(p.to_lowercase(), t));
                got.get(p).is_some()
            };
            base.skipped.iter().map(|x| &x.1).filter(|p| !known(p)).cloned().collect()
        };
        let left = missing(&base, &mut got);
        // In their order, so that no file found later leaves a folder that was shown with it.
        let first = left.iter().min_by_key(|p| PathBuf::from(p.to_lowercase()));
        let Some(next) = first.filter(|_| ask.skipped).cloned() else {
            return s.send(News { done: true, live: true, ..news_of(ask, &base, &got, left.len(), false) });
        };
        let tell = |base: &Usage, got: &Skipped, left: usize, silent: bool| {
            s.send(News { live: true, silent, ..news_of(ask, base, got, left, true) });
        };
        if sent.is_none_or(|t| t.elapsed() >= SEND_EVERY) {
            tell(&base, &got, left.len(), false);
            sent = Some(Instant::now());
        }
        let mut quiet = false;
        let ids = unique_ids(&next).then_some(next.as_str());
        let total = Tree::walk(&Win32DirSource, Path::new(&next), ids, ask, s, true, None, &mut |_, silent| {
            // A big one takes minutes; changes elsewhere show meanwhile.
            let again = s.ask_now(asked.elapsed());
            if again {
                if let Answer::Ready(u) = ask.index(s) {
                    base = u;
                }
                asked = Instant::now();
            }
            if again || quiet != silent {
                quiet = silent;
                let left = missing(&base, &mut got).len();
                tell(&base, &got, left, silent);
            }
        });
        let u = total.as_ref().and_then(|t| t.usage(Path::new(&next), &HashSet::new(), s));
        let (Some(t), Some(u)) = (total, u) else {
            if s.stopped() || s.token.is_cancelled() {
                return;
            }
            // It is gone by now, or lets nobody in: the next one has its turn. (Here only: later it may be read.)
            let denied = usize::from(Path::new(&next).symlink_metadata().is_ok());
            got.add(next.to_lowercase(), Arc::new(Total { sum: Sum::default(), big: Vec::new(), denied, files: Vec::new(), at: Instant::now() }));
            continue;
        };
        let sum = u.total();
        let id = |b: &Big| t.index.lookup(&b.path).map_or(0, |i| t.index.file_id(i));
        let total = Arc::new(Total { sum, big: u.big.into_iter().map(|b| (id(&b), b)).collect(), denied: t.denied.len(), files: t.files(), at: Instant::now() });
        let mut all = TOTALS.lock().unwrap();
        all.retain(|_, t| t.fresh());
        all.insert(next.to_lowercase(), total.clone());
        forget_in_time();
        drop(all);
        got.add(next.to_lowercase(), total);
    }
}

/// What a skipped folder holds, as if no other of them had any of its files.
struct Total {
    sum: Sum,
    /// With their ids.
    big: Vec<(u64, Big)>,
    denied: usize,
    /// The files that count here, by their ids, with size and attributes; none where ids say nothing.
    files: Vec<(u64, u64, u32)>,
    at: Instant,
}

impl Total {
    fn fresh(&self) -> bool {
        self.at.elapsed() < REMEMBER
    }
}

/// Measured skipped folders, by path in lower case.
static TOTALS: Mutex<std::collections::BTreeMap<String, Arc<Total>>> = Mutex::new(std::collections::BTreeMap::new());

/// Frees them when they are too old to be used; the ids of millions of files take much memory.
/// Called with the list locked.
fn forget_in_time() {
    static WAITS: AtomicBool = AtomicBool::new(false);
    if WAITS.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(REMEMBER / 10);
            let mut all = TOTALS.lock().unwrap();
            all.retain(|_, t| t.fresh());
            if all.is_empty() {
                return WAITS.store(false, Ordering::Relaxed);
            }
        }
    });
}

/// Those on the drive of `dir` that are still there.
fn remembered(dir: &Path) -> Vec<(String, Arc<Total>)> {
    let drive = fsys::root_key(dir);
    let all = TOTALS.lock().unwrap().clone();
    all.into_iter().filter(|(p, t)| t.fresh() && fsys::root_key(Path::new(p)) == drive && Path::new(p).exists()).collect()
}

/// The skipped folders measured so far, also outside the folder on show. Package managers link one
/// file into many of them: it counts in the first one by path, whichever was measured first or is
/// looked at, so a folder has the same size as a row and from inside.
#[derive(Default)]
struct Skipped {
    all: Vec<Part>,
    /// Path in lower case to the place in `all`.
    at: HashMap<String, usize>,
    /// Which of them a file counts in, by its id.
    owner: HashMap<u64, usize>,
}

struct Part {
    path: PathBuf,
    total: Arc<Total>,
    /// Without the files that count in others, which are `gone`.
    sum: Sum,
    gone: HashSet<u64>,
}

impl Skipped {
    fn get(&self, p: &str) -> Option<&Part> {
        self.at.get(&p.to_lowercase()).map(|&k| &self.all[k])
    }

    /// `path` in lower case, not here yet.
    fn add(&mut self, path: String, total: Arc<Total>) {
        use std::collections::hash_map::Entry::*;
        let me = self.all.len();
        self.all.push(Part { path: PathBuf::from(&path), sum: total.sum, gone: HashSet::new(), total: total.clone() });
        self.at.insert(path, me);
        for f in &total.files {
            let loser = match self.owner.entry(f.0) {
                Vacant(o) => {
                    o.insert(me);
                    continue;
                }
                Occupied(mut o) if self.all[me].path < self.all[*o.get()].path => o.insert(me),
                Occupied(_) => me,
            };
            let part = &mut self.all[loser];
            // By the size it has there: Windows keeps an old one in some of the names.
            if let Ok(k) = part.total.files.binary_search_by_key(&f.0, |x| x.0) {
                let (id, size, attrs) = part.total.files[k];
                part.sum.leave(&Sum::of(attrs, size));
                part.gone.insert(id);
            }
        }
    }
}

fn news_of(ask: &Ask, u: &Usage, got: &Skipped, left: usize, going_on: bool) -> News {
    let mut lines: Vec<(Entry, Sum, Is)> = Vec::with_capacity(u.rows.len());
    for r in &u.rows {
        let mut e = entry(&ask.dir.join(&r.name), r.is_dir, r.attrs, r.mtime);
        let mut is = if r.is_dir && r.sum.is_empty() && !u.denied_known { Is::Unsure } else { Is::Known };
        if r.is_dir && r.sum.is_empty() && crate::walk::is_link(&ask.dir, &e) {
            (e.attrs, is) = (e.attrs | LINK, Is::Link);
        }
        lines.push((e, r.sum, is));
    }
    let mut big = u.big.clone();
    let mut denied = u.denied.len();
    for (k, p) in &u.denied {
        lines[*k].2 = if lines[*k].0.full.as_deref().is_some_and(|f| crate::shell::ops::same(f, Path::new(p))) { Is::Denied } else { Is::AtLeast };
    }
    for (k, p) in &u.skipped {
        let l = &mut lines[*k];
        match got.get(p) {
            Some(t) => {
                l.1.add(&t.sum);
                big.extend(t.total.big.iter().filter(|b| !t.gone.contains(&b.0)).map(|b| b.1.clone()));
                denied += t.total.denied;
                if t.total.denied > 0 {
                    l.2 = Is::AtLeast;
                } else if l.2 == Is::Unsure {
                    l.2 = Is::Known;
                }
            }
            None if going_on => l.2 = Is::Measuring,
            None => l.2 = if l.1.is_empty() { Is::Unsure } else { Is::AtLeast },
        }
    }
    // A folder skipped later in the list must not turn one still being measured into a known one.
    if going_on {
        u.skipped.iter().filter(|(_, p)| got.get(p).is_none()).for_each(|(k, _)| lines[*k].2 = Is::Measuring);
    }
    sort_big(&mut big, TOP);
    let of = u.skipped.len();
    News {
        lines: finish(lines, &ask.dir),
        big,
        phase: if going_on { Phase::Skipped { done: of - left, of } } else { Phase::Idle },
        denied,
        restore: u.denied.iter().any(|(_, p)| p.ends_with("System Volume Information")),
        left,
        ..Default::default()
    }
}

/// The rows' entries: with the names Windows gives some folders, and their sums as sizes.
fn finish(v: Vec<(Entry, Sum, Is)>, dir: &Path) -> Vec<Line> {
    let (mut es, rest): (Vec<Entry>, Vec<(Sum, Is)>) = v.into_iter().map(|(e, s, i)| (e, (s, i))).unzip();
    fsys::localize(&mut es, dir);
    es.into_iter()
        .zip(rest)
        .map(|(e, (sum, is))| Line { e: Entry { size: sum.bytes, sized: matches!(is, Is::Known), ..as_bin(e, dir) }, sum, is })
        .collect()
}

/// "$Recycle.Bin" of a drive is shown as the Bin.
fn as_bin(e: Entry, dir: &Path) -> Entry {
    if !e.is_dir || dir.parent().is_some() || !e.name.eq_ignore_ascii_case("$Recycle.Bin") {
        return e;
    }
    let id = crate::shellns::ShellId::known(&windows::Win32::UI::Shell::FOLDERID_RecycleBinFolder);
    Entry { label: Some("Koš".into()), shell: id, ..e }
}

/// The children of a folder nothing is measured below yet.
fn listed(v: Vec<Entry>, dir: &Path) -> Vec<Line> {
    let row = |e: Entry| {
        let sum = if e.is_dir { Sum::default() } else { Sum::of(e.attrs, e.size) };
        let is = if !e.is_dir { Is::Known } else if e.attrs & LINK != 0 { Is::Link } else { Is::Measuring };
        let full = Some(fsys::named(&e.path_in(dir)));
        Line { e: as_bin(Entry { size: sum.bytes, full, ..e }, dir), sum, is }
    };
    v.into_iter().map(row).collect()
}

/// The path that opens the folder `dir`: a walk enters no link, so of one it is where that leads.
fn opened(dir: &Path) -> String {
    let link = std::fs::symlink_metadata(fsys::named(dir)).is_ok_and(|m| m.is_symlink());
    let there = if link { std::fs::canonicalize(dir).ok() } else { None };
    there.as_deref().unwrap_or(dir).to_string_lossy().into_owned()
}

/// A place the index does not have: its children at once, their sums growing while it is walked.
fn walk(ask: &Ask, s: &Shared) {
    let mut lines = match fsys::list_guarded(&ask.dir, true, true) {
        Ok(v) => listed(v, &ask.dir),
        Err(e) => return s.send(failed(&e)),
    };
    let name = fsys::display_name(&ask.dir);
    s.send(News { lines: lines.clone(), phase: Phase::Walk { at: name.clone(), seen: 0 }, ..Default::default() });
    // By the direct child they are in, with the one read last.
    let sums: Mutex<(HashMap<String, Sum>, String)> = Mutex::new((HashMap::new(), name));
    let sink = |b: WalkBatch| {
        let Some(child) = b.rel_path.split('\\').next().filter(|c| !c.is_empty()) else { return };
        let mut m = sums.lock().unwrap_or_else(|e| e.into_inner());
        let sum = m.0.entry(child.to_string()).or_default();
        b.children.iter().filter(|c| c.1.attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0).for_each(|c| sum.add(&Sum::of(c.1.attrs, c.1.size)));
        m.1 = child.to_string();
    };
    let (mut sent, mut quiet) = (Instant::now(), false);
    let mut on = |seen: usize, silent: bool| {
        if sent.elapsed() < SEND_EVERY && silent == quiet {
            return;
        }
        (sent, quiet) = (Instant::now(), silent);
        let at = {
            let m = sums.lock().unwrap_or_else(|e| e.into_inner());
            for l in lines.iter_mut().filter(|l| l.is == Is::Measuring) {
                l.sum = m.0.get(&l.e.name).copied().unwrap_or_default();
                l.e.size = l.sum.bytes;
            }
            m.1.clone()
        };
        s.send(News { lines: lines.clone(), phase: Phase::Walk { at, seen }, silent, ..Default::default() });
    };
    let ids = if crate::links::remote(&ask.dir) { None } else { Some(opened(&ask.dir)).filter(|p| unique_ids(p)) };
    let tree = if ids.is_some() { Tree::walk(&Win32DirSource, &ask.dir, ids.as_deref(), ask, s, false, Some(&sink), &mut on) } else { Tree::walk(&FindSource, &ask.dir, None, ask, s, false, Some(&sink), &mut on) };
    let read = tree.and_then(|mut t| {
        if !t.follow(s) {
            return None;
        }
        let u = t.usage(&ask.dir, &t.others(), s)?;
        // (Deleted or moved while it was walked, it is not to come back with what was read by then.)
        fsys::named(&ask.dir).exists().then_some((t, u))
    });
    let Some((tree, u)) = read else {
        // It went while it was walked. Without a last word it would be measured for ever.
        if !s.stopped() && !s.token.is_cancelled() {
            s.send(failed(&fsys::list_guarded(&ask.dir, true, true).err().unwrap_or_else(|| std::io::Error::from_raw_os_error(1117))));
        }
        return;
    };
    let mut trees = TREES.lock().unwrap();
    trees.retain(|t| !under(&t.0, &ask.dir));
    trees.insert(0, (ask.dir.clone(), Arc::new(Mutex::new(tree))));
    // Each holds every name below its folder; more than two places are rarely looked at in turn.
    trees.truncate(2);
    drop(trees);
    s.send(News { done: true, ..news_of(ask, &u, &Skipped::default(), 0, false) });
}

/// A folder walked here, for walking around in it afterwards.
struct Tree {
    root: PathBuf,
    index: Index,
    /// Folders that could not be read, by their numbers in the index; `root` may be one of them.
    denied: Vec<u32>,
    /// File ids are unique there.
    links: bool,
    /// Its files may count under names outside of it: ids are unique, and no link leads there. Behind
    /// one the same names are in the index already, or the ids are those of another drive.
    own: bool,
    /// Its files the index knows under another name; they count there.
    elsewhere: HashSet<u64>,
    /// What it says was true then; where fm changed something since is listed again (`follow`).
    asof: Instant,
    /// Until then something was read into it.
    read: Instant,
}

type Held = Arc<Mutex<Tree>>;

/// By their roots. This lock is only ever held for a moment, so the window may take it.
static TREES: Mutex<Vec<(PathBuf, Held)>> = Mutex::new(Vec::new());

fn trees_with(p: &Path) -> Vec<Held> {
    TREES.lock().unwrap().iter().filter(|t| under(p, &t.0)).map(|t| t.1.clone()).collect()
}

/// The walked tree that has `dir`, asked about it.
fn from_tree(dir: &Path, s: &Shared) -> Option<Usage> {
    trees_with(dir).iter().find_map(|t| {
        let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
        if !t.follow(s) {
            return None;
        }
        t.usage(dir, &t.others(), s)
    })
}

/// What fm changed, in whichever pane or window. The index hears of changes by itself, a walked tree does
/// not.
struct Changed {
    /// The folders it changed something in, and when last.
    dirs: std::collections::BTreeMap<PathBuf, Instant>,
    /// What it put to a place, one after another. On a stick nothing else tells it from what had the name
    /// before.
    brought: Vec<Brought>,
}

#[derive(Clone)]
struct Brought {
    /// None: it is new.
    from: Option<PathBuf>,
    to: PathBuf,
    /// When the operation began, and when it was heard that it is over.
    began: Instant,
    over: Instant,
}

static CHANGED: Mutex<Changed> = Mutex::new(Changed { dirs: std::collections::BTreeMap::new(), brought: Vec::new() });

/// An operation of fm's ended: `r` is what it did.
pub fn changed(r: &crate::shell::ops::Report) {
    use crate::shell::ops::{self, Fact::*};
    let facts = r.facts.iter().flat_map(|f| match f {
        Moved(a, b) | Recycled(a, b) => [Some(a), Some(b)],
        Created(p) | NewDir(p) | DirGone(p) | Turned { path: p, .. } => [Some(p), None],
    });
    let (mut all, now) = (CHANGED.lock().unwrap(), Instant::now());
    let new: std::collections::HashSet<&Path> = facts.clone().flatten().chain(&r.nuked).chain(&r.made).chain(&r.replaced).chain(&r.torn).chain(r.half.iter().map(|h| &h.0)).filter_map(|p| p.parent()).collect();
    TOTALS.lock().unwrap().retain(|p, _| !new.iter().any(|d| under(d, Path::new(p))));
    all.dirs.extend(new.into_iter().map(|d| (d.to_path_buf(), now)));
    // Known by their paths, and something else may lie there now.
    let named: HashSet<String> = facts.flatten().chain(&r.nuked).map(|p| ops::key(p)).collect();
    let stays = |p: &Path| !p.ancestors().any(|d| named.contains(&ops::key(d)));
    TOTALS.lock().unwrap().retain(|p, _| stays(Path::new(p)));
    TREES.lock().unwrap().retain(|t| stays(&t.0));
    let brought = r.facts.iter().filter_map(|f| match f {
        Moved(a, b) | Recycled(a, b) => Some((Some(a.clone()), b.clone())),
        Created(p) | NewDir(p) => Some((None, p.clone())),
        _ => None,
    });
    all.brought.extend(brought.map(|(from, to)| Brought { from, to, began: r.began.unwrap_or(now), over: now }));
    // Something happened inside of what came that nobody reported: measured anew.
    if r.unsure {
        all.brought.extend(r.made.iter().map(|p| Brought { from: None, to: p.clone(), began: r.began.unwrap_or(now), over: now }));
        TREES.lock().unwrap().retain(|t| !r.made.iter().any(|p| under(p, &t.0)));
    }
}

/// Where in `dir` fm changed something after `then`, and what it brought anywhere.
fn changed_since(then: Instant, dir: &Path) -> (Vec<PathBuf>, Vec<Brought>) {
    let all = CHANGED.lock().unwrap();
    let dirs: Vec<PathBuf> = all.dirs.iter().filter(|(d, at)| **at > then && under(d, dir)).map(|x| x.0.clone()).collect();
    let brought = all.brought.iter().filter(|b| !dirs.is_empty() && b.over > then).cloned().collect();
    (dirs, brought)
}

impl Tree {
    /// None when it was stopped. `ids`: file ids are unique there, and this path opens `root`; found
    /// out before, as the folder may be gone for a moment when the walk ends. `on` hears a few times
    /// a second how many items were seen, and whether the disk has been silent for long.
    #[allow(clippy::too_many_arguments)]
    fn walk<S: DirSource>(src: &S, root: &Path, ids: Option<&str>, ask: &Ask, s: &Shared, spare: bool, sink: Option<&(dyn Fn(WalkBatch) + Sync)>, on: &mut dyn FnMut(usize, bool)) -> Option<Tree>
    where
        S::Handle: Send,
    {
        // Few threads: a stick answers one at a time, and the rest of the computer has work too. What
        // nobody asked for (`spare`) rests half of the time. Not Windows' background priority: on a
        // busy disk that waits up to seconds for every folder, and WinSxS would take for ever.
        let duty = if spare { 50 } else { 100 };
        let asof = Instant::now();
        let opts = WalkOptions { threads: 2, progress_interval: Duration::from_millis(250), duty, all: true, ..Default::default() };
        let heard = Heard { src, root: Mutex::new(ids.map(str::to_string)), asked: Default::default() };
        let path = root.to_string_lossy();
        let links = ids.is_some();
        // (What the index has or is to have there it knows by its ids, under the old name or by now under
        // this one: they are no other files.)
        let has = !spare && ask.covered && ask.svc.as_ref().and_then(Weak::upgrade).is_some_and(|v| v.covers(&root.to_string_lossy()));
        let own = links && !has && !crate::links::behind(root);
        let (index, _, report) = walk_with_source_streaming(&heard, &path, opts, &s.stop, |n| on(n, heard.silent()), sink)?;
        let ids: Vec<u64> = index.iter_ids().filter(|&i| !index.is_dir(i)).map(|i| index.file_id(i)).filter(|&f| f != 0).collect();
        let mut elsewhere = HashSet::new();
        for part in ids.chunks(4096).take_while(|_| own) {
            if s.stopped() {
                return None;
            }
            match ask.svc.as_ref().and_then(Weak::upgrade).and_then(|v| v.known(&path, part)) {
                Some(k) => elsewhere.extend(part.iter().zip(k).filter(|x| x.1).map(|x| *x.0)),
                None => break,
            }
        }
        let denied = report.denied.into_iter().chain(report.failed).filter_map(|f| index.lookup(&root.join(f.rel_path).to_string_lossy())).collect();
        Some(Tree { root: root.to_path_buf(), index, denied, links, own, elsewhere, asof, read: Instant::now() })
    }

    /// Goes along with what fm did since: what it moved has its new place, and the folders it changed
    /// something in are listed again. False when it was stopped or could not read one: then all of this is done
    /// again the next time, and what it has now is not to be shown.
    fn follow(&mut self, s: &Shared) -> bool {
        let now = Instant::now();
        let (changed, brought) = changed_since(self.asof, &self.root);
        let key = crate::shell::ops::key;
        // Where something changed is known by the path it had then: a folder that moved after that, or with it, is
        // read again as a whole.
        let touched: HashSet<String> = changed.iter().flat_map(|d| d.ancestors()).map(key).collect();
        // (As the tree writes it.)
        let look = |index: &Index, p: &Path| index.lookup(&crate::shell::plain(p).to_string_lossy());
        for b in brought {
            let at = |p: &Path| look(&self.index, p);
            let (node, had, dir) = (b.from.as_deref().and_then(at), at(&b.to), b.to.parent().and_then(at));
            // What was read while the operation ran may be of before or after it, or of half of it: once more.
            let whole = b.began > self.read && !b.from.as_deref().is_some_and(|p| touched.contains(&key(p)));
            match node.filter(|&n| whole && self.index.parent(n).is_some()).zip(dir) {
                Some((n, dir)) => self.index.move_to(n, dir, &crate::shell::ops::name(&b.to)),
                None => node.into_iter().chain(had).for_each(|n| self.index.remove(n)),
            }
        }
        for d in &changed {
            let Some(at) = look(&self.index, d) else { continue };
            let hold = crate::preview::reading([&**d]);
            let there = match fsys::list_all(d) {
                Ok(v) => v,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    self.read = Instant::now();
                    return false;
                }
            };
            let ids = self.links.then(|| ids_in(d));
            drop(hold);
            let names: HashMap<&str, bool> = there.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
            // One with another id is another item: the one that was there may have moved on.
            let other = |c: u32| ids.as_ref().and_then(|m| m.get(self.index.name(c))).is_some_and(|&f| f != self.index.file_id(c));
            let gone: Vec<u32> = self.index.children(at).filter(|&c| names.get(self.index.name(c)) != Some(&self.index.is_dir(c)) || other(c)).collect();
            gone.into_iter().for_each(|c| self.index.remove(c));
            for e in &there {
                let p = d.join(&e.name);
                match look(&self.index, &p) {
                    None => {
                        graft(&mut self.index, &mut self.denied, at, &p, e, ids.as_ref().and_then(|m| m.get(&e.name)).copied(), s);
                        // Half of a folder is nothing to keep.
                        if s.stopped() {
                            look(&self.index, &p).into_iter().for_each(|n| self.index.remove(n));
                            self.read = Instant::now();
                            return false;
                        }
                    }
                    Some(id) if !e.is_dir => {
                        let was = self.index.meta(id);
                        self.index.update_meta(id, fm_index::Meta { size: e.size, mtime: e.modified as i64, ..was });
                    }
                    Some(_) => {}
                }
            }
        }
        self.asof = now;
        if !changed.is_empty() {
            self.read = Instant::now();
        }
        true
    }

    /// Its files for [`Total::files`]: what [`Index::usage`] counts here, each once.
    fn files(&self) -> Vec<(u64, u64, u32)> {
        if !self.links {
            return Vec::new();
        }
        let of = |i: u32| (self.index.file_id(i), i, self.index.meta(i).size, self.index.meta(i).attrs);
        let mut v: Vec<_> = self.index.iter_ids().filter(|&i| !self.index.is_dir(i)).map(of).filter(|f| f.0 != 0 && !self.elsewhere.contains(&f.0)).collect();
        v.sort_unstable_by_key(|f| (f.0, f.1));
        v.dedup_by(|b, a| {
            let same = a.0 == b.0;
            if same {
                a.2 = a.2.max(b.2);
            }
            same
        });
        v.into_iter().map(|f| (f.0, f.2, f.3)).collect()
    }

    /// Ids of its files that count in another skipped folder, by the rule of [`Skipped`].
    fn others(&self) -> HashSet<u64> {
        if !self.own {
            return HashSet::new();
        }
        let me = PathBuf::from(self.root.to_string_lossy().to_lowercase());
        let before = |p: &Path| p < me && !me.starts_with(p);
        let all = remembered(&self.root);
        all.iter().filter(|(p, _)| before(Path::new(p))).flat_map(|(_, t)| &t.files).map(|f| f.0).filter(|&id| self.index.by_file_id(id).is_some()).collect()
    }

    /// None when the walk did not get into `dir`, or stopped. `others`: ids of files that count
    /// outside the tree, besides those the index knows.
    fn usage(&self, dir: &Path, others: &HashSet<u64>, s: &Shared) -> Option<Usage> {
        let id = self.index.lookup(&dir.to_string_lossy())?;
        let denied: Vec<u32> = self.denied.iter().copied().filter(|&d| self.index.is_alive(d)).collect();
        // Inside its own tree a refused folder looks empty; asked for itself it says why.
        if dir != self.root && (denied.contains(&id) || self.index.meta(id).attrs & LINKED != 0 && self.index.subtree_size(id).1 == 0) {
            return None;
        }
        let elsewhere: HashSet<u64> = self.elsewhere.union(others).copied().collect();
        let u = self.index.usage(id, Counting { top: TOP, all: true, links: self.links, elsewhere: Some(&elsewhere), denied: &denied }, &s.token)?;
        Some(Usage { denied_known: true, ..u })
    }
}

const LINKED: u32 = fm_fs::attrs::REPARSE_POINT;

/// The file ids of what lies in `dir`, by name; none that could not be read.
fn ids_in(dir: &Path) -> HashMap<String, u64> {
    let (mut ids, mut scratch, mut first) = (HashMap::new(), Default::default(), true);
    if let Ok(h) = Win32DirSource.open_dir(&opened(dir)) {
        while let Ok(true) = Win32DirSource.read_batch(&h, first, &mut scratch, &mut |e| _ = ids.insert(e.name.to_string(), e.file_id)) {
            first = false;
        }
    }
    ids
}

/// A new item with everything below it, or half of that after a stop. `file_id`: where they are unique, its
/// own. What cannot be read goes to `denied`.
fn graft(to: &mut Index, denied: &mut Vec<u32>, at: u32, p: &Path, e: &Entry, file_id: Option<u64>, s: &Shared) {
    let id = to.insert(at, &e.name, fm_index::Meta { attrs: e.attrs & !LINK, size: if e.is_dir { 0 } else { e.size }, mtime: e.modified as i64, file_id: file_id.unwrap_or(0) });
    if e.is_dir && e.attrs & LINK == 0 && !s.stopped() {
        let hold = crate::preview::reading([p]);
        let ids = file_id.map(|_| ids_in(p));
        let there = fsys::list_all(p).unwrap_or_else(|_| {
            denied.push(id);
            Vec::new()
        });
        drop(hold);
        for c in there {
            graft(to, denied, id, &p.join(&c.name), &c, ids.as_ref().and_then(|m| m.get(&c.name)).copied(), s);
        }
    }
}

/// A source, and whether the disk answers it. A walk that rests asks nothing, and an empty folder is
/// an answer, too: how long no item came says little.
struct Heard<'a, S> {
    src: &'a S,
    /// What opens the first folder, when that is not its own path.
    root: Mutex<Option<String>>,
    asked: Mutex<Asked>,
}

#[derive(Default)]
struct Asked {
    /// Questions that wait for their answer.
    open: usize,
    /// Since when the disk owes one.
    since: Option<Instant>,
    /// It could not read a folder, and has read none after that.
    fails: bool,
}

impl<S> Heard<'_, S> {
    /// `reads`: what a folder holds, not only where it is.
    fn ask<T>(&self, reads: bool, f: impl FnOnce(&S) -> std::io::Result<T>) -> std::io::Result<T> {
        let asked = || self.asked.lock().unwrap_or_else(|e| e.into_inner());
        let mut a = asked();
        a.open += 1;
        a.since.get_or_insert_with(Instant::now);
        drop(a);
        let r = f(self.src);
        let mut a = asked();
        a.open -= 1;
        // A disk that dies tries for long and then says that it could not read. That is no answer, nor
        // is that it opens the next folder at once: Windows remembers where that one is.
        match &r {
            Ok(_) if reads => a.fails = false,
            Err(e) if !e.raw_os_error().is_some_and(fsys::answers) => a.fails = true,
            _ => {}
        }
        if !a.fails {
            a.since = (a.open > 0).then(Instant::now);
        }
        r
    }

    fn silent(&self) -> bool {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).since.is_some_and(|t| t.elapsed() >= SILENT)
    }
}

impl<S: DirSource> DirSource for Heard<'_, S> {
    /// (What is open is closed first.)
    type Handle = (S::Handle, crate::preview::hold::Reading);
    type Scratch = S::Scratch;

    fn open_dir(&self, path: &str) -> std::io::Result<Self::Handle> {
        let hold = crate::preview::reading([Path::new(path)]);
        let dir = self.ask(false, |s| {
            #[cfg(debug_assertions)]
            fsys::maybe_fake_hang(Path::new(path));
            let first = self.root.lock().unwrap_or_else(|e| e.into_inner()).take();
            s.open_dir(first.as_deref().unwrap_or(path))
        })?;
        Ok((dir, hold))
    }

    fn root_info(&self, dir: &Self::Handle) -> std::io::Result<RootInfo> {
        self.ask(false, |s| s.root_info(&dir.0))
    }

    fn read_batch(&self, dir: &Self::Handle, restart: bool, scratch: &mut S::Scratch, emit: &mut dyn FnMut(DirEntryRef<'_>)) -> std::io::Result<bool> {
        self.ask(true, |s| s.read_batch(&dir.0, restart, scratch, emit))
    }
}

/// Folders by FindFirstFileExW: works on every file system and server, without file ids.
struct FindSource;

struct Found {
    h: Cell<Option<isize>>,
    first: RefCell<Option<Box<WIN32_FIND_DATAW>>>,
}

impl Drop for Found {
    fn drop(&mut self) {
        if let Some(h) = self.h.get() {
            unsafe {
                let _ = FindClose(HANDLE(h as *mut _));
            }
        }
    }
}

fn io(e: windows::core::Error) -> std::io::Error {
    let c = e.code().0;
    std::io::Error::from_raw_os_error(if c as u32 >> 16 == 0x8007 { c & 0xFFFF } else { c })
}

impl DirSource for FindSource {
    type Handle = Found;
    type Scratch = ();

    fn open_dir(&self, path: &str) -> std::io::Result<Found> {
        let pattern = fsys::wide_path(&Path::new(path).join("*"));
        let mut fd = Box::<WIN32_FIND_DATAW>::default();
        let h = unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, (&mut *fd as *mut WIN32_FIND_DATAW).cast(), FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) };
        match h {
            Ok(h) => Ok(Found { h: Cell::new(Some(h.0 as isize)), first: RefCell::new(Some(fd)) }),
            // An empty root of a stick has not even the two dots.
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(Found { h: Cell::new(None), first: RefCell::new(None) }),
            Err(e) => Err(io(e)),
        }
    }

    fn root_info(&self, _: &Found) -> std::io::Result<RootInfo> {
        Ok(RootInfo::default())
    }

    fn read_batch(&self, d: &Found, _: bool, _: &mut (), emit: &mut dyn FnMut(DirEntryRef<'_>)) -> std::io::Result<bool> {
        let Some(h) = d.h.get() else { return Ok(false) };
        let mut fd = match d.first.borrow_mut().take() {
            Some(f) => f,
            None => {
                let mut f = Box::<WIN32_FIND_DATAW>::default();
                match unsafe { FindNextFileW(HANDLE(h as *mut _), &mut *f) } {
                    Ok(()) => f,
                    Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(false),
                    Err(e) => return Err(io(e)),
                }
            }
        };
        // A piece at a time: between two the walk looks whether it was stopped.
        for k in 0..1000 {
            let name = fsys::from_wide(&fd.cFileName);
            if name != "." && name != ".." {
                let dir = fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
                emit(DirEntryRef {
                    name: &name,
                    attrs: fd.dwFileAttributes,
                    size: if dir { 0 } else { ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64 },
                    mtime: (((fd.ftLastWriteTime.dwHighDateTime as u64) << 32) | fd.ftLastWriteTime.dwLowDateTime as u64) as i64,
                    file_id: 0,
                    reparse_tag: if fd.dwFileAttributes & LINKED != 0 { fd.dwReserved0 } else { 0 },
                });
            }
            if k == 999 {
                break;
            }
            match unsafe { FindNextFileW(HANDLE(h as *mut _), &mut *fd) } {
                Ok(()) => {}
                // The next call says that there is no more.
                Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => break,
                Err(e) => return Err(io(e)),
            }
        }
        Ok(true)
    }
}

// ---- words and numbers -------------------------------------------------------------------------------

/// Everything the overview adds up to.
fn total(t: &Tab) -> Sum {
    let mut s = Sum::default();
    t.usage.news.iter().flat_map(|n| &n.lines).for_each(|l| s.add(&l.sum));
    s
}

/// What is taken on the drive on show, when it is one.
fn occupied(t: &Tab) -> Option<u64> {
    t.usage.taken.or_else(|| crate::facts::drive(t.loc.dir_shown()?).map(|(total, free)| total.saturating_sub(free)))
}

/// What 100 % is: the folder's total, or what is taken on the drive.
fn whole(t: &Tab) -> u64 {
    let sum = total(t).bytes;
    occupied(t).map_or(sum, |o| o.max(sum))
}

fn decimal(v: f64) -> String {
    fsys::decimal(format!("{v:.1}"))
}

/// "34 %", "0,4 %"; under a tenth of a percent it says so.
fn percent(part: u64, whole: u64) -> String {
    let p = if whole == 0 { 0.0 } else { part as f64 * 100.0 / whole as f64 };
    if part == 0 {
        "0 %".into()
    } else if p < 0.1 {
        format!("méně než {} %", decimal(0.1))
    } else if p < 9.95 {
        format!("{} %", decimal(p))
    } else {
        format!("{p:.0} %")
    }
}

fn mark(t: &Tab, e: &Entry) -> (Is, Sum) {
    e.full.as_ref().and_then(|p| t.usage.marks.get(p)).copied().unwrap_or((Is::Known, Sum::of(e.attrs, e.size)))
}

/// The Podíl cell, for the eye and for screen readers: its text, and how long the bar is (0 to 1)
/// where a share is known.
pub fn share(t: &Tab, e: &Entry) -> (String, Option<f32>) {
    let (is, sum) = mark(t, e);
    let word = match is {
        Is::Measuring => "měří se…",
        Is::Denied => "není přístup",
        Is::Link => "odkaz jinam",
        Is::Unsure => "—",
        _ if sum.bytes > 0 => "",
        _ if sum.online > 0 => "jen online",
        _ if sum.linked > 0 => "započítáno jinde",
        Is::AtLeast => "—",
        Is::Known => "",
    };
    if !word.is_empty() {
        return (word.into(), None);
    }
    let all = whole(t);
    let p = percent(sum.bytes, all);
    if is == Is::AtLeast && p.starts_with("méně") {
        return ("—".into(), None);
    }
    (if is == Is::AtLeast { format!("aspoň {p}") } else { p }, (sum.bytes > 0 && all > 0).then(|| (sum.bytes as f64 / all as f64) as f32))
}

/// The Velikost cell: what is not known is never 0.
pub fn size_text(t: &Tab, e: &Entry) -> String {
    let (is, sum) = mark(t, e);
    match is {
        Is::Known => fsys::format_size(sum.bytes),
        Is::Denied | Is::Link | Is::Unsure => "—".into(),
        _ if sum.bytes == 0 => "—".into(),
        Is::Measuring | Is::AtLeast => format!("aspoň {}", fsys::format_size(sum.bytes)),
    }
}

/// For screen readers: "124 GB, podíl 34 %", "není přístup".
pub fn describe(t: &Tab, e: &Entry) -> String {
    let (share, bar) = share(t, e);
    let size = size_text(t, e);
    match (bar.is_some() || share.ends_with('%'), size.as_str()) {
        (_, "—") => if share == "—" { "velikost není známa".into() } else { share },
        (true, _) => format!("{size}, podíl {share}"),
        (false, _) => format!("{size}, {share}"),
    }
}

fn files_word(n: u64) -> String {
    format!("{} {}", thousands(n as usize), match n { 1 => "soubor", 2..=4 => "soubory", _ => "souborů" })
}

/// What the measuring is doing, while there is something to say.
fn progress(t: &Tab) -> Option<String> {
    let u = &t.usage;
    let silent = match &u.news {
        Some(n) => n.silent,
        None => u.job.is_some() && t.since.is_some_and(|s| s.elapsed() >= SILENT),
    };
    if silent {
        return Some("Disk teď neodpovídá, čeká se na něj…".into());
    }
    match &u.news.as_ref()?.phase {
        Phase::Idle => None,
        Phase::Indexing => Some(crate::search::indexing().unwrap_or_else(|| "Indexuje se disk…".into())),
        Phase::Skipped { done, of } => Some(format!("Měří se složky mimo index… {} z {}", thousands(*done), thousands(*of))),
        Phase::Walk { at, seen } => {
            let items = match seen { 1 => "položka", 2..=4 => "položky", _ => "položek" };
            Some(format!("Měří se „{at}“… {} {items}", thousands(*seen)))
        }
    }
}

/// The facts at the right end of the bar and in the status bar.
pub fn status(t: &Tab) -> String {
    if let Some(p) = progress(t) {
        return p;
    }
    let Some(n) = t.usage.news.as_ref().filter(|n| n.error.is_none()) else { return String::new() };
    if t.usage.stopped && n.lines.is_empty() {
        return "Měření je zastavené".into();
    }
    let sum = total(t);
    let size = fsys::format_size;
    if let Some(o) = occupied(t) {
        let rest = o.checked_sub(sum.bytes).filter(|r| *r > 0).map_or(String::new(), |r| format!(", nezařazeno {}", size(r)));
        return format!("Obsazeno {}, v přehledu {}{rest}", size(o), size(sum.bytes));
    }
    let least = if n.lines.iter().any(|l| !matches!(l.is, Is::Known | Is::Link)) { "aspoň " } else { "" };
    let at = t.usage.at.as_ref().filter(|_| !t.usage.stopped).map_or(String::new(), |a| format!(", změřeno {} {a}", at_word(a)));
    format!("{least}{}, {}{at}", size(sum.bytes), files_word(sum.files))
}

/// "v 9:05", "ve 14:05".
fn at_word(clock: &str) -> &'static str {
    match clock.split([':', '.']).next().and_then(|h| h.trim().parse().ok()) {
        Some(2..=4 | 12..=14 | 20..=23) => "ve",
        _ => "v",
    }
}

/// The status bar without a selection.
pub fn status_line(t: &Tab) -> String {
    match place(t) {
        Some((_, true)) if progress(t).is_none() && !t.entries.is_empty() => {
            let sum = t.entries.iter().map(|e| e.size).sum();
            format!("{}, dohromady {}", biggest(t.entries.len()), fsys::format_size(sum))
        }
        _ => status(t),
    }
}

fn biggest(n: usize) -> String {
    match n {
        1 => "Největší soubor".into(),
        2..=4 => format!("{n} největší soubory"),
        _ => format!("{n} největších souborů"),
    }
}

/// What the empty list says: (title, hint).
pub fn empty(t: &Tab) -> (&'static str, &'static str) {
    if t.usage.stopped && t.usage.news.as_ref().is_none_or(|n| n.lines.is_empty()) {
        ("Měření je zastavené", "Znovu ho spustíte klávesou F5.")
    } else if place(t).is_some_and(|p| p.1) && t.usage.news.as_ref().is_some_and(|n| !n.lines.is_empty()) {
        ("Žádné soubory", if t.usage.job.is_some() { "Ukážou se, až se složka změří." } else { "Co na disku nezabírá místo, tu není." })
    } else {
        ("Složka je prázdná", "")
    }
}

/// "Co v přehledu není": only the lines that apply.
fn missing(t: &Tab) -> String {
    let (Some((dir, _)), Some(n)) = (place(t), t.usage.news.as_ref().filter(|n| n.error.is_none())) else { return String::new() };
    if t.usage.stopped && n.lines.is_empty() {
        let (title, hint) = empty(t);
        return format!("{title}. {hint}");
    }
    let (sum, size) = (total(t), fsys::format_size);
    let mut parts = Vec::new();
    let mut lost = Vec::new();
    if n.denied > 0 {
        let restore = if n.restore { ", například System Volume Information s body obnovení" } else { "" };
        lost.push(format!("• složky, do kterých Soubory nemají přístup ({}){restore}", thousands(n.denied)));
    }
    let taken = occupied(t);
    if taken.is_some_and(|o| o > sum.bytes) {
        lost.push("• zaokrouhlení souborů na celé bloky disku a data samotného systému souborů".into());
    }
    if n.left > 0 {
        lost.push(format!("• složky, které se zatím nezměřily ({})", thousands(n.left)));
    }
    match taken {
        Some(o) if o >= sum.bytes => {
            parts.push(format!("Na disku {} je obsazeno {}, přehled z toho vysvětluje {}.", fsys::display_name(&dir), size(o), size(sum.bytes)));
            if o > sum.bytes {
                parts.push(format!("Zbývajících {} tvoří hlavně:\n{}", size(o - sum.bytes), lost.join("\n")));
            }
        }
        Some(o) => {
            parts.push(format!("Přehled dává dohromady o {} víc, než je obsazeno. Komprimované soubory jsou v něm v plné velikosti.", size(sum.bytes - o)));
            if !lost.is_empty() {
                parts.push(format!("V přehledu chybí:\n{}", lost.join("\n")));
            }
        }
        None if !lost.is_empty() => parts.push(format!("V přehledu chybí:\n{}", lost.join("\n"))),
        None => {}
    }
    let mut out = Vec::new();
    if sum.online > 0 {
        out.push(format!("• soubory, které jsou jen online: {}", size(sum.online)));
    }
    if sum.linked > 0 {
        out.push(format!("• další názvy téhož souboru: {}", size(sum.linked)));
    }
    if !out.is_empty() {
        parts.push(format!("V přehledu se nepočítá:\n{}", out.join("\n")));
    }
    if sum.packed > 0 {
        parts.push(format!("Komprimované a řídké soubory ({}) jsou tu v plné velikosti, na disku zabírají méně.", size(sum.packed)));
    }
    if parts.is_empty() {
        return "V této složce je započítané všechno.".into();
    }
    parts.join("\n\n")
}

// ---- the bar above the list -----------------------------------------------------------------------------

const PILLS: [&str; 2] = ["Složky a soubory", "Největší soubory"];

/// The button after the pills; none where the folder did not open.
pub fn button(t: &Tab) -> Option<&'static str> {
    let failed = t.usage.news.as_ref().is_some_and(|n| n.error.is_some());
    if t.usage.job.is_some() { Some("Zastavit") } else { (!failed).then_some("Co v přehledu není") }
}

/// The bar has no room for the button: the ⋯ menu offers it.
pub fn folded(app: &App) -> Option<&'static str> {
    (crate::placebar::above(app) == Some(crate::placebar::Above::Usage) && app.scope_rects.borrow().len() < 3).then(|| button(app.tab())).flatten()
}

/// The pills and, where it fits, the button; what is not here is neither drawn nor reached by keys.
fn rects(app: &App, c: &Canvas, bar: Rect) -> Vec<Rect> {
    let w = PILLS.map(|p| c.measure(p, Font::Small));
    let (y, h) = (bar.cy() - 12.0, 24.0);
    let roomy = 32.0 + w[0] + w[1] + 46.0 <= bar.w;
    let (edge, gap, pad) = if roomy { (16.0, 6.0, 20.0) } else { (6.0, 4.0, 8.0) };
    let most = (bar.w - 2.0 * edge - gap) / 2.0;
    let a = Rect::new(bar.x + edge, y, if roomy { w[0] + pad } else { (w[0] + pad).min(most) }, h);
    let b = Rect::new(a.r() + gap, y, if roomy { w[1] + pad } else { (w[1] + pad).min(most) }, h);
    let mut v = vec![a, b];
    let btn = button(app.tab()).map(|s| Rect::new(b.r() + 12.0, y, c.measure(s, Font::Small) + 24.0, h));
    v.extend(btn.filter(|r| r.r() + 16.0 <= bar.r()));
    v
}

pub fn draw(app: &App, c: &mut Canvas, t: &Theme, bar: Rect) {
    let v = rects(app, c, bar);
    let files = place(app.tab()).is_some_and(|p| p.1);
    for (k, (r, label)) in v.iter().zip(PILLS).enumerate() {
        let ink = crate::paint::pill(app, c, t, k, *r, files == (k == 1));
        c.text(label, r.inset(4.0, 0.0), Font::Small, ink, Align::Center);
    }
    if let (Some(r), Some(label)) = (v.get(2), button(app.tab())) {
        crate::placebar::draw_button(app, c, t, crate::app::Hit::Scope(2), *r, label, true);
        let text = status(app.tab());
        let room = Rect::new(r.r() + 16.0, bar.y, bar.r() - 16.0 - r.r() - 16.0, bar.h);
        // Whole or not at all; the status bar says it too.
        if c.measure(&text, Font::Caption) + 1.0 <= room.w {
            c.text(&text, room, Font::Caption, t.ink3, Align::End);
        }
    }
    *app.scope_rects.borrow_mut() = v;
    c.hline(bar.x, bar.r(), bar.b() - 0.5, t.edge);
}

/// The Podíl cell: a thin bar and the number; only the number in a narrow column. `ink`: of a
/// selected row, which has no other colours.
pub fn cell(app: &App, c: &mut Canvas, t: &Theme, e: &Entry, r: Rect, ink: Color, picked: bool) {
    let (text, part) = share(app.tab(), e);
    let r = r.inset(8.0, 0.0);
    let bar = part.filter(|_| r.w >= 90.0 - 16.0);
    let Some(p) = bar else { return c.text(&text, r, Font::Small, ink, Align::Start) };
    // "méně než 0,1 %" needs the room itself; the bar would be empty anyway.
    if text.len() > 12 {
        return c.text(&text, r, Font::Small, ink, Align::Start);
    }
    // The same length of track in every row, so that the bars can be compared.
    let words = c.measure("aspoň 99 %", Font::Small) + 2.0;
    let track = Rect::new(r.x, r.cy() - 2.0, r.w - words - 8.0, 4.0);
    if track.w >= 30.0 {
        let hc = t.mode == Mode::HighContrast;
        let faint = Color { a: if hc { 0.35 } else if picked { 0.25 } else { 0.10 }, ..if picked { ink } else { t.ink } };
        c.round(track, 2.0, faint);
        c.round(Rect::new(track.x, track.y, (track.w * p.min(1.0)).max(4.0), 4.0), 2.0, if picked { ink } else if hc { t.accent } else { t.accent_glyph });
    }
    c.text(&text, r, Font::Small, ink, Align::End);
}

/// Pill or button `k` of the bar.
pub fn click(app: &mut App, k: usize) {
    match k {
        0 | 1 => set_files(app, k == 1),
        _ => press_button(app),
    }
}

/// The other pill: another view of the same place, so Back does not go through it.
pub fn set_files(app: &mut App, on: bool) {
    let Some((dir, files)) = place(app.tab()) else { return };
    if on == files {
        return;
    }
    crate::win::end_rename(app);
    let t = app.tab_mut();
    t.loc = Loc::Usage { dir, files: on };
    crate::viewstore::enter(t, false);
    (t.scroll, t.scroll_x, t.back) = (0.0, 0.0, None);
    crate::views::reset_columns(app);
    app.reload(None);
    app.invalidate();
}

pub fn press_button(app: &mut App) {
    if app.tab().usage.job.is_some() {
        stop(app);
    } else if app.tab().usage.news.is_some() && button(app.tab()).is_some() {
        let text = missing(app.tab());
        crate::win::tell(app, &text);
    }
}

/// The pills and the button for screen readers: name, and whether it is the chosen one (None: a
/// button).
pub fn labels(app: &App) -> Vec<(&'static str, Option<bool>)> {
    let files = place(app.tab()).is_some_and(|p| p.1);
    [(PILLS[0], Some(!files)), (PILLS[1], Some(files))].into_iter().chain(button(app.tab()).map(|b| (b, None))).collect()
}

// ---- getting there -----------------------------------------------------------------------------------------

/// Whether `p` can be measured: a folder or drive that is there, by path.
pub fn offered(app: &App, p: &Path) -> bool {
    app.pick.is_none() && p.is_absolute() && crate::devices::gone(p.ancestors().last().unwrap_or(p)).is_none() && !fsys::missing(p)
}

pub fn open(app: &mut App, dir: PathBuf) {
    app.go(Loc::Usage { dir, files: false });
}

/// The ⋯ menu's entry: from the overview back to the same folder.
pub fn toggle(app: &mut App) {
    match place(app.tab()) {
        Some((dir, _)) => app.go(Loc::Folder(dir)),
        None => {
            if let Some(d) = app.tab().loc.dir_shown().map(Path::to_path_buf) {
                open(app, d);
            }
        }
    }
}

/// The command palette: the picked folder or drive, else the open one, else the Windows drive.
pub fn from_palette(app: &mut App) {
    let t = app.tab();
    let one = match t.sel.indices()[..] {
        [i] if !t.bin_row(i) => t.entries.get(i).filter(|e| e.is_dir && e.attrs & LINK == 0 && e.path_in(&t.dir()).is_absolute()).map(|_| t.path_of(i)),
        _ => None,
    };
    let windows = || PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())));
    let dir = one.or_else(|| t.loc.dir_shown().map(Path::to_path_buf)).filter(|p| offered(app, p)).unwrap_or_else(windows);
    open(app, dir);
}

/// Hidden items are always listed here, so before they are deleted there is one question more.
pub fn hidden_question(app: &App) -> Option<String> {
    let t = app.tab();
    if !matches!(t.loc, Loc::Usage { .. }) {
        return None;
    }
    let picked: Vec<usize> = t.sel.indices().into_iter().filter(|&i| !t.bin_row(i)).collect();
    let hidden = |&i: &usize| fsys::left_out(t.entries[i].attrs, false);
    if !picked.iter().any(hidden) {
        return None;
    }
    Some(match picked[..] {
        [i] => format!("„{}“ je skrytá položka Windows nebo programů. Přesunout ji do koše?", t.entries[i].name),
        _ => "Ve výběru jsou skryté položky Windows nebo programů. Přesunout je do koše?".into(),
    })
}

/// Said once in a run of fm, when something went to the Bin from here.
pub fn after_recycling() -> crate::undo::After {
    static SAID: AtomicBool = AtomicBool::new(false);
    Box::new(|app, r| {
        if let Some(app) = app
            && !r.cancelled
            && r.failed.is_empty()
            && !r.facts.is_empty()
            && !SAID.swap(true, Ordering::Relaxed)
        {
            app.note("Položky v koši dál zabírají místo. Uvolní se až po vysypání koše.");
        }
    })
}

/// For scripted test windows: what the overview shows.
pub fn dump(app: &App) -> String {
    let t = app.tab();
    let mut s = format!("usage {:?} | {} | measuring {} | button {} folded {}\n", t.loc.title(), status_line(t), t.usage.job.is_some(), button(t).unwrap_or("-"), folded(app).is_some());
    for (i, e) in t.entries.iter().enumerate().take(40) {
        let mark = if t.sel.focus == Some(i) { ">" } else if t.sel.is(i) { "*" } else { " " };
        s += &format!(" {mark}{} | {} | {}\n", e.shown(true), share(t, e).0, size_text(t, e));
    }
    s
}

/// `--usage-demo`: fixed numbers, so that pictures of it do not change with the disk.
pub fn demo(app: &mut App, stage: &str) {
    const GB: u64 = 1 << 30;
    let dir = PathBuf::from(r"C:\");
    let row = |name: &str, is_dir: bool, sum: Sum, is: Is| {
        let e = entry(&dir.join(name), is_dir, if is == Is::Link { 0x410 | LINK } else if is_dir { 0x10 } else { 0x20 }, 134_000_000_000_000_000);
        Line { e: Entry { size: sum.bytes, sized: is == Is::Known, ..as_bin(e, &dir) }, sum, is }
    };
    let s = |gb: f64, files: u64| Sum { bytes: (gb * GB as f64) as u64, files, ..Default::default() };
    let measuring = stage == "measuring";
    let lines = vec![
        row("Users", true, s(173.4, 812_000), if measuring { Is::Measuring } else { Is::Known }),
        row("Program Files", true, s(96.2, 214_000), Is::Known),
        row("Windows", true, s(48.1, 166_000), if measuring { Is::Measuring } else { Is::AtLeast }),
        row("Hry", true, s(33.0, 9_120), Is::Known),
        row("pagefile.sys", false, s(15.6, 1), Is::Known),
        row("ProgramData", true, s(3.1, 40_100), Is::AtLeast),
        row("Práce", true, s(1.5, 5_204), Is::Known),
        row("Temp", true, s(0.05, 12), Is::Known),
        row("System Volume Information", true, Sum::default(), Is::Denied),
        row("Documents and Settings", true, Sum::default(), Is::Link),
        row("Archiv online", true, Sum { online: 120 * GB, files: 3_300, ..Default::default() }, Is::Known),
        row("Odkazy", true, Sum { linked: 6 * GB, ..Default::default() }, Is::Known),
        row("Prázdná", true, Sum::default(), Is::Known),
        row("Recovery", true, Sum::default(), Is::Unsure),
        row("$Recycle.Bin", true, s(2.2, 310), Is::Known),
    ];
    let big = |p: &str, gb: f64| Big { path: p.into(), bytes: (gb * GB as f64) as u64, mtime: 134_000_000_000_000_000, attrs: 0x20 };
    let big = vec![big(r"C:\pagefile.sys", 15.6), big(r"C:\Hry\Data\svet.pak", 12.1), big(r"C:\Users\Eva\Videos\Dovolená 2026.mp4", 9.4), big(r"C:\Users\Eva\Downloads\obraz.iso", 5.8), big(r"C:\Práce\Archiv.zip", 1.1)];
    let phase = if measuring { Phase::Skipped { done: 12, of: 340 } } else { Phase::Idle };
    let n = News { lines, big, phase, denied: 121, restore: true, left: if measuring { 328 } else { 0 }, live: true, done: true, ..Default::default() };
    let t = app.tab_mut();
    t.loc = Loc::Usage { dir, files: stage == "files" };
    crate::viewstore::enter(t, false);
    take(t, n);
    (t.usage.asked, t.usage.taken) = (None, Some(412 * GB));
    if measuring {
        let s = Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) };
        t.usage.job = Some(Job { s: Arc::new(s), hwnd: 0 });
    }
    app.reload(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::View;
    use crate::fsys::SortKey;
    use crate::app::Step;

    /// What is remembered of a drive is shared by all tests: held where one needs it or drops it.
    static REMEMBERED: Mutex<()> = Mutex::new(());

    /// A folder of its own, gone at the end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("fm-usage-app-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }

        fn file(&self, rel: &str, size: usize) -> &Self {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![b'x'; size]).unwrap();
            self
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn window(loc: Loc) -> App {
        let mut app = App::new(loc);
        app.offscreen = true;
        app.reload(None);
        app
    }

    fn over(dir: &Path) -> Loc {
        Loc::Usage { dir: dir.to_path_buf(), files: false }
    }

    /// Windows writes numbers as the user's region does.
    fn cs(s: impl AsRef<str>) -> String {
        s.as_ref().replace('.', ",").replace('\u{a0}', " ").replace(" KB", " kB")
    }

    fn rows(app: &App) -> Vec<(String, String)> {
        app.tab().entries.iter().map(|e| (e.name.clone(), size_text(app.tab(), e))).collect()
    }

    fn focus(app: &mut App, name: &str) -> usize {
        let i = app.tab().entries.iter().position(|e| e.name == name).unwrap_or_else(|| panic!("no {name}"));
        app.tab_mut().sel.select_only(i);
        i
    }

    /// The folder's files by std::fs, links not followed.
    fn recount(d: &Path) -> (u64, u64) {
        std::fs::read_dir(d).unwrap().flatten().fold((0, 0), |(b, n), e| {
            let t = e.file_type().unwrap();
            let more = if t.is_dir() { recount(&e.path()) } else if t.is_file() { (e.metadata().unwrap().len(), 1) } else { (0, 0) };
            (b + more.0, n + more.1)
        })
    }

    fn link(at: &Path, to: &Path) {
        let ok = crate::helper::quiet("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(ok.status.success());
    }

    #[test]
    fn a_walked_folder_is_what_std_counts_and_no_junction_is_followed() {
        let (d, other) = (Dir::new("walk"), Dir::new("walk-other"));
        other.file("daleko.bin", 900_000);
        d.file(r"a\x.bin", 5000).file(r"a\deep\er\y.bin", 7000).file(r"node_modules\m\z.js", 20_000).file("b.txt", 3000).file("empty.txt", 0);
        std::fs::create_dir(d.0.join("nic")).unwrap();
        link(&d.0.join("odkaz"), &other.0);
        let app = window(over(&d.0));
        let t = app.tab();
        let of = |n: &str| t.entries.iter().find(|e| e.name == n).unwrap();
        assert_eq!((total(t).bytes, total(t).files), recount(&d.0));
        // The biggest first, folders and files together; the rest has nothing.
        assert_eq!(t.entries.iter().take(3).map(|e| e.name.as_str()).collect::<Vec<_>>(), ["node_modules", "a", "b.txt"]);
        assert_eq!((share(t, of("odkaz")).0.as_str(), size_text(t, of("odkaz")).as_str()), ("odkaz jinam", "—"));
        assert_eq!(share(t, of("nic")).0, "0 %");
        assert_eq!(share(t, of("a")).0, "34 %");
        assert!(cs(status(t)).starts_with("34,2 kB, 5 souborů, změřeno v"), "{}", status(t));
        assert_eq!(missing(t), "V této složce je započítané všechno.");
        assert_eq!(describe(t, of("a")), format!("{}, podíl 34 %", fsys::format_size(12_000)));
    }

    /// What a walk of `dir` adds up to, in bytes and files.
    fn see(svc: Option<Weak<Service>>, dir: PathBuf) -> (u64, u64) {
        TREES.lock().unwrap().retain(|t| !under(&t.0, &dir) && !under(&dir, &t.0));
        look(svc, dir)
    }

    /// The same of a folder that may have been walked before.
    fn look(svc: Option<Weak<Service>>, dir: PathBuf) -> (u64, u64) {
        let ask = Ask { dir, svc, covered: false, skipped: true };
        let s = Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) };
        measure(&ask, &s);
        let n = s.slot().news.take().unwrap();
        assert!(n.done && n.error.is_none());
        n.lines.iter().fold((0, 0), |a, l| (a.0 + l.sum.bytes, a.1 + l.sum.files))
    }

    /// A window started as administrator has no index, a stick was never in one.
    #[test]
    fn a_file_with_more_names_counts_once_without_an_index_too() {
        let (d, far) = (Dir::new("names"), Dir::new("names-index"));
        d.file(r"a\pkg.bin", 5000).file(r"a\own.bin", 700).file("b.txt", 300).file(r"c\own.bin", 700);
        std::fs::hard_link(d.0.join(r"a\pkg.bin"), d.0.join(r"c\pkg.bin")).unwrap();
        let app = window(over(&d.0));
        let t = total(app.tab());
        assert_eq!((t.bytes, t.files, t.linked), (6700, 4, 5000));
        assert_eq!(app.tab().entries.iter().map(|e| e.size).sum::<u64>(), 6700);
        // There is an index, but not of this folder.
        let svc = Arc::new(Service::start(vec![far.0.join("disk").to_string_lossy().into_owned()], far.0.join("data"), Box::new(|_| {})));
        assert_eq!(see(Some(Arc::downgrade(&svc)), d.0.clone()), (6700, 4));
        Arc::into_inner(svc).unwrap().stop();
    }

    #[test]
    fn a_link_is_measured_where_it_leads() {
        let (d, other) = (Dir::new("link"), Dir::new("link-other"));
        other.file("x.bin", 5000).file(r"in\y.bin", 700);
        link(&d.0.join("odkaz"), &other.0);
        assert_eq!(see(None, d.0.join("odkaz")), (5700, 2));
        assert_eq!(see(None, d.0.join(r"odkaz\in")), (700, 1));
        // There, too, a file with more names counts once.
        std::fs::hard_link(other.0.join("x.bin"), other.0.join(r"in\x.bin")).unwrap();
        assert_eq!(see(None, d.0.join("odkaz")), (5700, 2));
        let (from, to) = (d.0.join(r"odkaz\x.bin"), d.0.join(r"odkaz\z.bin"));
        std::fs::rename(&from, &to).unwrap();
        changed(&crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::Moved(from, to)], ..Default::default() });
        assert_eq!(look(None, d.0.join("odkaz")), (5700, 2));
    }

    /// Its other names stand in the same tree: moved, it is still the same file.
    #[test]
    fn a_file_with_more_names_counts_once_after_a_move_too() {
        use crate::shell::ops::{Fact, Report};
        let d = Dir::new("moved");
        d.file(r"a\pkg.bin", 5000).file(r"a\sub\deep\x.bin", 900).file(r"b\own.bin", 700).file("one.bin", 40).file(r"b\two.bin", 40);
        std::fs::create_dir(d.0.join("c")).unwrap();
        for (from, to) in [(r"a\pkg.bin", r"c\pkg.bin"), (r"a\sub\deep\x.bin", r"c\x.bin")] {
            std::fs::hard_link(d.0.join(from), d.0.join(to)).unwrap();
        }
        let shift = |from: &str, to: &str| {
            let (from, to) = (d.0.join(from), d.0.join(to));
            std::fs::rename(&from, &to).unwrap();
            changed(&Report { facts: vec![Fact::Moved(from, to)], ..Default::default() });
        };
        assert_eq!(see(None, d.0.clone()), (6680, 5));
        shift(r"a\pkg.bin", r"b\pkg.bin");
        assert_eq!(look(None, d.0.clone()), (6680, 5), "a file");
        shift(r"a\sub", r"b\sub");
        assert_eq!(look(None, d.0.clone()), (6680, 5), "a folder");
        // Another file takes its place before anybody looks.
        shift("one.bin", r"a\one.bin");
        shift(r"b\two.bin", "one.bin");
        assert_eq!(look(None, d.0.clone()), (6680, 5), "two files");
        d.file(r"n\own.bin", 11);
        changed(&Report { made: vec![d.0.join("n")], ..Default::default() });
        shift(r"b\sub", "sub");
        shift("n", r"b\sub");
        assert_eq!(look(None, d.0.clone()), (6691, 6), "two folders");
        assert_eq!(see(None, d.0.clone()), (6691, 6), "measured anew");
    }

    /// npm deletes a folder and makes it again while it is measured.
    #[test]
    fn a_folder_that_is_away_when_its_walk_ends_counts_no_file_twice() {
        let (d, away) = (Dir::new("blink"), Dir::new("blink-away"));
        d.file(r"in\a\pkg.bin", 5000).file(r"in\c\own.bin", 300);
        std::fs::hard_link(d.0.join(r"in\a\pkg.bin"), d.0.join(r"in\c\pkg.bin")).unwrap();
        let (dir, there) = (d.0.join("in"), away.0.join("in"));
        let ask = Ask { dir: dir.clone(), svc: None, covered: false, skipped: true };
        let s = Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) };
        // The last thing a walk says is that it has seen everything; it holds no folder open then.
        let t = Tree::walk(&Win32DirSource, &dir, Some(&*dir.to_string_lossy()).filter(|p| unique_ids(p)), &ask, &s, true, None, &mut |n, _| _ = (n == 6).then(|| std::fs::rename(&dir, &there)));
        assert!(there.exists() && !dir.exists());
        let sum = t.unwrap().usage(&dir, &HashSet::new(), &s).unwrap().total();
        assert_eq!((sum.bytes, sum.files, sum.linked), (5300, 2, 5000));
    }

    /// Behind a link a file is there under a name the index has already, or on another drive, which
    /// numbers its files alike: neither says that it counts somewhere else.
    #[test]
    fn behind_a_link_no_file_counts_elsewhere() {
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let d = Dir::new("behind");
        d.file(r"disk\real\in\pkg.bin", 5000).file(r"disk\real\node_modules\own.bin", 700).file(r"disk\b.txt", 10);
        let disk = d.0.join("disk");
        link(&disk.join("z"), &disk.join("real"));
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let heard = move |e| if matches!(e, fm_index::win::service::Event::Ready { .. }) { _ = tx.lock().unwrap().send(()) };
        let svc = Arc::new(Service::start(vec![disk.to_string_lossy().into_owned()], d.0.join("data"), Box::new(heard)));
        rx.recv_timeout(Duration::from_secs(300)).expect("the index is ready");
        let see = |dir: &str| see(Some(Arc::downgrade(&svc)), disk.join(dir));
        // Measured and remembered, a folder the index leaves out.
        let nm = disk.join(r"real\node_modules");
        let id = Win32DirSource.open_dir(&nm.to_string_lossy()).map(|h| {
            let mut id = 0;
            Win32DirSource.read_batch(&h, true, &mut Default::default(), &mut |e| id = e.file_id).unwrap();
            id
        });
        let total = Total { sum: Sum::of(0x20, 700), big: Vec::new(), denied: 0, files: vec![(id.unwrap(), 700, 0x20)], at: Instant::now() };
        let key = nm.to_string_lossy().to_lowercase();
        TOTALS.lock().unwrap().insert(key.clone(), Arc::new(total));
        assert_eq!([see("z"), see(r"z\in"), see(r"z\node_modules")], [(5700, 2), (5000, 1), (700, 1)]);
        TOTALS.lock().unwrap().remove(&key);
        Arc::into_inner(svc).unwrap().stop();
    }

    /// A disk with some folders; `answer` says what comes of listing one: a file is in it, or none.
    struct Slow<F> {
        folders: usize,
        answer: F,
        /// When the last answer came, and the longest time between two.
        last: Mutex<(Instant, Duration)>,
    }

    impl<F: Fn(&str) -> std::io::Result<bool> + Send + Sync> DirSource for Slow<F> {
        type Handle = String;
        type Scratch = ();

        fn open_dir(&self, path: &str) -> std::io::Result<String> {
            Ok(path.to_string())
        }

        fn root_info(&self, _: &String) -> std::io::Result<RootInfo> {
            Ok(RootInfo::default())
        }

        fn read_batch(&self, dir: &String, restart: bool, _: &mut (), emit: &mut dyn FnMut(DirEntryRef<'_>)) -> std::io::Result<bool> {
            let mut item = |name: &str, attrs: u32| emit(DirEntryRef { name, attrs, size: 1, mtime: 0, file_id: 0, reparse_tag: 0 });
            if restart && dir.ends_with("disk") {
                (0..self.folders).for_each(|n| item(&n.to_string(), 0x10));
            } else if restart {
                let some = (self.answer)(dir);
                let mut last = self.last.lock().unwrap();
                *last = (Instant::now(), last.1.max(last.0.elapsed()));
                if some? {
                    item("f", 0x20);
                }
            }
            Ok(restart)
        }
    }

    /// What a walk that rests said each time: whether the disk is silent. `told` once it was; and the
    /// longest time it had no answer.
    fn silence(folders: usize, told: &AtomicBool, answer: impl Fn(&str) -> std::io::Result<bool> + Send + Sync) -> (Vec<bool>, Duration) {
        let ask = Ask { dir: PathBuf::new(), svc: None, covered: false, skipped: true };
        let s = Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) };
        let src = Slow { folders, answer, last: Mutex::new((Instant::now(), Duration::ZERO)) };
        let mut said = Vec::new();
        let mut on = |_, silent| {
            said.push(silent);
            told.fetch_or(silent, Ordering::Relaxed);
        };
        let t = Tree::walk(&src, Path::new(r"Q:\disk"), None, &ask, &s, true, None, &mut on).unwrap();
        assert!(t.index.len() > folders);
        (said, src.last.into_inner().unwrap().1)
    }

    /// Neither one that takes long for each folder, nor one whose folders are empty.
    #[test]
    fn a_disk_that_is_only_busy_is_not_called_silent() {
        for (folders, takes, some) in [(4, SILENT * 27 / 50, true), (30, SILENT / 12, false)] {
            let told = AtomicBool::new(false);
            let begun = Instant::now();
            let (_, longest) = silence(folders, &told, |_| {
                std::thread::sleep(takes);
                Ok(some)
            });
            assert!(begun.elapsed() > SILENT);
            // On a computer that stood still meanwhile it did not answer for that long.
            assert!(!told.into_inner() || longest >= SILENT, "the longest answer took {longest:?}");
        }
    }

    #[test]
    fn a_disk_that_does_not_answer_is_called_silent() {
        let told = AtomicBool::new(false);
        let begun = Instant::now();
        let (said, longest) = silence(4, &told, |dir| {
            while dir.ends_with('2') && !told.load(Ordering::Relaxed) && begun.elapsed() < Duration::from_secs(300) {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(true)
        });
        assert!(longest >= SILENT && said.contains(&true));
        assert_eq!(said.last(), Some(&false), "it answered in the end");
    }

    /// A stick that dies tries long and then says that it could not; so does a server that is gone.
    /// That is no answer, however many of them come, and what is said once stays.
    #[test]
    fn a_disk_that_only_fails_after_a_while_is_called_silent() {
        for code in [1117, 64] {
            let told = AtomicBool::new(false);
            let (said, _) = silence(8, &told, |_| {
                std::thread::sleep(if told.load(Ordering::Relaxed) { SILENT / 5 } else { SILENT * 3 / 5 });
                Err(std::io::Error::from_raw_os_error(code))
            });
            let first = said.iter().position(|&s| s).unwrap_or_else(|| panic!("{code}: nothing was said"));
            assert!(said[first..].iter().all(|&s| s), "{code}: {said:?}");
        }
    }

    #[test]
    fn walking_in_up_and_back_keeps_the_place() {
        let d = Dir::new("steps");
        d.file(r"a\x.bin", 5000).file(r"a\in\y.bin", 7000).file("b.txt", 3000);
        let mut app = window(over(&d.0));
        let i = focus(&mut app, "a");
        app.open(i, false);
        assert_eq!(app.tab().loc, over(&d.0.join("a")));
        assert_eq!(rows(&app).len(), 2);
        // From the tree walked before: a row and the inside of it say the same.
        assert_eq!(total(app.tab()).bytes, 12_000);
        app.up();
        assert_eq!((&app.tab().loc, app.tab().focused_name().as_deref()), (&over(&d.0), Some("a")));
        focus(&mut app, "b.txt");
        app.go(Loc::Folder(d.0.clone()));
        app.back();
        assert_eq!((&app.tab().loc, app.tab().focused_name().as_deref()), (&over(&d.0), Some("b.txt")));
        assert_eq!((app.tab().view, app.tab().sort, app.tab().asc), (View::List, SortKey::Size, false));
        // ⋯: the same folder, and the overview again.
        toggle(&mut app);
        assert_eq!(app.tab().loc, Loc::Folder(d.0.clone()));
        toggle(&mut app);
        assert_eq!(app.tab().loc, over(&d.0));
        // Off a drive.
        app.tab_mut().loc = over(Path::new(r"Q:\"));
        app.up();
        assert_eq!(app.tab().loc, Loc::Computer);
    }

    #[test]
    fn the_other_pill_is_no_step_of_the_history() {
        let d = Dir::new("pills");
        d.file(r"a\x.bin", 5000).file(r"a\in\y.bin", 7000).file("b.txt", 3000);
        let mut app = window(over(&d.0));
        let steps = |a: &App| (a.tab().hist.can_back(), a.tab().hist.can_forward());
        let before = steps(&app);
        click(&mut app, 1);
        assert_eq!(app.tab().loc, Loc::Usage { dir: d.0.clone(), files: true });
        assert_eq!(rows(&app).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["y.bin", "x.bin", "b.txt"]);
        assert_eq!(app.tab().path_of(0), d.0.join(r"a\in\y.bin"));
        assert_eq!(status_line(app.tab()), format!("3 největší soubory, dohromady {}", fsys::format_size(15_000)));
        assert_eq!(steps(&app), before);
        let cols: Vec<SortKey> = crate::columns::choices(&app);
        assert!(!cols.contains(&SortKey::Share) && cols.contains(&SortKey::Location));
        click(&mut app, 0);
        assert_eq!(rows(&app).len(), 2);
        assert!(crate::columns::choices(&app).contains(&SortKey::Share));
        app.go(Loc::Folder(d.0.clone()));
        assert!(!crate::columns::choices(&app).contains(&SortKey::Share), "only offered here");
    }

    #[test]
    fn links_and_refused_folders_open_normally_and_the_bin_is_the_real_one() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        demo(&mut app, "folders");
        let row = |app: &App, n: &str| app.tab().entries.iter().position(|e| e.name == n).unwrap();
        let at = |app: &App, n: &str| crate::shellns::loc_of(app, row(app, n));
        assert_eq!(at(&app, "Users"), Some(over(Path::new(r"C:\Users"))));
        assert_eq!(at(&app, "Documents and Settings"), Some(Loc::Folder(r"C:\Documents and Settings".into())));
        assert_eq!(at(&app, "System Volume Information"), Some(Loc::Folder(r"C:\System Volume Information".into())));
        assert_eq!(at(&app, "pagefile.sys"), None);
        // The bin: nothing touches the folder its files are in.
        let bin = row(&app, "$Recycle.Bin");
        assert_eq!(app.tab().entries[bin].shown(true), "Koš");
        assert!(matches!(crate::shellns::loc_of(&app, bin), Some(Loc::Shell { id, .. }) if crate::shellns::is_recycle_bin(&id)));
        app.tab_mut().sel.select_only(bin);
        assert!(app.tab().selected_paths().is_empty() && crate::shellns::selection(&app).is_none() && crate::shellns::selected_files(&app).is_none());
        app.tab_mut().sel.select_all();
        assert_eq!(app.tab().selected_paths().len(), app.tab().entries.len() - 1);
        crate::win::begin_rename(&mut app);
        assert!(app.batch.as_ref().is_none_or(|b| !b.items.contains(&PathBuf::from(r"C:\$Recycle.Bin"))));
    }

    #[test]
    fn rows_say_what_is_not_known() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        demo(&mut app, "folders");
        let t = app.tab();
        let say = |n: &str| {
            let e = t.entries.iter().find(|e| e.name == n).unwrap();
            (cs(share(t, e).0), cs(size_text(t, e)))
        };
        let is = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(say("Users"), is("42 %", "173 GB"));
        assert_eq!(say("Windows"), is("aspoň 12 %", "aspoň 48,1 GB"));
        assert_eq!(say("Práce").0, "0,4 %");
        assert_eq!(say("Temp").0, "méně než 0,1 %");
        assert_eq!(say("System Volume Information"), is("není přístup", "—"));
        assert_eq!(say("Documents and Settings"), is("odkaz jinam", "—"));
        assert_eq!(say("Archiv online").0, "jen online");
        assert_eq!(say("Odkazy").0, "započítáno jinde");
        assert_eq!(say("Recovery"), is("—", "—"));
        assert!(cs(status(t)).starts_with("Obsazeno 412 GB, v přehledu 37"), "{}", status(t));
        assert!(status(t).contains(", nezařazeno 3"), "{}", status(t));
        let m = cs(missing(t));
        for part in [
            "Na disku ",
            "je obsazeno 412 GB, přehled z toho vysvětluje 37",
            "tvoří hlavně:\n• složky, do kterých Soubory nemají přístup (121), například System Volume Information s body obnovení\n• zaokrouhlení souborů",
            "V přehledu se nepočítá:\n• soubory, které jsou jen online: 120 GB\n• další názvy téhož souboru: 6,00 GB",
        ] {
            assert!(m.contains(part), "{part} in {m}");
        }
        assert!(!m.contains("nezměřily"));
        // More than is taken.
        app.tab_mut().usage.taken = Some(300 << 30);
        let t = app.tab();
        assert!(missing(t).starts_with("Přehled dává dohromady o 7"), "{}", missing(t));
        assert!(cs(status(t)).starts_with("Obsazeno 300 GB") && !status(t).contains("nezařazeno"));
        demo(&mut app, "measuring");
        assert_eq!(status(app.tab()), "Měří se složky mimo index… 12 z 340");
        assert_eq!(button(app.tab()), Some("Zastavit"));
        // Also where no column says that it is measured.
        assert_eq!(cs(size_text(app.tab(), &app.tab().entries[0])), "aspoň 173 GB");
        press_button(&mut app);
        assert_eq!((button(app.tab()), app.tab().usage.job.is_some()), (Some("Co v přehledu není"), false));
        assert!(missing(app.tab()).contains("• složky, které se zatím nezměřily (328)"));
        let users = &app.tab().entries[0];
        assert_eq!(cs(size_text(app.tab(), &app.tab().entries[1])), "96,2 GB");
        assert_eq!((users.name.as_str(), cs(size_text(app.tab(), users)).as_str()), ("Users", "aspoň 173 GB"));
    }

    /// In the bottom bar: "nezařazeno 3…" would read like another number.
    #[test]
    fn numbers_are_whole_or_not_there() {
        use crate::paint::{PATH_MIN, bar_text, slots_of};
        // Text is measured with the real fonts.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.relayout();
        demo(&mut app, "folders");
        let whole = status_line(app.tab());
        let parts: Vec<&str> = whole.split(", ").collect();
        let mut seen = HashSet::new();
        for strip in [false, true] {
            if strip {
                crate::progress::fake("run:42");
            }
            for (w, view) in (260..=1700).step_by(7).flat_map(|w| [View::List, View::Icons].map(|v| (w as f32, v))) {
                app.tab_mut().view = view;
                app.lay.status = crate::geom::Rect::new(208.0, 670.0, w, 30.0);
                app.lay.card = crate::geom::Rect::new(208.0, 48.0, w, 652.0);
                let (text, b) = (bar_text(&app, 0).0, slots_of(&app, 0));
                let at = format!("{w} {view:?} {strip} {text} {b:?}");
                let n = (1..=3).find(|&n| text == parts[..n].join(", ")).unwrap_or_else(|| panic!("{at}"));
                // Beside the strip also not there at all.
                assert!(b.count.w >= app.gfx().unwrap().measure(&text, Font::Caption) - 0.01 || strip && b.count.w == 0.0, "{at}");
                assert!(n == 1 || b.path_end - 220.0 >= PATH_MIN - 0.01, "the path keeps its place: {at}");
                seen.insert(n);
            }
        }
        assert_eq!(seen.len(), 3);
        // A comma in a folder's name ends nothing.
        app.lay.status.w = 400.0;
        app.tab_mut().usage.news.as_mut().unwrap().phase = Phase::Walk { at: "Fotky, videa a další velmi dlouhý název složky".into(), seen: 12_000 };
        assert_eq!(bar_text(&app, 0).0, status_line(app.tab()));
    }

    #[test]
    fn a_stopped_or_left_measurement_says_nothing_more() {
        let d = Dir::new("late");
        d.file("b.txt", 3000);
        let mut app = window(over(&d.0));
        let s = Arc::new(Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) });
        app.tab_mut().usage.job = Some(Job { s: s.clone(), hwnd: 0 });
        let id = app.tab().id;
        app.go(Loc::Folder(d.0.clone()));
        assert!(s.stopped() && s.token.is_cancelled(), "leaving ends the work");
        s.slot().news = Some(News { lines: Vec::new(), done: true, ..Default::default() });
        arrived(&mut app, id, &s);
        assert!(app.tab().usage.news.is_none());
        assert_eq!(app.tab().entries.len(), 1);
        // Stopped before anything was measured: not a 0.
        app.go(over(&d.0));
        let u = &mut app.tab_mut().usage;
        (u.stopped, u.news) = (true, Some(News { done: true, ..Default::default() }));
        assert_eq!(status(app.tab()), "Měření je zastavené");
        assert_eq!(missing(app.tab()), "Měření je zastavené. Znovu ho spustíte klávesou F5.");
        // The folder is gone: nothing was measured, so there is nothing to say about it either.
        let app = window(over(&d.0.join("neni")));
        assert!(app.tab().error.is_some());
        assert_eq!((missing(app.tab()).as_str(), labels(&app).len()), ("", 2));
    }

    /// A package manager links its cache into every project; none of these folders is in the index.
    #[test]
    fn a_file_with_names_in_several_skipped_folders_counts_once() {
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let d = Dir::new("once");
        const PKG: u64 = 2_000_000;
        d.file(r"disk\a\node_modules\pkg.bin", PKG as usize).file(r"disk\a\node_modules\own.bin", 1000).file(r"disk\a.txt", 10);
        for p in ["b", "c"] {
            d.file(&format!(r"disk\{p}\node_modules\own.bin"), 3000).file(&format!(r"disk\{p}\{p}.txt"), 500);
            std::fs::hard_link(d.0.join(r"disk\a\node_modules\pkg.bin"), d.0.join(format!(r"disk\{p}\node_modules\pkg.bin"))).unwrap();
        }
        let disk = d.0.join("disk");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let heard = move |e| if matches!(e, fm_index::win::service::Event::Ready { .. }) { _ = tx.lock().unwrap().send(()) };
        let svc = Arc::new(Service::start(vec![disk.to_string_lossy().into_owned()], d.0.join("data"), Box::new(heard)));
        rx.recv_timeout(Duration::from_secs(300)).expect("the index is ready");
        // What the overview of `at` comes to: per row bytes and those counted elsewhere; the files.
        let see = |at: &Path| {
            let ask = Ask { dir: at.to_path_buf(), svc: Some(Arc::downgrade(&svc)), covered: true, skipped: true };
            let s = Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) };
            measure(&ask, &s);
            let n = s.slot().news.take().unwrap();
            assert!(n.done && n.left == 0 && n.error.is_none());
            let rows: std::collections::BTreeMap<String, (u64, u64)> = n.lines.iter().map(|l| (l.e.name.clone(), (l.sum.bytes, l.sum.linked))).collect();
            (rows, n.big.iter().filter(|b| b.bytes == PKG).count(), n.lines.iter().map(|l| l.sum.files).sum::<u64>())
        };
        let rows = |v: &[(&str, u64, u64)]| v.iter().map(|r| (r.0.to_string(), (r.1, r.2))).collect::<std::collections::BTreeMap<_, _>>();
        let forget = || {
            TOTALS.lock().unwrap().retain(|p, _| !under(Path::new(p), &disk));
            TREES.lock().unwrap().retain(|t| !under(&t.0, &disk));
        };
        let all = (rows(&[("a", PKG + 1000, 0), ("b", 3500, PKG), ("c", 3500, PKG), ("a.txt", 10, 0)]), 1, 7);
        assert_eq!(see(&disk), all);
        // Inside it is the same as its row, in the folders the index leaves out too.
        let (project, inside) = (disk.join("c"), disk.join(r"c\node_modules"));
        let c = (rows(&[("node_modules", 3000, PKG), ("c.txt", 500, 0)]), 0, 2);
        assert_eq!(see(&project), c);
        assert_eq!(see(&inside), (rows(&[("own.bin", 3000, 0), ("pkg.bin", 0, PKG)]), 0, 1));
        // Whichever is looked at first. Alone nobody knows of the other names.
        forget();
        assert_eq!(see(&inside).0["pkg.bin"], (PKG, 0));
        assert_eq!(see(&project).0["node_modules"], (PKG + 3000, 0));
        assert_eq!(see(&disk), all);
        assert_eq!(see(&project), c);
        assert_eq!(see(&inside).0["pkg.bin"], (0, PKG));
        // Another program deletes the folder it counts in.
        std::fs::remove_dir_all(disk.join("a")).unwrap();
        assert_eq!(see(&project).0["node_modules"], (3000, PKG), "`b` has it now");
        std::fs::remove_dir_all(disk.join("b")).unwrap();
        assert_eq!(see(&project).0["node_modules"], (PKG + 3000, 0));
        assert_eq!(see(&inside).0["pkg.bin"], (PKG, 0));
        forget();
        Arc::into_inner(svc).unwrap().stop();
    }

    #[test]
    fn while_folders_are_measured_the_index_is_asked_as_seldom_as_after() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        demo(&mut app, "measuring");
        let s = app.tab().usage.job.as_ref().unwrap().s.clone();
        assert!(!s.ask_now(REFRESH), "nothing changed");
        assert_eq!(tick(&mut app), None);
        assert!(!s.ask_now(REFRESH - Duration::from_millis(1)));
        assert!(s.ask_now(REFRESH) && !s.ask_now(REFRESH), "the change is kept, and asked about once");
        // What fm did itself is asked about at once, and once.
        app.tab_mut().usage.due = true;
        tick(&mut app);
        tick(&mut app);
        assert!(s.ask_now(Duration::ZERO) && !s.ask_now(REFRESH));
        tick(&mut app);
        assert!(!s.ask_now(Duration::ZERO));
        // The worker ends without having asked: the window does.
        app.tab_mut().usage.due = true;
        tick(&mut app);
        s.slot().news = Some(News { done: true, live: true, ..Default::default() });
        let id = app.tab().id;
        arrived(&mut app, id, &s);
        assert!(app.tab().usage.job.is_none() && app.tab().usage.due);
    }

    #[test]
    fn the_focus_stays_on_its_item_when_rows_change_places() {
        let d = Dir::new("busy");
        d.file("b.txt", 3000).file("c.txt", 1000);
        let mut app = window(over(&d.0));
        focus(&mut app, "c.txt");
        let s = Arc::new(Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) });
        app.tab_mut().usage.job = Some(Job { s: s.clone(), hwnd: 0 });
        let line = |n: &str, bytes: u64| Line { e: Entry { size: bytes, sized: true, ..entry(&d.0.join(n), false, 0x20, 0) }, sum: Sum { bytes, files: 1, ..Default::default() }, is: Is::Known };
        s.slot().news = Some(News { lines: vec![line("b.txt", 3000), line("c.txt", 9000)], done: true, ..Default::default() });
        let id = app.tab().id;
        arrived(&mut app, id, &s);
        assert_eq!((rows(&app)[0].0.as_str(), app.tab().focused_name().as_deref()), ("c.txt", Some("c.txt")));
    }

    #[test]
    fn deleted_and_renamed_items_leave_the_numbers_right() {
        let d = Dir::new("ops");
        d.file(r"a\x.bin", 5000).file("b.txt", 3000).file("c.txt", 1000);
        let mut app = window(over(&d.0));
        // An operation that deleted, moved or made this.
        let did = |app: &mut App, paths: &[&str]| {
            changed(&crate::shell::ops::Report { nuked: paths.iter().map(|p| d.0.join(p)).collect(), ..Default::default() });
            after_operation(app);
        };
        std::fs::remove_file(d.0.join("b.txt")).unwrap();
        d.file(r"novy\n.bin", 9000);
        did(&mut app, &["b.txt", "novy"]);
        assert_eq!(rows(&app).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["novy", "a", "c.txt"]);
        assert_eq!(total(app.tab()).bytes, 15_000);
        std::fs::rename(d.0.join("c.txt"), d.0.join("d.txt")).unwrap();
        after_rename(&mut app, &d.0.join("c.txt"), "d.txt");
        show(&mut app);
        assert_eq!(rows(&app)[2].0, "d.txt");
        // Deeper than shown, as among the biggest files: gone, and back again (an undo).
        let deep = d.0.join(r"novy\n.bin");
        std::fs::rename(&deep, d.0.join("n.stranou")).unwrap();
        set_files(&mut app, true);
        did(&mut app, &[r"novy\n.bin", "n.stranou"]);
        assert!(app.tab().entries.iter().all(|e| e.name != "n.bin"));
        std::fs::rename(d.0.join("n.stranou"), &deep).unwrap();
        did(&mut app, &["n.stranou", r"novy\n.bin"]);
        assert_eq!((rows(&app)[0].0.as_str(), rows(&app).len()), ("n.bin", 3));
        set_files(&mut app, false);
        // Measured anew on F5.
        d.file("e.txt", 50_000);
        app.ask_again();
        app.reload(None);
        assert_eq!(rows(&app)[0].0, "e.txt");
    }

    /// Listing a changed folder again must not lose what fm's lists leave out: Windows' own hidden
    /// files, links, folders without access.
    #[test]
    fn what_lists_leave_out_stays_in_the_numbers() {
        use windows::Win32::Storage::FileSystem::*;
        let (d, other) = (Dir::new("protected"), Dir::new("protected-other"));
        other.file("daleko.bin", 900_000);
        d.file(r"in\skryty.sys", 7000).file(r"in\a.txt", 100).file(r"in\Slozka\x.bin", 4000).file("b.txt", 3000);
        link(&d.0.join(r"in\odkaz"), &other.0);
        for p in [r"in\skryty.sys", r"in\Slozka"] {
            let p = fsys::wide(&d.0.join(p).to_string_lossy());
            unsafe { SetFileAttributesW(windows::core::PCWSTR(p.as_ptr()), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) }.unwrap();
        }
        let mut app = window(over(&d.0));
        let was = (rows(&app), total(app.tab()));
        assert_eq!(was.1.bytes, 14_100);
        d.file(r"in\c.txt", 50);
        changed(&crate::shell::ops::Report { made: vec![d.0.join(r"in\c.txt")], ..Default::default() });
        after_operation(&mut app);
        assert_eq!((total(app.tab()).bytes, total(app.tab()).files), (14_150, was.1.files + 1));
        // A folder whose name changed only in its case, and one that became a file.
        std::fs::rename(d.0.join(r"in\a.txt"), d.0.join(r"in\A.TXT")).unwrap();
        std::fs::remove_file(d.0.join(r"in\c.txt")).unwrap();
        std::fs::create_dir(d.0.join(r"in\c.txt")).unwrap();
        d.file(r"in\c.txt\y.bin", 60);
        changed(&crate::shell::ops::Report { made: vec![d.0.join(r"in\c.txt")], ..Default::default() });
        after_operation(&mut app);
        assert_eq!((total(app.tab()).bytes, total(app.tab()).files), (14_160, was.1.files + 1));
        // What goes to the bin of a walked drive still takes its space there.
        std::fs::create_dir_all(d.0.join("bin")).unwrap();
        std::fs::rename(d.0.join("b.txt"), d.0.join(r"bin\$Rx.txt")).unwrap();
        let facts = vec![crate::shell::ops::Fact::NewDir(d.0.join("bin")), crate::shell::ops::Fact::Recycled(d.0.join("b.txt"), d.0.join(r"bin\$Rx.txt"))];
        changed(&crate::shell::ops::Report { facts, ..Default::default() });
        after_operation(&mut app);
        assert_eq!((total(app.tab()).bytes, total(app.tab()).files), (14_160, was.1.files + 1));
    }

    /// By the engine's own reports: a move into a folder of the same name, cancelled halfway, then
    /// to its end.
    #[test]
    fn half_a_move_is_counted_as_it_is_on_the_disk() {
        use crate::shell::ops::{self, Item, Kind};
        const REPLACE: u32 = windows::Win32::UI::Shell::FOF_NOCONFIRMATION.0 as u32;
        let d = Dir::new("half");
        d.file(r"b\x\stare.bin", 500);
        for i in 0..40 {
            d.file(&format!(r"a\x\{i}.bin"), 1000 + i);
        }
        let mut app = window(over(&d.0));
        for cancel in [true, false] {
            let (x, b) = (d.0.join(r"a\x"), d.0.join("b"));
            let (_, r) = crate::progress::tests::as_operation(move |done, _| cancel && done >= 5, move |_| ops::silent(Kind::Move, &[Item::into(x, &b)], REPLACE));
            assert_eq!(r.cancelled, cancel, "{r:?}");
            changed(&r);
            after_operation(&mut app);
            let on_disk = |n: &str| recount(&d.0.join(n)).0;
            let mut want = vec![("a", on_disk("a")), ("b", on_disk("b"))];
            want.sort_by_key(|x| std::cmp::Reverse(x.1));
            assert_eq!(app.tab().entries.iter().map(|e| (&*e.name, e.size)).collect::<Vec<_>>(), want, "{r:?}");
            assert!(!cancel || want.iter().all(|x| x.1 > 500), "it was not halfway: {want:?}");
        }
        assert_eq!(recount(&d.0.join("a")), (0, 0));
    }

    fn shared() -> Shared {
        Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) }
    }

    /// npm takes a folder away before its turn comes: the others are measured, and the worker comes to an end.
    #[test]
    fn a_skipped_folder_that_does_not_open_holds_nothing_up() {
        let d = Dir::new("holds-up");
        d.file(r"b\node_modules\x.bin", 5000);
        let row = |n: &str| fm_index::usage::Row { name: n.into(), is_dir: true, attrs: 0x10, mtime: 0, sum: Sum::default() };
        let skipped = ["a", "b"].iter().enumerate().map(|(k, n)| (k, d.0.join(n).join("node_modules").to_string_lossy().into_owned())).collect();
        let base = Usage { rows: vec![row("a"), row("b")], skipped, denied_known: true, ..Default::default() };
        let s = shared();
        indexed(&Ask { dir: d.0.clone(), svc: None, covered: true, skipped: true }, &s, base);
        let n = s.slot().news.take().unwrap();
        assert!(n.done && n.left == 0, "left {}", n.left);
        assert_eq!(n.lines.iter().map(|l| (&*l.e.name, l.sum.bytes)).max_by_key(|l| l.1), Some(("b", 5000)));
    }

    #[test]
    fn a_folder_that_is_being_renamed_is_waited_for() {
        let d = Dir::new("waits");
        d.file(r"a\b\x.bin", 5000);
        let dir = d.0.clone();
        crate::preview::hold::tests::waits(&d.0.join("a"), move || {
            let s = shared();
            walk(&Ask { dir, svc: None, covered: false, skipped: true }, &s);
            assert_eq!(s.slot().news.take().unwrap().lines[0].sum.bytes, 5000);
        });
    }

    /// Another folder came to the path of one that was measured: what is known by the path is the old one's.
    #[test]
    fn what_was_measured_does_not_stay_at_the_path() {
        use crate::shell::ops::{Fact, Report};
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let d = Dir::new("path");
        d.file(r"foto\in\x.bin", 5000).file(r"nove\in\y.bin", 700);
        let shift = |from: &str, to: &str| {
            let (from, to) = (d.0.join(from), d.0.join(to));
            std::fs::rename(&from, &to).unwrap();
            changed(&Report { facts: vec![Fact::Moved(from, to)], ..Default::default() });
        };
        let total = |p: &str| d.0.join(p).to_string_lossy().to_lowercase();
        let put = |p: &str| _ = TOTALS.lock().unwrap().insert(total(p), Arc::new(Total { sum: Default::default(), big: Vec::new(), denied: 0, files: Vec::new(), at: Instant::now() }));
        assert_eq!((see(None, d.0.join("foto")), look(None, d.0.join(r"foto\in"))), ((5000, 1), (5000, 1)));
        [r"foto\node_modules", r"jinde\node_modules"].into_iter().for_each(put);
        shift("foto", "stare");
        shift("nove", "foto");
        assert_eq!((look(None, d.0.join("foto")), look(None, d.0.join(r"foto\in"))), ((700, 1), (700, 1)));
        assert_eq!([r"foto\node_modules", r"jinde\node_modules"].map(|p| TOTALS.lock().unwrap().remove(&total(p)).is_some()), [false, true]);
        // One that was deleted and made anew, the folder above it too.
        d.file(r"foto\in\z.bin", 11);
        changed(&Report { nuked: vec![d.0.clone()], ..Default::default() });
        assert_eq!(look(None, d.0.join("foto")), (711, 2));
    }

    /// The same below the folder that was measured, on a stick, where a file has no number.
    #[test]
    fn folders_that_changed_names_on_a_stick_do_not_change_contents() {
        use crate::shell::ops::{Fact, Report};
        // Walked before, or while the operation ran: then it may have seen the new names already.
        for meanwhile in [false, true] {
            let d = Dir::new("swap");
            d.file(r"a\x.bin", 5000).file(r"b\y.bin", 700);
            let (ask, s) = (Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true }, shared());
            let walk = || Tree::walk(&FindSource, &d.0, None, &ask, &s, false, None, &mut |_, _| ()).unwrap();
            let mut t = walk();
            let (mut facts, began) = (Vec::new(), Some(Instant::now()));
            for (from, to) in [("a", "~"), ("b", "a"), ("~", "b")] {
                std::fs::rename(d.0.join(from), d.0.join(to)).unwrap();
                facts.push(Fact::Moved(d.0.join(from), d.0.join(to)));
            }
            if meanwhile {
                t = walk();
            }
            changed(&Report { facts, began, ..Default::default() });
            t.follow(&s);
            let u = t.usage(&d.0, &HashSet::new(), &s).unwrap();
            let mut rows: Vec<_> = u.rows.iter().map(|r| (&*r.name, r.sum.bytes)).collect();
            rows.sort();
            assert_eq!(rows, [("a", 700), ("b", 5000)], "meanwhile: {meanwhile}");
        }
    }

    /// A folder fm renames or moves in what was walked is the same one: nobody reads it again. (That one more
    /// file is in it shows that.)
    #[test]
    fn a_walked_folder_is_not_read_again_for_its_new_name() {
        use crate::shell::ops::{Fact, Report};
        let d = Dir::new("led");
        d.file(r"a\in\x.bin", 5000).file(r"b\y.bin", 700);
        let shift = |from: &str, to: &str| {
            std::fs::rename(d.0.join(from), d.0.join(to)).unwrap();
            changed(&Report { facts: vec![Fact::Moved(d.0.join(from), d.0.join(to))], ..Default::default() });
        };
        let (ask, s) = (Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true }, shared());
        let id = d.0.to_string_lossy().into_owned();
        for ids in [None, Some(&*id)] {
            let mut t = if ids.is_some() { Tree::walk(&Win32DirSource, &d.0, ids, &ask, &s, false, None, &mut |_, _| ()) } else { Tree::walk(&FindSource, &d.0, None, &ask, &s, false, None, &mut |_, _| ()) }.unwrap();
            d.file(r"a\in\potaji.bin", 9);
            shift("a", "c");
            shift(r"c\in", r"b\sem");
            t.follow(&s);
            let u = t.usage(&d.0, &HashSet::new(), &s).unwrap();
            let mut rows: Vec<_> = u.rows.iter().map(|r| (&*r.name, r.sum.bytes)).collect();
            rows.sort();
            assert_eq!(rows, [("b", 5700), ("c", 0)]);
            shift(r"b\sem", r"c\in");
            shift("c", "a");
            std::fs::remove_file(d.0.join(r"a\in\potaji.bin")).unwrap();
        }
    }

    /// The same in one whose name ends in a dot: an operation says its exact path, the tree has the plain one.
    #[test]
    fn a_walked_folder_without_a_twin_goes_along_too() {
        use crate::shell::ops::{Fact, Report};
        let d = Dir::new("led-dot");
        let dir = d.0.join("D.");
        let real = |p: &str| PathBuf::from(format!(r"\\?\{}\{p}", dir.display()));
        for (p, n) in [("a", 5000), ("b", 700)] {
            std::fs::create_dir_all(real(p)).unwrap();
            std::fs::write(real(p).join("x.bin"), vec![0; n]).unwrap();
        }
        let (ask, s) = (Ask { dir: dir.clone(), svc: None, covered: false, skipped: true }, shared());
        let mut t = Tree::walk(&FindSource, &dir, None, &ask, &s, false, None, &mut |_, _| ()).unwrap();
        std::fs::write(real("a").join("potaji.bin"), [0; 9]).unwrap();
        for (from, to) in [("a", "c"), ("b", "a")] {
            std::fs::rename(real(from), real(to)).unwrap();
            changed(&Report { facts: vec![Fact::Moved(real(from), real(to))], ..Default::default() });
        }
        t.follow(&s);
        let u = t.usage(&dir, &HashSet::new(), &s).unwrap();
        let mut rows: Vec<_> = u.rows.iter().map(|r| (&*r.name, r.sum.bytes)).collect();
        rows.sort();
        assert_eq!(rows, [("a", 700), ("c", 5000)]);
    }

    /// What came into a walked folder is read like everything else: not while an operation has it, and not
    /// after a stop.
    #[test]
    fn what_came_into_a_walked_folder_is_read_only_when_nothing_moves_it() {
        use crate::shell::ops::{Fact, Report};
        let d = Dir::new("came");
        d.file(r"tam\a.bin", 700).file(r"jinde\in\deep\x.bin", 5000);
        let (ask, s) = (Ask { dir: d.0.join("tam"), svc: None, covered: false, skipped: true }, shared());
        let mut t = Tree::walk(&FindSource, &ask.dir, None, &ask, &s, false, None, &mut |_, _| ()).unwrap();
        std::fs::rename(d.0.join("jinde"), d.0.join(r"tam\sem")).unwrap();
        changed(&Report { facts: vec![Fact::Moved(d.0.join("jinde"), d.0.join(r"tam\sem"))], ..Default::default() });
        // Stopped in the middle, nothing of it stays, and the next one reads all.
        s.stop.store(true, Ordering::Relaxed);
        t.follow(&s);
        assert_eq!(t.index.lookup(&d.0.join(r"tam\sem").to_string_lossy()), None);
        let (s, root) = (shared(), ask.dir.clone());
        crate::preview::hold::tests::waits(&d.0.join(r"tam\sem\in"), move || {
            t.follow(&s);
            assert_eq!(t.usage(&root, &HashSet::new(), &s).unwrap().total().bytes, 5700);
        });
    }

    /// What fm changed inside a folder counts also when the folder, or the one above it, got another name before
    /// the tree was asked again.
    #[test]
    fn what_changed_in_a_folder_before_its_rename_is_counted() {
        use crate::shell::ops::{Fact, Report};
        for (ids, from, to) in [(false, "a", "c"), (false, r"a\in", r"a\sem"), (true, "a", "c"), (true, r"a\in", r"b\sem")] {
            let d = Dir::new("inside");
            d.file(r"a\in\film.bin", 5000).file(r"a\in\x.bin", 700).file(r"b\y.bin", 30);
            let (ask, s) = (Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true }, shared());
            let id = d.0.to_string_lossy().into_owned();
            let mut t = if ids { Tree::walk(&Win32DirSource, &d.0, Some(&id), &ask, &s, false, None, &mut |_, _| ()) } else { Tree::walk(&FindSource, &d.0, None, &ask, &s, false, None, &mut |_, _| ()) }.unwrap();
            std::fs::remove_file(d.0.join(r"a\in\film.bin")).unwrap();
            d.file(r"a\in\nove.bin", 9);
            changed(&Report { nuked: vec![d.0.join(r"a\in\film.bin")], made: vec![d.0.join(r"a\in\nove.bin")], ..Default::default() });
            std::fs::rename(d.0.join(from), d.0.join(to)).unwrap();
            changed(&Report { facts: vec![Fact::Moved(d.0.join(from), d.0.join(to))], ..Default::default() });
            t.follow(&s);
            let u = t.usage(&d.0, &HashSet::new(), &s).unwrap();
            assert_eq!((u.total().bytes, u.total().files), recount(&d.0), "{from} to {to}, ids: {ids}");
            assert!(u.big.iter().all(|b| Path::new(&b.path).exists()), "{:?}", u.big.iter().map(|b| &b.path).collect::<Vec<_>>());
        }
    }

    /// A folder with changes that cannot be listed at the moment: the tree says nothing, rather than leave out what
    /// it should have brought, and has it right the next time.
    #[test]
    fn a_change_that_cannot_be_read_yet_is_not_forgotten() {
        use crate::shell::ops::{Fact, Report};
        let d = Dir::new("notyet");
        d.file(r"a\film.bin", 5000).file(r"a\x.bin", 700).file("y.bin", 30);
        let (ask, s) = (Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true }, shared());
        let mut t = Tree::walk(&FindSource, &d.0, None, &ask, &s, false, None, &mut |_, _| ()).unwrap();
        std::fs::remove_file(d.0.join(r"a\film.bin")).unwrap();
        changed(&Report { nuked: vec![d.0.join(r"a\film.bin")], ..Default::default() });
        std::fs::rename(d.0.join("a"), d.0.join("c")).unwrap();
        changed(&Report { facts: vec![Fact::Moved(d.0.join("a"), d.0.join("c"))], ..Default::default() });
        fsys::HANGS.set(1);
        assert!(!t.follow(&s));
        assert_eq!(fsys::HANGS.get(), 0);
        assert!(t.follow(&s));
        let u = t.usage(&d.0, &HashSet::new(), &s).unwrap();
        assert_eq!((u.total().bytes, u.total().files), recount(&d.0));
    }

    /// A file replaced inside a folder that was merged, while the tree with both is still being walked, or was
    /// walked before.
    #[test]
    fn a_file_replaced_in_a_merged_folder_is_counted() {
        use crate::shell::ops::Report;
        for unsure in [false, true] {
            let d = Dir::new("mergedin");
            d.file(r"Fotky\2023\1.jpg", 2000).file(r"Fotky\2023\2.jpg", 700);
            let (ask, s) = (Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true }, shared());
            let mut t = Tree::walk(&FindSource, &d.0, None, &ask, &s, false, None, &mut |_, _| ()).unwrap();
            d.file(r"Fotky\2023\1.jpg", 20000);
            let replaced = if unsure { Vec::new() } else { vec![d.0.join(r"Fotky\2023\1.jpg")] };
            changed(&Report { made: vec![d.0.join("Fotky")], replaced, unsure, ..Default::default() });
            assert!(t.follow(&s));
            let u = t.usage(&d.0, &HashSet::new(), &s).unwrap();
            assert_eq!((u.total().bytes, u.total().files), recount(&d.0), "unsure: {unsure}");
        }
    }

    /// The measured folder goes into the bin while it is walked: it does not come back as a finished result.
    #[test]
    fn a_folder_deleted_while_it_is_walked_does_not_come_back() {
        let d = Dir::new("goneaway");
        d.file(r"Archiv\a\x.bin", 5000).file(r"Archiv\z\y.bin", 700);
        let dir = d.0.join("Archiv");
        // It gets as far as `z`.
        let away = crate::preview::let_go([&*dir.join("z")]);
        let (ask, s) = (Ask { dir: dir.clone(), svc: None, covered: false, skipped: true }, Arc::new(shared()));
        let its = s.clone();
        let t = std::thread::spawn(move || walk(&ask, &its));
        std::thread::sleep(Duration::from_millis(500));
        std::fs::rename(&dir, d.0.join("pryc")).unwrap();
        drop(away);
        t.join().unwrap();
        let n = s.slot().news.take().unwrap();
        assert!(n.lines.is_empty() && n.error.is_some(), "{} lines", n.lines.len());
        assert!(trees_with(&dir).is_empty());
    }

    /// A folder renamed while the tree reads it: what was read of it is wrong, and the window hears of the
    /// operation before the worker's last word. It has the tree asked once more.
    #[test]
    fn a_folder_renamed_while_it_is_read_is_asked_about_again() {
        use crate::shell::ops::{Fact, Report};
        let (d, far) = (Dir::new("midway"), Dir::new("midway-far"));
        d.file("b.txt", 30);
        let mut app = Box::new(window(over(&d.0)));
        crate::win::stand_in(&mut app);
        far.file(r"Filmy\a\x.bin", 5000).file(r"Filmy\z\y.bin", 700);
        let shift = |from: PathBuf, to: PathBuf| {
            let began = Some(Instant::now());
            std::fs::rename(&from, &to).unwrap();
            changed(&Report { facts: vec![Fact::Moved(from, to)], began, ..Default::default() });
        };
        shift(far.0.join("Filmy"), d.0.join("Filmy"));
        let (s, id, hwnd) = (Arc::new(shared()), app.tab().id, app.hwnd.0 as isize);
        let u = &mut app.tab_mut().usage;
        (u.job, u.asked) = (Some(Job { s: s.clone(), hwnd }), Some(Instant::now()));
        // It gets as far as `z`.
        let away = crate::preview::let_go([&*d.0.join(r"Filmy\z")]);
        let (ask, its) = (Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true }, s.clone());
        let t = std::thread::spawn(move || measure(&ask, &its));
        std::thread::sleep(Duration::from_millis(500));
        shift(d.0.join("Filmy"), d.0.join("Filmy 2"));
        after_operation(&mut app);
        drop(away);
        t.join().unwrap();
        app.offscreen = false;
        arrived(&mut app, id, &s);
        app.offscreen = true;
        // (Without a message loop the second answer came while the first one was being shown.)
        app.reload(None);
        assert_eq!(app.tab().entries.iter().map(|e| (&*e.name, e.size)).collect::<Vec<_>>(), [("Filmy 2", 5700), ("b.txt", 30)]);
        // „Zastavit“ ends it, whatever fm has changed meanwhile.
        let (s, u) = (Arc::new(shared()), &mut app.tab_mut().usage);
        (u.job, u.asked) = (Some(Job { s: s.clone(), hwnd }), Some(Instant::now()));
        shift(d.0.join("Filmy 2"), d.0.join("Filmy 3"));
        app.offscreen = false;
        stop(&mut app);
        app.offscreen = true;
        app.reload(None);
        assert!(s.stopped() && app.tab().entries[0].name == "Filmy 2", "nothing is measured");
    }

    /// A left-out folder that opens but cannot be read, from the start or further on, counts as one that could
    /// not be read (`indexed`).
    #[test]
    fn a_folder_that_opens_and_cannot_be_read_is_not_a_known_one() {
        for from_the_start in [true, false] {
            let src = Broken { from_the_start };
            let ask = Ask { dir: PathBuf::new(), svc: None, covered: false, skipped: true };
            let root = Path::new(r"Q:\web\node_modules");
            let t = Tree::walk(&src, root, None, &ask, &shared(), true, None, &mut |_, _| ()).unwrap();
            assert_eq!(t.denied.len(), 1, "from the start: {from_the_start}");
            let u = t.usage(root, &HashSet::new(), &shared()).unwrap();
            assert_eq!((u.total().files, u.denied.len()), (u64::from(!from_the_start), 0));
        }
    }

    /// The same for one that came into a walked folder, or is read again there.
    #[test]
    fn a_folder_that_came_and_cannot_be_read_is_not_a_known_one() {
        let d = Dir::new("shut");
        let ask = Ask { dir: d.0.clone(), svc: None, covered: false, skipped: true };
        let mut t = Tree::walk(&FindSource, &d.0, None, &ask, &shared(), false, None, &mut |_, _| ()).unwrap();
        let (root, p) = (t.index.lookup(&d.0.to_string_lossy()).unwrap(), d.0.join("neni"));
        graft(&mut t.index, &mut t.denied, root, &p, &entry(&p, true, 0x10, 0), None, &shared());
        assert_eq!(t.usage(&d.0, &HashSet::new(), &shared()).unwrap().denied, [(0, p.to_string_lossy().into_owned())]);
    }

    struct Broken {
        from_the_start: bool,
    }

    impl DirSource for Broken {
        type Handle = ();
        type Scratch = ();

        fn open_dir(&self, _: &str) -> std::io::Result<()> {
            Ok(())
        }

        fn root_info(&self, _: &()) -> std::io::Result<RootInfo> {
            Ok(RootInfo::default())
        }

        fn read_batch(&self, _: &(), restart: bool, _: &mut (), emit: &mut dyn FnMut(DirEntryRef<'_>)) -> std::io::Result<bool> {
            if self.from_the_start || !restart {
                return Err(std::io::Error::from_raw_os_error(1392));
            }
            emit(DirEntryRef { name: "f", attrs: 0x20, size: 1, mtime: 0, file_id: 0, reparse_tag: 0 });
            Ok(true)
        }
    }

    /// The index hears of a rename a moment after fm has made it. Until then it is asked again, and nothing
    /// is walked; what it never hears of is walked, and its files count there.
    #[test]
    fn a_renamed_folder_waits_for_the_index() {
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let d = Dir::new("heard");
        d.file(r"disk\web\a\x.bin", 5000).file(r"disk\web\b.txt", 700);
        let disk = d.0.join("disk");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let heard = move |e| if matches!(e, fm_index::win::service::Event::Ready { .. }) { _ = tx.lock().unwrap().send(()) };
        let svc = Arc::new(Service::start(vec![disk.to_string_lossy().into_owned()], d.0.join("data"), Box::new(heard)));
        rx.recv_timeout(Duration::from_secs(300)).expect("the index is ready");
        let letter = disk.to_string_lossy().chars().next().unwrap();
        // It is deaf from here on.
        assert!(svc.release(letter, Duration::from_secs(300)));
        let shift = |from: &str, to: &str| std::fs::rename(disk.join(from), disk.join(to)).unwrap();
        let of = |n: &News| n.lines.iter().map(|l| (l.sum.bytes, l.sum.linked)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        shift("web", "web1");
        let ask = |to: &str| Ask { dir: disk.join(to), svc: Some(Arc::downgrade(&svc)), covered: true, skipped: true };
        let s = shared();
        measure(&ask("web1"), &s);
        let n = s.slot().news.take().unwrap();
        assert!(n.done && !n.live);
        assert_eq!(of(&n), (5700, 0), "its files are not somewhere else");
        // By fm itself.
        shift("web1", "web2");
        changed(&crate::shell::ops::Report { facts: vec![crate::shell::ops::Fact::Moved(disk.join("web1"), disk.join("web2"))], ..Default::default() });
        let s = Arc::new(shared());
        let (a, s2) = (ask("web2"), s.clone());
        let t = std::thread::spawn(move || measure(&a, &s2));
        std::thread::sleep(Duration::from_millis(400));
        assert!(s.slot().news.is_none(), "the disk is not read meanwhile");
        svc.resume(letter);
        t.join().unwrap();
        let n = s.slot().news.take().unwrap();
        assert!(n.done && n.live);
        assert_eq!(of(&n), (5700, 0));
        Arc::into_inner(svc).unwrap().stop();
    }

    /// Pulled out without a word: another one may come under its letter.
    #[test]
    fn a_drive_that_is_gone_takes_what_was_walked_along() {
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let (d, link) = crate::links::tests::elsewhere("usage-out");
        let there = [d.0.join("tady"), link.join("tam")];
        let low = |p: &Path| p.to_string_lossy().to_lowercase();
        let go = || {
            for p in &there {
                let tree = Tree { root: p.clone(), index: Index::new(), denied: Vec::new(), links: false, own: false, elsewhere: HashSet::new(), asof: Instant::now(), read: Instant::now() };
                TREES.lock().unwrap().push((p.clone(), Arc::new(Mutex::new(tree))));
                TOTALS.lock().unwrap().insert(low(p), Arc::new(Total { sum: Default::default(), big: Vec::new(), denied: 0, files: Vec::new(), at: Instant::now() }));
            }
            crate::win::follow_drives_in(&mut App::new(Loc::Computer), fsys::gone);
            let left = there.each_ref().map(|p| (TREES.lock().unwrap().iter().any(|t| t.0 == *p), TOTALS.lock().unwrap().contains_key(&low(p))));
            TREES.lock().unwrap().retain(|t| !there.contains(&t.0));
            TOTALS.lock().unwrap().remove(&low(&there[0]));
            left
        };
        // (Only two walks are kept: that of another test may push this one out.)
        let left = (0..20).map(|_| go()).find(|l| l[0].0).unwrap();
        assert_eq!(left, [(true, true), (false, false)]);
    }

    #[test]
    fn a_removed_drive_takes_the_walk_with_it() {
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let d = Dir::new("eject");
        d.file("b.txt", 3000);
        let mut app = window(over(&d.0));
        let s = Arc::new(Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) });
        app.tab_mut().usage.job = Some(Job { s: s.clone(), hwnd: 0 });
        let root = fsys::root_key(&d.0).unwrap();
        leave_drive(app.tab_mut(), &root);
        forget_drive(&root);
        assert!(trees_with(&d.0).is_empty());
        assert!(s.stopped() && app.tab().usage.job.is_none());
    }

    #[test]
    fn a_walk_behind_a_link_ends_with_the_drive_too() {
        let (_d, link) = crate::links::tests::elsewhere("usage");
        let mut app = App::new(Loc::Computer);
        app.tab_mut().loc = over(&link.join("a"));
        let s = Arc::new(Shared { slot: Default::default(), stop: AtomicBool::new(false), token: CancelToken::new(), again: AtomicBool::new(false), due: AtomicBool::new(false) });
        app.tab_mut().usage.job = Some(Job { s: s.clone(), hwnd: 0 });
        let _alone = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let p = link.join("b").to_string_lossy().into_owned();
        TOTALS.lock().unwrap().insert(p.clone(), Arc::new(Total { sum: Default::default(), big: Vec::new(), denied: 0, files: Vec::new(), at: Instant::now() }));
        for (root, over) in [(r"M:\", false), (r"N:\", true)] {
            leave_drive(app.tab_mut(), root);
            forget_drive(root);
            assert_eq!((s.stopped(), app.tab().usage.job.is_none(), !TOTALS.lock().unwrap().contains_key(&p)), (over, over, over));
        }
    }

    #[test]
    fn sizes_of_an_ordinary_folder_never_land_in_an_overview() {
        let d = Dir::new("sizes");
        d.file(r"a\x.bin", 5000);
        let app = window(over(&d.0));
        crate::search::request_sizes(&app);
        assert_eq!(rows(&app), [("a".to_string(), fsys::format_size(5000))]);
    }

    #[test]
    fn a_saved_window_opens_the_plain_folder() {
        assert_eq!(crate::session::place_text(&over(Path::new(r"C:\x"))), "folder\tC:\\x");
        let app = window(over(Path::new(r"X:\neni")));
        assert_eq!(Step::of(app.tab()).loc, over(Path::new(r"X:\neni")), "the closed tab's history keeps it");
        assert_eq!(crate::address::text_of(&app), r"X:\neni");
        assert!(app.tab().error.is_some());
    }

    #[test]
    fn hidden_items_ask_once_more() {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        demo(&mut app, "folders");
        let hide = |app: &mut App, n: &str| {
            let i = focus(app, n);
            app.tab_mut().entries[i].attrs |= 2;
        };
        focus(&mut app, "Users");
        assert_eq!(hidden_question(&app), None);
        hide(&mut app, "ProgramData");
        assert_eq!(hidden_question(&app).unwrap(), "„ProgramData“ je skrytá položka Windows nebo programů. Přesunout ji do koše?");
        app.tab_mut().sel.select_all();
        assert_eq!(hidden_question(&app).unwrap(), "Ve výběru jsou skryté položky Windows nebo programů. Přesunout je do koše?");
    }

    #[test]
    fn words_for_numbers() {
        let gb = 1u64 << 30;
        assert_eq!([percent(0, gb), percent(1, gb), percent(gb / 250, gb), percent(gb / 3, gb), percent(gb, gb)].map(cs), ["0 %", "méně než 0,1 %", "0,4 %", "33 %", "100 %"]);
        assert_eq!([at_word("9:05"), at_word("14:05"), at_word("2:00"), at_word("20:15"), at_word("15:00")], ["v", "ve", "ve", "ve", "v"]);
        assert_eq!([files_word(1), files_word(3), files_word(48_312)].map(cs), ["1 soubor", "3 soubory", "48 312 souborů"]);
        assert_eq!(biggest(200), "200 největších souborů");
    }
}
