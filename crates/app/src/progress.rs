//! Running file operations: what runs, how far it is and what the user may do about it.
//! An operation (`Op`) is one call of `undo::spawn`, however many passes of the shell's engine it
//! takes. The engine reports to an object of ours (`engine::Dialog`) on the operation's own
//! thread, and a pause, a wait or a cancel takes hold there. Every operation has an anchor: a
//! hidden window that owns the questions about it, so that the fm window stays usable meanwhile
//! and may close without them.
//! The windows show what `tick` last took down (`SHOWN`): a strip in the bottom bar and the panel it
//! opens (`view`).
use crate::fsys;
use crate::shell::ops::{Item, Kind, Report};
use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::*, System::Threading::*, UI::Input::KeyboardAndMouse::*, UI::WindowsAndMessaging::*};
use windows::core::{BOOL, w};

mod engine;
pub mod view;
mod words;
pub use engine::watch;
pub use words::{Do, Row, Strip, percent};

/// What an operation is about to do, known before its thread starts.
#[derive(Clone, Default)]
pub struct Plan {
    pub kind: Option<Kind>,
    pub sources: Vec<PathBuf>,
    pub target: Option<PathBuf>,
    /// It turns the sources in their files: whoever reads one of them waits for it.
    pub turns: bool,
}

impl Plan {
    fn of(kind: Kind, items: &[Item]) -> Plan {
        let target = items.first().and_then(|i| i.dir.clone()).filter(|d| items.iter().all(|i| i.dir.as_ref() == Some(d)));
        Plan { kind: Some(kind), sources: items.iter().map(|i| i.src.clone()).collect(), target, ..Default::default() }
    }

    /// The drives it reads and writes.
    fn drives(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sources.iter().chain(&self.target).filter_map(|p| fsys::root_key(p)).collect();
        v.sort();
        v.dedup();
        v
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Phase {
    /// The engine has said nothing yet.
    #[default]
    None,
    Counting,
    Running,
}

/// What an operation is doing, as the user sees it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Now {
    Preparing,
    Running,
    Paused,
    Waiting,
    Asking,
    Cancelling,
    /// In a window of Windows' own.
    Windows,
}

#[derive(Clone, Default)]
struct State {
    plan: Plan,
    /// "do složky Záloha".
    place: Option<String>,
    /// Work of fm's own, without the shell's engine (`own`): its title, and the item it is at.
    own: Option<(String, String)>,
    // Set by the user.
    cancel: bool,
    paused: bool,
    /// "Spustit hned": it waits for nobody any more.
    go: bool,
    /// The source program stands still until it ends (`droptarget::handed_over`).
    held: bool,
    // Said by the operation's thread.
    phase: Phase,
    /// The engine has reported to us, there is something to show.
    seen: bool,
    asking: bool,
    /// The try with an administrator's rights: in Windows' windows.
    rights: bool,
    /// No fm window is left: Windows' own progress window shows it from now on.
    native: bool,
    /// That could not be had, an fm window must open.
    unseen: bool,
    /// The one it waits for: its name and size.
    waits: Option<(String, u64)>,
    /// Its turn in the queue has come once.
    started: bool,
    over: bool,
    /// So far and in all.
    points: (u64, u64),
    bytes: (u64, u64),
    items: (u64, u64),
    /// The last word from the engine, or of what is done around it (`speaks`).
    heard: Option<Instant>,
    /// A share is among its places.
    server: bool,
    /// None: it is old enough to be seen.
    born: Option<Instant>,
    clock: Clock,
}

impl State {
    fn now(&self) -> Now {
        match () {
            _ if self.cancel => Now::Cancelling,
            _ if self.asking => Now::Asking,
            // Windows' window shows the engine's work alone.
            _ if self.rights || self.native && self.own.is_none() => Now::Windows,
            _ if self.waits.is_some() => Now::Waiting,
            _ if self.paused => Now::Paused,
            _ if self.phase == Phase::Running => Now::Running,
            _ => Now::Preparing,
        }
    }

    /// The engine says something. What follows a silence counts its time anew: that one says nothing
    /// about the rest.
    fn hears(&mut self) {
        if self.stands().is_some() {
            self.clock.marks.clear();
        }
        self.heard = Some(Instant::now());
    }

    /// It goes on, or there was a reason for the silence till now: no disk that does not answer. (Of its
    /// own work fm does not say that: one item may take long.)
    fn speaks(&mut self) {
        self.hears();
        if self.own.is_some() {
            self.heard = None;
        }
    }

    fn load(&self) -> Load {
        let drives = self.plan.drives();
        let writes = match self.plan.kind {
            Some(Kind::Copy) => true,
            Some(Kind::Move) => drives.len() > 1,
            _ => false,
        };
        Load { big: writes && (self.bytes.1 >= BIG.0 || self.items.1 >= BIG.1), drives, stands: self.paused || self.asking }
    }

    /// Nothing is said of what ends in a moment, nor of what Windows shows by itself. One that has
    /// not come to the engine for long stands at a disk that does not answer.
    fn shows(&self) -> bool {
        let for_ms = |ms| self.born.is_none_or(|b| b.elapsed() >= Duration::from_millis(ms));
        !self.over && (for_ms(500) && (self.seen || self.waits.is_some()) || for_ms(3000) && self.plan.kind.is_some() && !self.rights)
    }
}

pub struct Op {
    id: u64,
    /// "kopírování 312 položek", as the notes call it.
    pub what: String,
    /// Ctrl+Z (true) or Ctrl+Y of it.
    back: Option<bool>,
    anchor: isize,
    s: Mutex<State>,
    wake: Event,
    list: List,
    /// Called with each report of the engine, on its thread.
    #[cfg(test)]
    hook: Mutex<Option<Box<dyn FnMut(&Op) + Send>>>,
}

/// The operations of one UI thread; tests have one each.
type List = Arc<Mutex<Vec<Arc<Op>>>>;

thread_local! {
    static LIST: List = List::default();
    /// On an operation's thread: the operation.
    static MINE: RefCell<Option<Arc<Op>>> = const { RefCell::new(None) };
    static HELD: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local!(static HOOK: RefCell<Option<Box<dyn FnMut(&Op) + Send>>> = const { RefCell::new(None) });

/// The next operation started on this thread gets this hook.
#[cfg(test)]
pub fn hook_next(f: impl FnMut(&Op) + Send + 'static) {
    HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
}

struct Event(HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}
impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Messages sent to the thread's windows are answered meanwhile: a broadcast must not stand still with
/// a pause.
pub fn wait(on: &[HANDLE], ms: u32) {
    unsafe {
        MsgWaitForMultipleObjectsEx(Some(on), ms, QS_SENDMESSAGE, MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0));
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PEEK_MESSAGE_REMOVE_TYPE(QS_SENDMESSAGE.0 << 16));
    }
}

impl Op {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.s.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// As if the engine were at work.
    #[cfg(test)]
    pub fn runs(&self) {
        self.lock().phase = Phase::Running;
    }

    /// The files it was asked to work on.
    pub fn sources(&self) -> Vec<PathBuf> {
        self.lock().plan.sources.clone()
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        let _ = unsafe { SetEvent(self.wake.0) };
    }

    #[cfg(test)]
    fn hooked(&self) {
        let hook = self.hook.lock().unwrap().take();
        if let Some(mut f) = hook {
            f(self);
            *self.hook.lock().unwrap() = Some(f);
        }
    }

    /// Its thread waits a moment, or until something about it changes.
    fn wait(&self) {
        wait(&[self.wake.0], 250);
    }

    /// The operations that started before this one and have not ended.
    fn earlier(&self) -> Vec<Arc<Op>> {
        self.list.lock().unwrap().iter().filter(|o| o.id < self.id && !o.lock().over).cloned().collect()
    }

    /// What it has to wait for before it writes anything: its name and size. Asked once the engine
    /// has counted; its turn comes once.
    fn queued(&self) -> Option<(String, u64)> {
        let me = {
            let mut s = self.lock();
            if s.phase != Phase::Running || s.started {
                return None;
            }
            s.started = s.held || s.go;
            s.load()
        };
        let earlier = self.earlier();
        let loads: Vec<Load> = earlier.iter().map(|o| o.lock().load()).collect();
        if let (Some(k), false) = (first_of(&me, &loads), self.lock().started) {
            return Some((earlier[k].what.clone(), earlier[k].lock().bytes.1));
        }
        self.lock().started = true;
        None
    }

    fn anchor(&self) -> HWND {
        HWND(self.anchor as *mut _)
    }

    /// The question about it that is open, whoever asks it: a window the anchor owns.
    fn question(&self) -> Option<HWND> {
        unsafe extern "system" fn look(h: HWND, l: LPARAM) -> BOOL {
            let found = unsafe { &mut *(l.0 as *mut (HWND, Option<HWND>)) };
            if unsafe { GetWindow(h, GW_OWNER).is_ok_and(|o| o == found.0) && IsWindowVisible(h).as_bool() } {
                found.1 = Some(h);
            }
            found.1.is_none().into()
        }
        let mut found = (self.anchor(), None);
        if !found.0.is_invalid() {
            let _ = unsafe { EnumWindows(Some(look), LPARAM(&raw mut found as isize)) };
        }
        found.1
    }
}

// ---- a life of an operation ------------------------------------------------------------------------

/// Everything `f` starts holds up another program until it ends: no pause, no queue.
pub fn held(hold: bool, f: impl FnOnce()) {
    HELD.with(|h| h.set(hold));
    f();
    HELD.with(|h| h.set(false));
}

/// An operation starts (UI thread).
pub fn begin(owner: HWND, what: String, back: Option<bool>, plan: Plan) -> Arc<Op> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let op = LIST.with(|list| {
        Arc::new(Op {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            what,
            back,
            anchor: anchor(owner).0 as isize,
            s: Mutex::new(State { plan, held: HELD.with(|h| h.get()), native: !crate::win::hub().is_invalid() && crate::win::windows().is_empty(), born: Some(Instant::now()), ..Default::default() }),
            wake: Event(unsafe { CreateEventW(None, false, false, None) }.unwrap_or_default()),
            list: list.clone(),
            #[cfg(test)]
            hook: Mutex::new(HOOK.with(|h| h.borrow_mut().take())),
        })
    });
    op.list.lock().unwrap().push(op.clone());
    let hub = crate::win::hub();
    if !hub.is_invalid() {
        unsafe { SetTimer(Some(hub), TIMER, 250, None) };
    }
    op
}

// ---- what the windows show ---------------------------------------------------------------------------

/// Of all operations, the same in every window.
#[derive(Clone, Default, PartialEq)]
struct Shown {
    strip: Option<Strip>,
    rows: Vec<Row>,
}

thread_local!(static SHOWN: RefCell<Shown> = RefCell::default());

fn look() -> Shown {
    let mut briefs = Vec::new();
    let mut rows = Vec::new();
    for op in all() {
        let s = op.lock();
        if s.shows() {
            briefs.push(s.brief());
            rows.push(words::row(&op, &s));
        }
    }
    // What needs the user first, or it could be one of "a další 2".
    rows.sort_by_key(|r| r.now != Now::Asking);
    Shown { strip: words::strip_of(&briefs), rows }
}

/// `fm --render --progress`, and tests: an operation in the state `s` ("run:42", "prepare", "pause",
/// "wait", "ask", "windows", "own", "still"), as of now.
pub fn fake(s: &str) {
    let (state, percent) = s.split_once(':').map_or((s, 42), |(a, b)| (a, b.parse().unwrap_or(42)));
    const GB: u64 = 1 << 30;
    let what = ["kopírování 312 položek", "přesun „film.mkv“", "kopírování „Dovolená 2026“", "kopírování 5 položek"][all().len() % 4];
    let op = begin(HWND::default(), what.into(), None, Plan { kind: Some(if what.starts_with('p') { Kind::Move } else { Kind::Copy }), ..Default::default() });
    let mut s = op.lock();
    s.born = None;
    s.seen = true;
    s.place = Some("do složky Záloha".into());
    s.phase = if state == "prepare" { Phase::Counting } else { Phase::Running };
    let at = |of: u64| of * percent / 100;
    s.bytes = if state == "prepare" { (0, 3 * GB + GB / 10) } else { (at(17 * GB), 17 * GB) };
    s.items = if state == "prepare" { (0, 1240) } else { (at(312), 312) };
    s.points = (at(10_000), 10_000);
    s.clock.marks = [(Duration::ZERO, 0, 0), (Duration::from_secs(2 * percent), at(17 * GB), at(10_000))].into();
    match state {
        "pause" => s.paused = true,
        "wait" => s.waits = Some(("kopírování „film.mkv“".into(), 12 * GB + GB * 2 / 5)),
        "ask" => s.asking = true,
        "windows" => s.rights = true,
        "cancel" => s.cancel = true,
        "still" | "still cancel" => (s.heard, s.cancel) = (Instant::now().checked_sub(Duration::from_secs(11)), state != "still"),
        "pack" => s.own = Some(("Balí se do 7Z".into(), "Dovolená 2026.mp4".into())),
        "own" => (s.bytes, s.own) = ((0, 0), Some(("Převádí se 312 obrázků".into(), "Kroměříž 014.heic".into()))),
        _ => {}
    }
    drop(s);
    SHOWN.with(|x| x.replace(look()));
}

/// The strip's words; None while there is nothing to show.
pub fn strip() -> Option<Strip> {
    SHOWN.with(|s| s.borrow().strip.clone())
}

pub fn any() -> bool {
    SHOWN.with(|s| s.borrow().strip.is_some())
}

/// The operations as the panel lists them.
fn rows() -> Vec<Row> {
    SHOWN.with(|s| s.borrow().rows.clone())
}

/// What the user wants of an operation.
fn act(id: u64, what: Do) {
    let Some(op) = all().into_iter().find(|o| o.id == id) else { return };
    match what {
        Do::Pause => op.change(|s| s.paused = true),
        Do::Resume => op.change(|s| {
            // (Where no disk is waited for, none is now.)
            if s.heard.is_some() {
                s.speaks();
            }
            s.paused = false;
        }),
        Do::Start => op.change(|s| s.go = true),
        Do::Show => {
            if let Some(q) = op.question() {
                unsafe {
                    if IsIconic(q).as_bool() {
                        let _ = ShowWindow(q, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(q);
                }
            }
        }
        // The question goes with it: whoever asks it hears "cancel".
        Do::Cancel => {
            op.change(|s| {
                if s.heard.is_some() && s.stands().is_none() {
                    s.speaks();
                }
                s.cancel = true;
            });
            if let Some(q) = op.question() {
                let _ = unsafe { PostMessageW(Some(q), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
    }
}

/// Hub timer: it runs only while an operation does.
pub const TIMER: usize = 0xC7;

/// Takes a new snapshot and lets a screen reader say what changed: once, however many windows there
/// are, in the one that is worked in or else in the operation's own. Returns the new and the old one.
fn renew() -> (Shown, Shown) {
    let new = look();
    let old = SHOWN.with(|s| s.replace(new.clone()));
    for r in &new.rows {
        if let Some(text) = words::said(old.rows.iter().find(|o| o.id == r.id), r) {
            let front = unsafe { GetForegroundWindow() };
            let own = || all().iter().find(|o| o.id == r.id).map(|o| window(o.anchor()));
            if let Some(h) = crate::win::windows().into_iter().find(|h| *h == front).or_else(own) {
                crate::uia::say(h, &text);
            }
        }
    }
    (new, old)
}

pub fn tick() {
    let ops = all();
    if ops.is_empty() {
        let _ = unsafe { KillTimer(Some(crate::win::hub()), TIMER) };
    }
    let (new, old) = renew();
    if new.strip != old.strip {
        crate::win::for_each_app(|a| {
            // An address being typed ends before the strip.
            if new.strip.is_some() != old.strip.is_some() {
                crate::win::position_edits(a);
            }
            a.invalidate();
        });
    }
    if new.rows != old.rows {
        crate::win::for_each_app(view::changed);
    }
    for op in &ops {
        op.follow();
        let mut s = op.lock();
        if std::mem::take(&mut s.unseen) {
            let dir = s.plan.target.clone().or_else(|| s.plan.sources.first()?.parent().map(Path::to_path_buf));
            drop(s);
            let there = crate::win::windows().last().copied();
            let h = there.or_else(|| crate::win::open_window(dir.map_or(crate::app::Loc::Computer, crate::app::Loc::Folder), None, None));
            belong(op, h.unwrap_or_default());
        }
    }
}

impl Op {
    /// Its questions open in the middle of the fm window, also once that has moved.
    fn follow(&self) {
        let (mut r, mut own) = (RECT::default(), RECT::default());
        unsafe {
            let w = window(self.anchor());
            if w == self.anchor() || IsIconic(w).as_bool() || GetWindowRect(w, &mut r).is_err() || GetWindowRect(self.anchor(), &mut own).is_err() || r == own {
                return;
            }
            let _ = SetWindowPos(self.anchor(), None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// The operation belongs to `window`: its questions, and the button in the taskbar.
fn belong(op: &Op, window: HWND) {
    unsafe { SetWindowLongPtrW(op.anchor(), GWLP_HWNDPARENT, window.0 as isize) };
}

/// Its work, on its own thread. The window it gets is the anchor.
pub fn work<R>(op: &Arc<Op>, f: impl FnOnce(HWND) -> R) -> R {
    struct Over(Arc<Op>);
    impl Drop for Over {
        fn drop(&mut self) {
            MINE.with(|m| m.borrow_mut().take());
            self.0.lock().over = true;
            // Whoever waits for it looks again at once.
            for o in self.0.list.lock().unwrap().iter() {
                o.change(|_| {});
            }
        }
    }
    MINE.with(|m| *m.borrow_mut() = Some(op.clone()));
    let _over = Over(op.clone());
    f(op.anchor())
}

/// It has ended (UI thread). Returns the window it belonged to.
pub fn end(op: &Op) -> HWND {
    op.list.lock().unwrap().retain(|o| o.id != op.id);
    crate::preview::written();
    let home = window(op.anchor());
    let _ = unsafe { DestroyWindow(op.anchor()) };
    home
}

/// What is said of it at the end, if anything: it was cancelled in fm, or it took long.
pub fn last_word(op: &Op, r: &Report) -> Option<String> {
    let s = op.lock();
    // Whoever cancelled it, also Windows' own window.
    let torn = (!r.torn.is_empty()).then(|| words::torn_note(&r.torn, r.cancelled, !r.facts.is_empty() && r.half.is_empty()));
    if !r.half.is_empty() {
        let first = torn.or(r.cancelled.then(|| "Zrušeno.".into()));
        return Some(first.into_iter().chain([words::half_note(&r.half)]).collect::<Vec<_>>().join(" "));
    }
    if torn.is_some() {
        return torn;
    }
    if s.cancel && s.own.is_some() {
        return Some(words::stopped_note(s.items));
    }
    if s.cancel {
        return Some(words::cancelled_note(&op.what, s.plan.kind, !r.facts.is_empty(), !r.nuked.is_empty()));
    }
    (s.clock.worked() >= Duration::from_secs(10) && r.failed.is_empty() && !r.cancelled).then(|| format!("Hotovo: {}", op.what))
}

/// What only a screen reader says at the end, when no note does: it was told of the start.
pub fn end_in_words(op: &Op, r: &Report) -> Option<String> {
    let told = SHOWN.with(|s| s.borrow().rows.iter().any(|x| x.id == op.id));
    (told && r.failed.is_empty()).then(|| format!("{}: {}", if r.cancelled { "Zrušeno" } else { "Hotovo" }, op.what))
}

fn all() -> Vec<Arc<Op>> {
    LIST.with(|l| l.lock().unwrap().clone())
}

pub fn running() -> bool {
    !all().is_empty()
}

/// The one that others hear about: one that is not paused before one that is.
fn first() -> Option<Arc<Op>> {
    let mut ops = all();
    ops.sort_by_key(|o| o.lock().now() == Now::Paused);
    ops.into_iter().next()
}

/// Why Ctrl+Z has to wait: it would reach past what runs to an older step.
pub fn no_undo() -> Option<String> {
    first().map(|o| words::no_undo(&o.what, o.lock().now() == Now::Paused))
}

/// Why Windows should not shut down now.
pub fn holds_shutdown() -> Option<String> {
    first().map(|o| words::holds(&o.what, &o.lock()))
}

/// Why these cannot get other names now: work of fm's own has them, or something in them, and knows its
/// files by their paths. (Refused and not put off: what is started meanwhile would go by the old names.)
pub fn no_rename(paths: &[PathBuf]) -> Option<String> {
    let mut busy = all().into_iter().filter(|o| o.has_files());
    busy.find(|o| meet(paths, &o.sources())).map(|o| words::no_undo(&o.what, o.lock().now() == Now::Paused))
}

/// Why the drive `root` cannot be ejected now.
pub fn uses(root: &Path) -> Option<String> {
    let drive = fsys::root_key(root)?;
    all().iter().find_map(|o| {
        let s = o.lock();
        s.plan.sources.iter().chain(&s.plan.target).any(|p| crate::links::on(p, &drive)).then(|| words::in_use(s.plan.kind))
    })
}

/// What fm does with the file right now, as „kopíruje“, when it is what a copy or a move is putting there: it
/// is not whole yet, and nobody else has it open. By its name alone (a copy that got another one is not known,
/// and what only the target has in a folder that is merged is taken for a part of it).
pub fn writes(p: &Path) -> Option<&'static str> {
    let key = PathBuf::from(crate::shell::ops::key(p));
    all().iter().find_map(|o| {
        let s = o.lock();
        // Before its turn it has written nothing, and while it asks it stands between two files.
        if s.phase != Phase::Running || s.waits.is_some() || s.asking || s.plan.sources.iter().any(|p| key.starts_with(crate::shell::ops::key(p))) {
            return None;
        }
        let does = match s.plan.kind? {
            Kind::Copy => "kopíruje",
            Kind::Move => "přesouvá",
            _ => return None,
        };
        let rest = key.strip_prefix(crate::shell::ops::key(s.plan.target.as_ref()?)).ok()?;
        // (Below a folder that is copied as well, and in one of two that were compared.)
        let mut names = s.plan.sources.iter().filter_map(|p| Some(crate::shell::ops::key(Path::new(p.file_name()?))));
        names.any(|n| rest.iter().any(|c| c == &*n)).then_some(does)
    })
}

/// The computer shuts down all the same: whatever runs is cancelled, which takes the halves of files
/// away with it.
pub fn cancel_all() -> Instant {
    all().iter().for_each(|o| act(o.id, Do::Cancel));
    Instant::now()
}

/// Waits for them to end, until 3 s after `since`.
pub fn wait_for_end(since: Instant) {
    while since.elapsed() < Duration::from_secs(3) && all().iter().any(|o| !o.lock().over) {
        wait(&[], 50);
    }
}

fn mine() -> Option<Arc<Op>> {
    MINE.with(|m| m.borrow().clone())
}

/// The user cancelled the operation of this thread.
pub fn cancelled() -> bool {
    mine().is_some_and(|o| o.lock().cancel)
}

/// `f` ends what was begun: for it the operation of this thread is not cancelled, nor paused.
pub fn regardless<R>(f: impl FnOnce() -> R) -> R {
    let op = MINE.with(|m| m.borrow_mut().take());
    let r = f();
    MINE.with(|m| *m.borrow_mut() = op);
    r
}

// Work of fm's own, without the shell's engine (pictures, documents): `undo::run_plan` with a plan
// of no kind that lists the files it reads, or a deletion started meanwhile would not wait for them.
// It never waits in the queue. After the last window it goes on and ends without one.

/// The work of this thread's operation is such. `title`: "Převádí se 12 obrázků", in the panel; the
/// notes and undo have the operation's own words ("převedení 12 obrázků").
pub fn own(title: &str) {
    if let Some(op) = mine() {
        op.lock().own = Some((title.into(), String::new()));
    }
}

/// `done` of `total` items are finished, `name` is the one it is at.
pub fn step(done: usize, total: usize, name: &str) {
    part((done, total), (0, 0), name);
}

/// `step` for work that goes by bytes: so many of them of all, too.
pub fn part((done, total): (usize, usize), bytes: (u64, u64), name: &str) {
    let Some(op) = mine() else { return };
    let mut s = op.lock();
    if let Some(o) = &mut s.own {
        o.1 = name.into();
    }
    // Several threads may say it in another order than they counted.
    let done = if s.items.1 == total as u64 { s.items.0.max(done as u64) } else { done as u64 };
    s.items = (done, total as u64);
    s.points = if bytes.1 > 0 { bytes } else { s.items };
    s.bytes = bytes;
    s.phase = Phase::Running;
    s.seen = true;
    // One item may take long: that is no disk that does not answer.
    s.heard = None;
    s.clock.go();
    let (at, points) = (s.clock.worked(), s.points.0);
    s.clock.mark(at, bytes.0, points);
    #[cfg(test)]
    {
        drop(s);
        op.hooked();
    }
}

thread_local!(static PAUSES: Cell<usize> = const { Cell::new(0) });

/// Changes whenever [`stopped`] has kept this thread waiting: what was found out before may not hold.
pub fn pauses() -> usize {
    PAUSES.get()
}

/// Whether to stop: asked before each item, and within one that takes long. Stays in here while the
/// user has it paused.
pub fn stopped() -> bool {
    let Some(op) = mine() else { return false };
    #[cfg(test)]
    tests::asked();
    loop {
        {
            let mut s = op.lock();
            if s.cancel || !s.paused {
                if !s.cancel && s.phase == Phase::Running {
                    s.clock.go();
                }
                return s.cancel;
            }
            s.clock.stop();
        }
        PAUSES.set(PAUSES.get() + 1);
        op.wait();
    }
}

/// `f` for a thread that helps this one: `step` and `stopped` mean the same operation there.
pub fn helper<R>(f: impl FnOnce() -> R) -> impl FnOnce() -> R {
    let op = mine();
    move || {
        MINE.with(|m| *m.borrow_mut() = op);
        f()
    }
}

/// The work of fm's own that began before this thread's operation, with its files, an undo of such too.
pub fn own_before() -> Vec<Arc<Op>> {
    let Some(op) = mine() else { return Vec::new() };
    op.list.lock().unwrap().iter().filter(|o| o.id < op.id && o.has_files()).cloned().collect()
}

impl Op {
    /// The pictures that fm itself is going to turn back in it, before its thread starts.
    pub fn reads(&self, files: Vec<PathBuf>) {
        let plan = &mut self.lock().plan;
        (plan.turns, plan.sources) = (!files.is_empty(), files);
    }

    pub fn turns(&self) -> bool {
        self.lock().plan.turns
    }

    /// (What the engine does with files has a kind once it is there.)
    fn has_files(&self) -> bool {
        let plan = &self.lock().plan;
        plan.kind.is_none() && !plan.sources.is_empty()
    }

    /// Its step has not come to the undo stack yet (that is done with `end`, in one go).
    pub fn pending(&self) -> bool {
        self.list.lock().unwrap().iter().any(|o| o.id == self.id && o.has_files())
    }
}

/// While it lives, a question of this thread's operation is open.
pub fn asking() -> impl Drop {
    struct Asking(Option<Arc<Op>>);
    impl Drop for Asking {
        fn drop(&mut self) {
            if let Some(o) = &self.0 {
                let mut s = o.lock();
                s.asking = false;
                s.speaks();
            }
        }
    }
    let op = mine();
    if let Some(o) = &op {
        o.lock().asking = true;
    }
    Asking(op)
}

/// The second try of what lacked rights: all of it in Windows' own windows, over the fm window (an
/// administrator's prompt needs one that is seen), with no object of ours.
pub fn by_windows<R>(owner: HWND, f: impl FnOnce(HWND) -> R) -> R {
    let op = mine();
    let set = |on: bool| {
        if let Some(o) = &op {
            let mut s = o.lock();
            s.rights = on;
            s.speaks();
        }
    };
    set(true);
    let r = f(window(owner));
    set(false);
    r
}

/// One of them is on a server.
fn far<'a>(places: impl Iterator<Item = &'a PathBuf>) -> bool {
    let roots: HashSet<String> = places.filter_map(|p| fsys::root_key(p)).collect();
    roots.iter().any(|r| fsys::is_remote(Path::new(r)))
}

/// What is under `places` is looked at before [`ready`].
pub fn looks_at(places: &[PathBuf]) {
    if let Some(op) = mine() {
        let far = far(places.iter());
        op.lock().server |= far;
    }
}

/// Before the first pass over `items`. A deletion or a move of what an earlier copy still has to
/// read waits for that copy, or "copy, then delete for good" would lose what was not read yet.
pub fn ready(kind: Kind, items: &[Item]) {
    let Some(op) = mine() else { return };
    let plan = Plan::of(kind, items);
    let place = plan.target.as_deref().map(place_text);
    // (Here and not by the window that shows it: a drive may take its time to answer that, too.)
    let far = far(items.iter().flat_map(|i| [Some(&i.src), i.dir.as_ref()]).flatten());
    let mut before = op.earlier();
    before.retain(|o| takes_from(&plan, &o.lock().plan));
    op.change(|s| {
        // Of fm's own work this is a part: it goes on reading its files. So does an undo that has
        // pictures to turn back, too.
        if op.back.is_some() && s.plan.kind.is_none() && !s.plan.sources.is_empty() {
            s.plan.sources.extend(plan.sources);
        } else if s.own.is_none() {
            s.plan = plan;
            s.place = place;
        }
    });
    // Also one that is paused or asks: its files are not read yet.
    while let Some(first) = before.iter().find(|o| !o.lock().over) {
        let name = Some((first.what.clone(), first.lock().bytes.1));
        {
            let mut s = op.lock();
            if s.go || s.cancel || s.held {
                break;
            }
            s.waits = name;
        }
        op.wait();
    }
    let mut s = op.lock();
    s.waits = None;
    s.server |= far;
    s.speaks();
}

/// Around the engine: another item was looked at, its disk answers.
pub fn alive() {
    if let Some(op) = mine() {
        op.lock().speaks();
    }
}

/// What comes now does not wait for a disk (but for another program, say), till [`alive`].
pub fn aside() {
    if let Some(op) = mine() {
        op.lock().heard = None;
    }
}

// ---- who waits for whom ------------------------------------------------------------------------------
// Both rules look only at operations that started earlier, so nobody ever waits in a circle.

/// From this many bytes or items on, two copies at once would make one disk jump between them.
const BIG: (u64, u64) = if cfg!(test) { (8 << 20, 50) } else { (256 << 20, 2000) };

/// What the queue looks at.
struct Load {
    /// A copy, or a move to another drive, that is worth waiting for.
    big: bool,
    drives: Vec<String>,
    /// Paused, or its question is open: it holds nobody.
    stands: bool,
}

/// The first of `earlier` that has to end before `me` may write.
fn first_of(me: &Load, earlier: &[Load]) -> Option<usize> {
    if !me.big {
        return None;
    }
    earlier.iter().position(|o| o.big && !o.stands && o.drives.iter().any(|d| me.drives.contains(d)))
}

/// `me` would delete or move away something that `earlier` still has to read.
fn takes_from(me: &Plan, earlier: &Plan) -> bool {
    // What Windows packs for fm has no kind; it reads its sources too.
    if !matches!(me.kind, Some(Kind::Delete | Kind::Recycle | Kind::Move)) || !matches!(earlier.kind, None | Some(Kind::Copy | Kind::Move)) {
        return false;
    }
    meet(&me.sources, &earlier.sources)
}

/// They have the same item, or one inside the other.
fn meet(a: &[PathBuf], b: &[PathBuf]) -> bool {
    let key = crate::shell::ops::key;
    let within = |a: &[PathBuf], b: &[PathBuf]| {
        let b: HashSet<String> = b.iter().map(|p| key(p)).collect();
        a.iter().any(|p| p.ancestors().any(|x| b.contains(&key(x))))
    };
    within(a, b) || within(b, a)
}

/// "do složky Záloha", "na Data (D:)".
fn place_text(dir: &Path) -> String {
    let name = fsys::display_name(dir);
    if dir.parent().is_none() { format!("na {name}") } else { format!("do složky {name}") }
}

// ---- how fast ----------------------------------------------------------------------------------------

/// Bytes and the engine's points over the time in which it really worked.
#[derive(Clone, Default)]
struct Clock {
    worked: Duration,
    since: Option<Instant>,
    /// (worked by then, bytes, points)
    marks: VecDeque<(Duration, u64, u64)>,
}

impl Clock {
    fn go(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }

    fn stop(&mut self) {
        self.worked = self.worked();
        self.since = None;
    }

    fn worked(&self) -> Duration {
        self.worked + self.since.map_or(Duration::ZERO, |s| s.elapsed())
    }

    fn mark(&mut self, at: Duration, bytes: u64, points: u64) {
        // A new pass counts from the start.
        if self.marks.back().is_some_and(|m| m.1 > bytes || m.2 > points) {
            self.marks.clear();
        }
        // The latest one is always kept up to date.
        if self.marks.len() > 1 && at - self.marks[self.marks.len() - 2].0 < Duration::from_millis(250) {
            self.marks.pop_back();
        }
        self.marks.push_back((at, bytes, points));
        while self.marks.len() > 2 && at - self.marks[1].0 >= Duration::from_secs(30) {
            self.marks.pop_front();
        }
    }

    /// Bytes a second over the last 8 s.
    fn speed(&self) -> Option<u64> {
        let last = self.marks.back()?;
        let from = self.marks.iter().rev().find(|m| last.0 - m.0 >= Duration::from_secs(8)).or(self.marks.front())?;
        let t = (last.0 - from.0).as_secs_f64();
        (t >= 1.0).then(|| ((last.1 - from.1) as f64 / t) as u64)
    }

    /// How long the rest will take, by the points (they count small files too) of the last 30 s.
    fn left(&self, total: u64) -> Option<Duration> {
        let (from, last) = (self.marks.front()?, self.marks.back()?);
        let t = (last.0 - from.0).as_secs_f64();
        let done = (last.2 - from.2) as f64;
        (t >= 3.0 && done > 0.0).then(|| Duration::from_secs_f64((total.saturating_sub(last.2) as f64 * t / done).min(1e7)))
    }
}

// ---- the anchor --------------------------------------------------------------------------------------

/// The anchor of an operation started in `owner`, in the same place: questions open in the middle
/// of it. Without a window (tests) there is none.
fn anchor(owner: HWND) -> HWND {
    const CLASS: windows::core::PCWSTR = w!("FmAnchor");
    thread_local!(static KNOWN: Cell<bool> = const { Cell::new(false) });
    unsafe {
        if !IsWindow(Some(owner)).as_bool() {
            return HWND::default();
        }
        if !KNOWN.replace(true) {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(anchor_proc), lpszClassName: CLASS, ..Default::default() });
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(owner, &mut r);
        CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, None, WS_POPUP, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(owner), None, None, None).unwrap_or_default()
    }
}

/// The fm window behind an operation's `owner` (any thread).
pub fn window(owner: HWND) -> HWND {
    unsafe { GetWindow(owner, GW_OWNER) }.unwrap_or(owner)
}

/// What owns a question of `owner`'s: nothing once no window is behind it, or the question would
/// have no button in the taskbar.
pub fn asks(owner: HWND) -> HWND {
    let seen = unsafe { IsWindowVisible(owner).as_bool() || GetWindow(owner, GW_OWNER).is_ok() };
    if seen { owner } else { HWND::default() }
}

/// `hwnd` closes (WM_CLOSE): its operations go on and belong to another fm window. After the last
/// one Windows' own progress window takes over, or nobody would see them; there a paused one goes
/// on, and none stands in the queue (one that must wait for a copy still does).
pub fn window_closing(hwnd: HWND) {
    let next = crate::win::windows().into_iter().rfind(|h| *h != hwnd);
    for op in all().into_iter().filter(|o| window(o.anchor()) == hwnd) {
        belong(&op, next.unwrap_or_default());
        if next.is_none() {
            op.change(|s| (s.native, s.paused, s.started) = (true, false, true));
        }
    }
}

unsafe extern "system" fn anchor_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        // A question closed and Windows made its owner active, which nobody sees.
        if msg == WM_ACTIVATE && w.0 as u32 & 0xFFFF != WA_INACTIVE {
            let _ = PostMessageW(Some(hwnd), WM_APP, WPARAM(0), LPARAM(0));
        }
        if msg == WM_APP && GetActiveWindow() == hwnd {
            let _ = SetActiveWindow(window(hwnd));
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}

#[cfg(test)]
pub mod tests;
