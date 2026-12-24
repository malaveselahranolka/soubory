//! Running file operations: what runs, how far it is and what the user may do about it.
//! An operation (`Op`) is one call of `undo::spawn`, however many passes of the shell's engine it
//! takes. The engine reports to an object of ours (`engine::Dialog`) on the operation's own
//! thread, and a pause, a wait or a cancel takes hold there. Every operation has an anchor: a
//! hidden window that owns the questions about it, so that the fm window stays usable meanwhile
//! and may close without them.
use crate::fsys;
use crate::shell::ops::{Item, Kind};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::*, System::Threading::*, UI::Input::KeyboardAndMouse::*, UI::WindowsAndMessaging::*};
use windows::core::w;

mod engine;
pub use engine::watch;

/// What an operation is about to do, known before its thread starts.
#[derive(Clone, Default)]
pub struct Plan {
    pub kind: Option<Kind>,
    pub sources: Vec<PathBuf>,
    pub target: Option<PathBuf>,
}

impl Plan {
    fn of(kind: Kind, items: &[Item]) -> Plan {
        let target = items.first().and_then(|i| i.dir.clone()).filter(|d| items.iter().all(|i| i.dir.as_ref() == Some(d)));
        Plan { kind: Some(kind), sources: items.iter().map(|i| i.src.clone()).collect(), target }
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
    /// The last word from the engine.
    heard: Option<Instant>,
    clock: Clock,
}

impl State {
    fn now(&self) -> Now {
        match () {
            _ if self.cancel => Now::Cancelling,
            _ if self.asking => Now::Asking,
            _ if self.rights || self.native => Now::Windows,
            _ if self.waits.is_some() => Now::Waiting,
            _ if self.paused => Now::Paused,
            _ if self.phase == Phase::Running => Now::Running,
            _ => Now::Preparing,
        }
    }
}

pub struct Op {
    id: u64,
    /// "kopírování 312 položek", as the notes call it.
    pub what: String,
    /// Ctrl+Z (true) or Ctrl+Y of it.
    back: Option<bool>,
    anchor: isize,
    born: Instant,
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

impl Op {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.s.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        let _ = unsafe { SetEvent(self.wake.0) };
    }

    /// Its thread waits a moment, or until something about it changes. Messages sent to the
    /// thread's windows are answered meanwhile: a broadcast must not stand still with a pause.
    fn wait(&self) {
        unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[self.wake.0]), 250, QS_SENDMESSAGE, MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0));
            let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PEEK_MESSAGE_REMOVE_TYPE(QS_SENDMESSAGE.0 << 16));
        }
    }

    /// The operations that started before this one and have not ended.
    fn earlier(&self) -> Vec<Arc<Op>> {
        self.list.lock().unwrap().iter().filter(|o| o.id < self.id && !o.lock().over).cloned().collect()
    }

    fn anchor(&self) -> HWND {
        HWND(self.anchor as *mut _)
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
            born: Instant::now(),
            s: Mutex::new(State { plan, held: HELD.with(|h| h.get()), native: !crate::win::hub().is_invalid() && crate::win::windows().is_empty(), ..Default::default() }),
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

/// Hub timer: it runs only while an operation does.
pub const TIMER: usize = 0xC7;

pub fn tick() {
    let ops = all();
    if ops.is_empty() {
        let _ = unsafe { KillTimer(Some(crate::win::hub()), TIMER) };
    }
    for op in &ops {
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

/// It has ended (UI thread).
pub fn end(op: &Op) {
    op.list.lock().unwrap().retain(|o| o.id != op.id);
    let _ = unsafe { DestroyWindow(op.anchor()) };
}

fn all() -> Vec<Arc<Op>> {
    LIST.with(|l| l.lock().unwrap().clone())
}

/// What runs: Ctrl+Z would reach past it to an older step.
pub fn running() -> Option<Arc<Op>> {
    all().pop()
}

fn mine() -> Option<Arc<Op>> {
    MINE.with(|m| m.borrow().clone())
}

/// The user cancelled the operation of this thread.
pub fn cancelled() -> bool {
    mine().is_some_and(|o| o.lock().cancel)
}

/// While it lives, a question of this thread's operation is open.
pub fn asking() -> impl Drop {
    struct Asking(Option<Arc<Op>>);
    impl Drop for Asking {
        fn drop(&mut self) {
            if let Some(o) = &self.0 {
                o.lock().asking = false;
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
            o.lock().rights = on;
        }
    };
    set(true);
    let r = f(window(owner));
    set(false);
    r
}

/// Before the first pass over `items`. A deletion or a move of what an earlier copy still has to
/// read waits for that copy, or "copy, then delete for good" would lose what was not read yet.
pub fn ready(kind: Kind, items: &[Item]) {
    let Some(op) = mine() else { return };
    let plan = Plan::of(kind, items);
    let place = plan.target.as_deref().map(place_text);
    op.change(|s| {
        s.plan = plan;
        s.place = place;
    });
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
mod tests;
