//! Files opened with their programs, and how long fm stays for them. Windows' threads hold the
//! process (`PROC_REF`) while they work in it: a copy, an unpacking, an open Vlastnosti, and fm
//! must not end under those. After a file was opened in a Store app one sometimes holds it for
//! minutes though the program runs long since, and fm could not be quit. The object says who gave a
//! reference back but not what for, so while files are being opened Windows is offered another one
//! ([`LAUNCH_REF`]). What the opening thread itself takes from it holds fm only for a while.
use super::*;
use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// By then a program was started, or its start hangs. (With SEE_MASK_NOASYNC, Windows is done with
/// its part when the call returns.)
const LIMIT: Duration = Duration::from_secs(30);
/// Something of it shows a window: looked at again after this.
const LOOK: Duration = Duration::from_secs(3);
/// On the hub: the time of an opening is up.
pub const TIMER_LAUNCH: usize = 0xE5;

pub(super) static LAUNCH_REF: ProcRef = ProcRef { vtbl: &PROC_REF_VTBL };

#[derive(Default)]
struct Refs {
    /// Openings whose call has not returned.
    calls: usize,
    /// When the last one began.
    since: Option<Instant>,
    /// References taken from LAUNCH_REF and not given back.
    held: usize,
    /// Those of other threads, which may be copying: they took it while a file was being opened. Whose
    /// one is that comes back nobody can tell, so all of these count as work until the last one is back.
    others: usize,
}

static REFS: Mutex<Refs> = Mutex::new(Refs { calls: 0, since: None, held: 0, others: 0 });

fn refs() -> MutexGuard<'static, Refs> {
    REFS.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// This thread is in the call that opens a file.
    static OPENS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Refs {
    fn take(&mut self, opens: bool) {
        self.held += 1;
        self.others += !opens as usize;
    }

    fn give_back(&mut self) {
        self.held = self.held.saturating_sub(1);
        if self.held == 0 {
            self.others = 0;
        }
    }

    /// How many of what holds the process are files being opened, and nothing else.
    fn openings(&self) -> usize {
        self.calls + if self.others > 0 { 0 } else { self.held }
    }

    /// See [`stays`]. `ops`: everything that holds the process.
    fn stay(&self, ops: usize, asked: bool, now: Instant) -> Option<Duration> {
        if ops == 0 {
            return None;
        }
        // A program that has not started yet is waited for, unless fm is told to end.
        if ops > self.openings() || self.calls > 0 && !asked {
            return Some(Duration::MAX);
        }
        self.since.and_then(|s| LIMIT.checked_sub(now.saturating_duration_since(s))).filter(|d| !d.is_zero())
    }
}

/// Held while a file is opened; create it on the UI thread before the worker starts.
pub struct Launch(OpGuard);

impl Launch {
    pub fn new() -> Launch {
        let op = OpGuard::new();
        let mut r = refs();
        (r.calls, r.since) = (r.calls + 1, Some(Instant::now()));
        drop(r);
        offer();
        Launch(op)
    }

    /// `open` is Windows' call.
    pub fn call<R>(self, open: impl FnOnce() -> R) -> R {
        opening(open)
    }
}

/// The same where an extension may crash in it: guard.rs has the [`Launch`] then.
pub fn opening<R>(open: impl FnOnce() -> R) -> R {
    OPENS.with(|o| o.set(true));
    let r = open();
    OPENS.with(|o| o.set(false));
    r
}

impl Drop for Launch {
    fn drop(&mut self) {
        refs().calls -= 1;
        offer();
    }
}

/// Tells Windows which object its threads take now.
pub(super) fn offer() {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock();
    let raw = if refs().calls > 0 { &LAUNCH_REF } else { &PROC_REF } as *const ProcRef as *mut c_void;
    unsafe {
        // Borrowed: SHSetInstanceExplorer keeps the pointer without a reference of its own.
        if let Some(unk) = windows::core::IUnknown::from_raw_borrowed(&raw) {
            SHSetInstanceExplorer(unk);
        }
    }
}

/// A reference is taken from `this`; whether it is one that is counted here.
pub(super) fn taken(this: *mut c_void) -> bool {
    let its = std::ptr::eq(this as *const ProcRef, &LAUNCH_REF);
    if its {
        refs().take(OPENS.with(|o| o.get()));
    }
    its
}

/// The same when it is given back, by whatever thread.
pub(super) fn given_back(this: *mut c_void) -> bool {
    let its = std::ptr::eq(this as *const ProcRef, &LAUNCH_REF);
    if its {
        refs().give_back();
    }
    its
}

/// How many threads that opened nothing may hold the process, besides those counted in [`SHELL`].
pub(super) fn others() -> i32 {
    refs().others as i32
}

/// Only files being opened are left of `ops`.
pub(super) fn only_openings(ops: usize) -> bool {
    ops <= refs().openings()
}

/// What still holds the process without a window: None, it may end; else after what time to look
/// again (`MAX`: WM_APP_OPS_IDLE comes). `asked`: the user or an installer wants it to end.
pub(super) fn stays(asked: bool) -> Option<Duration> {
    let r = refs();
    let ops = OPS.load(std::sync::atomic::Ordering::SeqCst);
    let left = r.stay(ops, asked, Instant::now());
    drop(r);
    left.or_else(|| (ops > 0 && shows_window()).then_some(LOOK))
}

/// A thread that is not the UI thread shows a window: a question, a progress, Vlastnosti. (Not one that
/// cannot be used: Windows' indicator of the keyboard makes such in every process.)
fn shows_window() -> bool {
    unsafe extern "system" fn one(h: HWND, found: LPARAM) -> BOOL {
        unsafe {
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(h, Some(&mut pid));
            let its = pid == GetCurrentProcessId() && tid != GetCurrentThreadId() && IsWindowVisible(h).as_bool() && GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 == 0;
            if its {
                *(found.0 as *mut bool) = true;
            }
            (!its).into()
        }
    }
    let mut found = false;
    let _ = unsafe { EnumWindows(Some(one), LPARAM(&mut found as *mut bool as isize)) };
    found
}

/// Steps of `--dev-keys` for tests/alive.rs, with a thread that holds the process as those of
/// Windows do: `hold:open` one left by an opened file, `hold:work:MS` one that works so long,
/// `hold:both` one that began while a file was being opened, `hold:call` a call that never returns,
/// `hold:window` an opened file's with a window; `hold:old` makes the last opening 25 seconds older.
#[cfg(debug_assertions)]
pub(super) fn dev(step: &str) -> bool {
    unsafe extern "system" fn sleep(ms: *mut c_void) -> u32 {
        std::thread::sleep(Duration::from_millis(ms as u64));
        0
    }
    unsafe extern "system" fn window(_: *mut c_void) -> u32 {
        unsafe {
            let _ = CreateWindowExW(Default::default(), w!("STATIC"), w!("Průběh"), WS_POPUP | WS_VISIBLE, 0, 0, 50, 50, None, None, None, None);
            sleep(4_000_000_000usize as _)
        }
    }
    let thread = |f: unsafe extern "system" fn(*mut c_void) -> u32, ms: usize| unsafe {
        let _ = SHCreateThread(Some(f), Some(ms as *const c_void), CTF_PROCESS_REF as u32, None);
    };
    const LONG: usize = 4_000_000_000;
    let opens = move |f: unsafe extern "system" fn(*mut c_void) -> u32| {
        let l = Launch::new();
        let _ = std::thread::spawn(move || l.call(|| thread(f, LONG))).join();
    };
    match step.strip_prefix("hold:") {
        Some("open") => opens(sleep),
        Some("window") => opens(window),
        Some("both") => {
            let l = Launch::new();
            thread(sleep, LONG);
            drop(l);
        }
        Some("call") => {
            let l = Launch::new();
            std::thread::spawn(move || l.call(|| std::thread::sleep(Duration::from_millis(LONG as u64))));
        }
        Some("old") => {
            let mut r = refs();
            r.since = r.since.and_then(|s| s.checked_sub(Duration::from_secs(25)));
        }
        Some(w) => match w.strip_prefix("work:").and_then(|ms| ms.parse().ok()) {
            Some(ms) => thread(sleep, ms),
            None => return false,
        },
        None => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_opened_files_let_fm_end_and_only_after_a_while() {
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        const WORKS: Option<Duration> = Some(Duration::MAX);
        let mut r = Refs { calls: 1, since: Some(t), ..Default::default() };
        // The call runs: the program is waited for, but not for ever when fm is told to end.
        assert_eq!((r.stay(1, false, at(99)), r.stay(1, true, at(10)), r.stay(1, true, at(31))), (WORKS, Some(Duration::from_secs(20)), None));
        // It left a thread behind.
        r.take(true);
        r.calls = 0;
        assert_eq!((r.stay(1, false, at(10)), r.stay(1, false, at(31))), (Some(Duration::from_secs(20)), None));
        // Something else holds fm too: a copy of its own, a thread of Windows'.
        assert_eq!((r.stay(2, false, at(31)), r.stay(2, true, at(31))), (WORKS, WORKS));
        r.give_back();
        assert_eq!((r.held, r.stay(0, false, t)), (0, None));
        // One of another thread, taken while a file was being opened: whichever ends first, the one
        // left may be a copy.
        r.take(true);
        r.take(false);
        assert_eq!(r.stay(2, true, at(99)), WORKS);
        r.give_back();
        assert_eq!(r.stay(1, true, at(99)), WORKS);
        r.give_back();
        // The one of the file came back first: the copy still counts.
        (r.take(false), r.take(true));
        r.give_back();
        assert_eq!((r.held, r.others), (1, 1));
        r.give_back();
        assert_eq!((r.held, r.others), (0, 0));
        // With the last one the doubt is over.
        r.take(true);
        assert_eq!(r.stay(1, true, at(99)), None);
    }

    /// A thread that holds the process as those of Windows do, until it is told to end.
    fn holds() -> std::sync::mpsc::Sender<()> {
        unsafe extern "system" fn wait(rx: *mut c_void) -> u32 {
            let _ = unsafe { Box::from_raw(rx as *mut std::sync::mpsc::Receiver<()>) }.recv();
            0
        }
        let (tx, rx) = std::sync::mpsc::channel();
        unsafe { SHCreateThread(Some(wait), Some(Box::into_raw(Box::new(rx)) as *const c_void), CTF_PROCESS_REF as u32, None) }.unwrap();
        tx
    }

    /// Items given to Windows while a file is being opened: whichever reference comes back first, they
    /// are waited for until the copy itself is over. The same for a copy that begins while one of an
    /// opened file is still out.
    #[test]
    fn a_copy_of_windows_is_waited_for_beside_an_opened_file() {
        // Nobody else gives anything to Windows meanwhile.
        let _turn = crate::archive::turn();
        crate::win::shell_threads();
        let held = |n: usize| {
            let t = Instant::now();
            while refs().held != n {
                assert!(t.elapsed() < Duration::from_secs(300), "{} held", refs().held);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let paste = || {
            let (tx, rx) = std::sync::mpsc::channel();
            let t = std::thread::spawn(move || crate::archive::hand_over(None, || tx.send(holds()).is_ok()));
            (rx.recv().unwrap(), t)
        };
        let opens = |l: Launch| std::thread::spawn(move || l.call(holds)).join().unwrap();
        // The copy took its reference first.
        let (l, l2) = (Launch::new(), Launch::new());
        let (copy, t) = paste();
        let file = opens(l);
        held(2);
        drop(file);
        held(1);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!t.is_finished(), "the copy still runs");
        drop(copy);
        assert!(t.join().unwrap());
        // That of another copy is back, the file's is not when the next one begins.
        let (copy, t) = paste();
        let file = opens(l2);
        held(2);
        drop(copy);
        held(1);
        let (copy, next) = paste();
        drop(file);
        held(0);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!next.is_finished(), "the next one still runs");
        drop(copy);
        assert!(t.join().unwrap() && next.join().unwrap());
    }
}
