//! Watching the folders a window shows, each on a thread of its own: the active folder and, in
//! column view, the columns beside it. A change posts WM_APP_FS (WM_APP_PANE for a column).
use super::*;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A change in a column beside the active one: wparam = the watch's id.
pub const WM_APP_PANE: u32 = WM_APP + 46;
/// Repaints a view that waits for a slow disk or server when what it says changes.
pub const TIMER_WAIT: usize = 0xB1;

/// Quiet time after a change before the folder is listed again (a burst becomes one listing).
const QUIET: Duration = Duration::from_millis(150);
/// A steady stream of changes (a long copy, a growing log) still lists the folder this often.
const AT_LEAST: Duration = Duration::from_millis(700);
const AT_MOST: Duration = Duration::from_secs(10);
/// How long a listing waits for its watch to arm. A server that takes longer is listed anyway,
/// and once more when the watch is up.
const ARM_FOR: Duration = Duration::from_millis(300);

/// A folder's watch as the listing that follows it sees it.
#[derive(Clone, Default)]
pub struct Armed(Arc<(Mutex<Arming>, Condvar)>);

#[derive(Default, PartialEq)]
enum Arming {
    #[default]
    Pending,
    /// Armed, or nothing to arm.
    Done,
    /// The listing went ahead without it.
    Skipped,
}

impl Armed {
    fn done() -> Armed {
        Armed(Arc::new((Mutex::new(Arming::Done), Condvar::new())))
    }

    /// Before the listing reads the folder, on its worker.
    pub fn wait(&self) {
        let (m, cv) = &*self.0;
        let mut g = cv.wait_timeout_while(m.lock().unwrap(), ARM_FOR, |s| *s == Arming::Pending).unwrap().0;
        if *g == Arming::Pending {
            *g = Arming::Skipped;
        }
    }

    /// The watch is up. True when a listing did not wait for it, so it may have missed something.
    fn up(&self) -> bool {
        let (m, cv) = &*self.0;
        let missed = std::mem::replace(&mut *m.lock().unwrap(), Arming::Done) == Arming::Skipped;
        cv.notify_all();
        missed
    }
}

/// Stops one watch; its thread closes the handle a moment later. The thread is handed back for
/// who must know the handle is closed (an eject).
fn stop(mut w: Watch) -> Option<std::thread::JoinHandle<()>> {
    crate::shellns::unwatch(w.shell);
    unsafe {
        let _ = SetEvent(w.stop.0);
    }
    w.thread.take()
}

pub fn stop_watch(hwnd: HWND) {
    take(|h, _| h == hwnd.0 as isize).into_iter().for_each(|w| {
        stop(w);
    });
}

/// Stops every watch on the drive `root` ("E:\"), in all windows.
pub fn stop_on(root: &str) -> Vec<std::thread::JoinHandle<()>> {
    take(|_, w| crate::fsys::root_key(&w.dir).as_deref() == Some(root)).into_iter().filter_map(stop).collect()
}

fn take(mut which: impl FnMut(isize, &Watch) -> bool) -> Vec<Watch> {
    WATCHES.with(|w| w.borrow_mut().extract_if(.., |(h, w)| which(*h, w)).map(|x| x.1).collect())
}

/// Watches the current folder (not its subtree) and the columns beside it. Watches already
/// running stay; call it before listing, and have the listing wait for the result.
pub fn watch_current(app: &mut App) -> Armed {
    if app.offscreen || app.hwnd.is_invalid() {
        return Armed::done();
    }
    let hwnd = app.hwnd.0 as isize;
    if let Loc::Shell { id, .. } = &app.tab().loc {
        stop_watch(app.hwnd);
        let reg = crate::shellns::watch(app.hwnd, id);
        if let Ok(ev) = unsafe { CreateEventW(None, true, false, None) } {
            let w = Watch { stop: Arc::new(StopEvent(ev)), thread: None, shell: reg, id: 0, dir: PathBuf::new(), pane: false, armed: Armed::done(), first: None };
            WATCHES.with(|v| v.borrow_mut().push((hwnd, w)));
        }
        return Armed::done();
    }
    let main = app.tab().loc.folder().map(Path::to_path_buf);
    let mut want: Vec<(PathBuf, bool)> = main.iter().map(|d| (d.clone(), false)).collect();
    want.extend(crate::views::pane_dirs(app).into_iter().map(|d| (d, true)));
    // A finished thread is a watch that gave up (it never does on its own) or was stopped.
    take(|h, w| h == hwnd && !want.iter().any(|(d, pane)| *d == w.dir && *pane == w.pane)).into_iter().for_each(|w| {
        stop(w);
    });
    let have: Vec<PathBuf> = WATCHES.with(|v| v.borrow().iter().filter(|(h, _)| *h == hwnd).map(|(_, w)| w.dir.clone()).collect());
    for (dir, pane) in want {
        if !have.contains(&dir) && !crate::fsys::hung(&dir) && !crate::removal::away(&dir) {
            start(app.hwnd, dir, pane, false);
        }
    }
    WATCHES.with(|v| v.borrow().iter().find(|(h, w)| *h == hwnd && !w.pane).map(|(_, w)| w.armed.clone())).unwrap_or_else(Armed::done)
}

/// The machine woke up: a watch over the network may be dead without knowing it. Every one arms
/// again, and lists its folder once it is up (a share is often back only seconds later).
pub fn rearm(app: &mut App) {
    let hwnd = app.hwnd.0 as isize;
    for w in take(|h, w| h == hwnd && w.shell == 0) {
        let (dir, pane) = (w.dir.clone(), w.pane);
        stop(w);
        start(app.hwnd, dir, pane, true);
    }
    let cur = app.cur;
    app.tabs.iter_mut().enumerate().filter(|(k, _)| *k != cur).for_each(|(_, t)| t.stale = true);
}

/// The watch of a column, for the listing that follows it.
pub fn armed_for(hwnd: HWND, dir: &Path) -> Armed {
    WATCHES.with(|v| v.borrow().iter().find(|(h, w)| *h == hwnd.0 as isize && w.dir == dir).map(|(_, w)| w.armed.clone())).unwrap_or_else(Armed::done)
}

/// The column a WM_APP_PANE came for.
pub fn pane_of(hwnd: HWND, id: usize) -> Option<PathBuf> {
    WATCHES.with(|v| v.borrow().iter().find(|(h, w)| *h == hwnd.0 as isize && w.id == id).map(|(_, w)| w.dir.clone()))
}

fn start(hwnd: HWND, dir: PathBuf, pane: bool, again: bool) {
    static IDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    let id = IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Ok(ev) = (unsafe { CreateEventW(None, true, false, None) }) else { return };
    let ev = Arc::new(StopEvent(ev));
    let armed = Armed::default();
    let target = hwnd.0 as usize;
    let thread = std::thread::spawn({
        let (ev, dir, armed) = (ev.clone(), dir.clone(), armed.clone());
        move || {
            let changed = || unsafe {
                let msg = if pane { WM_APP_PANE } else { WM_APP_FS };
                let _ = PostMessageW(Some(HWND(target as *mut c_void)), msg, WPARAM(id), LPARAM(0));
            };
            watch(&ev, &dir, &armed, again, &changed);
        }
    });
    let w = Watch { stop: ev, thread: Some(thread), shell: 0, id, dir, pane, armed, first: None };
    WATCHES.with(|v| v.borrow_mut().push((hwnd.0 as isize, w)));
}

/// The watch thread. A folder that cannot be watched (deleted, the server dropped the connection)
/// is tried again, less and less often, and listed when it is back.
fn watch(stop: &StopEvent, dir: &Path, armed: &Armed, again: bool, changed: &dyn Fn()) {
    let w = crate::fsys::wide_path(dir);
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_ATTRIBUTES;
    let mut missed = again;
    let mut pause = Duration::from_secs(1);
    let stopped = |d: Duration| unsafe { WaitForSingleObject(stop.0, d.as_millis() as u32) } == WAIT_OBJECT_0;
    loop {
        // A dying drive is left alone until it answers somebody who asks for it.
        let ch = if crate::fsys::hung(dir) { None } else { unsafe { FindFirstChangeNotificationW(PCWSTR(w.as_ptr()), false, filter) }.ok() };
        missed |= armed.up();
        let Some(ch) = ch else {
            missed = true;
            if stopped(pause) {
                return;
            }
            pause = (pause * 2).min(Duration::from_secs(60));
            continue;
        };
        if std::mem::take(&mut missed) {
            changed();
        }
        let armed_at = Instant::now();
        let over = loop {
            let r = unsafe { WaitForMultipleObjects(&[stop.0, ch], false, INFINITE) };
            if r != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                break true;
            }
            changed();
            if unsafe { FindNextChangeNotification(ch) }.is_err() {
                break false;
            }
        };
        unsafe {
            let _ = FindCloseChangeNotification(ch);
        }
        if over {
            return;
        }
        missed = true;
        // One that fails right after arming would spin.
        if armed_at.elapsed() < Duration::from_secs(5) {
            pause = (pause * 2).min(Duration::from_secs(60));
        } else {
            pause = Duration::from_secs(1);
        }
        if stopped(pause) {
            return;
        }
    }
}

// ---- how often to list again ------------------------------------------------------------------------------

/// For the dev script's `state`.
pub fn watch_state(app: &App) -> String {
    let show = |w: &Watch| format!("{}{} first={:?} running={} id={}", w.dir.file_name().unwrap_or_default().to_string_lossy(), if w.pane { "*" } else { "" }, w.first.map(|f| f.elapsed()), w.thread.as_ref().is_some_and(|t| !t.is_finished()), w.id);
    WATCHES.with(|v| v.borrow().iter().filter(|(h, _)| *h == app.hwnd.0 as isize).map(|(_, w)| show(w)).collect::<Vec<_>>().join(", ")) + if app.busy() { " BUSY" } else { "" }
}

/// When to list after a change: shortly after the last one, but no later than a while after the
/// first one not served yet, so a stream that never pauses cannot hold the listing off. A folder
/// that takes long to list is listed in proportion, not back to back.
fn delay(since_first: Duration, took: Duration) -> Duration {
    let latest = (took * 4).clamp(AT_LEAST, AT_MOST);
    QUIET.max(took).min(latest.saturating_sub(since_first)).max(Duration::from_millis(10))
}

/// The active folder changed (WM_APP_FS).
pub fn folder_changed(app: &mut App) {
    let now = Instant::now();
    let hwnd = app.hwnd.0 as isize;
    let first = WATCHES.with(|v| v.borrow_mut().iter_mut().find(|(h, w)| *h == hwnd && !w.pane).map(|(_, w)| *w.first.get_or_insert(now)));
    let waited = now - first.unwrap_or(now);
    // Overdue: the timer set before fires next. Setting it again and again would hold it off.
    if waited > (app.tab().took * 4).clamp(AT_LEAST, AT_MOST) {
        return;
    }
    let d = delay(waited, app.tab().took);
    unsafe {
        SetTimer(Some(app.hwnd), TIMER_FS, d.as_millis() as u32, None);
    }
}

/// The changes so far are being listed.
pub fn changes_served(hwnd: HWND) {
    WATCHES.with(|v| v.borrow_mut().iter_mut().filter(|(h, w)| *h == hwnd.0 as isize && !w.pane).for_each(|(_, w)| w.first = None));
}

/// A column says that it loads only after this long: most are listed before.
pub const SHOW_WAIT: Duration = Duration::from_millis(150);

/// A view or a column with nothing to show yet says so, and says more after 3 and 20 seconds:
/// repaints then (TIMER_WAIT, which arms the next step).
pub fn arm_waiting(app: &App) {
    if app.offscreen || app.hwnd.is_invalid() {
        return;
    }
    let t = app.tab();
    let since = t.since.filter(|_| t.loading && t.loaded_dir.is_none());
    let panes = t.cols_left.iter().chain(t.col_right.as_ref()).filter(|p| p.req != 0 || p.waiting).filter_map(|p| p.since);
    let steps = [SHOW_WAIT, Duration::from_secs(3), Duration::from_secs(20)];
    let next = since.into_iter().chain(panes).filter_map(|s| steps.iter().find_map(|d| d.checked_sub(s.elapsed()))).min();
    if let Some(d) = next {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_WAIT, d.as_millis() as u32 + 30, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steady_stream_of_changes_is_still_listed() {
        let ms = Duration::from_millis;
        // One change: after a short quiet time.
        assert_eq!(delay(ms(0), ms(5)), QUIET);
        // Changes every 100 ms: the timer is set again each time, and fires at AT_LEAST anyway.
        let mut t = ms(0);
        while delay(t, ms(5)) >= ms(100) {
            t += ms(100);
            assert!(t <= AT_LEAST, "starved");
        }
        // A share that lists in 2 s is not listed back to back.
        assert_eq!(delay(ms(0), ms(2000)), ms(2000));
        assert_eq!(delay(ms(7990), ms(2000)), ms(10));
        assert_eq!(delay(ms(0), Duration::from_secs(60)), AT_MOST);
    }

    #[test]
    fn a_listing_waits_for_its_watch_and_a_late_one_lists_again() {
        let a = Armed::default();
        let b = a.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            b.up()
        });
        let s = Instant::now();
        a.wait();
        assert!(s.elapsed() >= Duration::from_millis(40) && s.elapsed() < ARM_FOR);
        assert!(!t.join().unwrap(), "waited for: nothing missed");
        // The watch never comes up in time: the listing goes ahead and the watch reports a miss.
        let a = Armed::default();
        a.wait();
        assert!(a.up());
        assert!(!a.up());
    }

    /// Nothing that happens after the watch is up is missed, a deleted folder is watched again
    /// once it is back, and stopping closes the handle.
    #[test]
    fn a_watch_survives_its_folder_going_away() {
        let dir = std::env::temp_dir().join(format!("fm-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let ev = Arc::new(StopEvent(unsafe { CreateEventW(None, true, false, None) }.unwrap()));
        let armed = Armed::default();
        let t = std::thread::spawn({
            let (ev, dir, armed) = (ev.clone(), dir.clone(), armed.clone());
            move || {
                watch(&ev, &dir, &armed, false, &|| {
                    let _ = tx.send(());
                })
            }
        });
        armed.wait();
        std::fs::write(dir.join("a"), "x").unwrap();
        rx.recv_timeout(Duration::from_secs(2)).expect("a new file");
        std::fs::remove_dir_all(&dir).unwrap();
        rx.recv_timeout(Duration::from_secs(2)).expect("the folder went away");
        // The watch lets go of the deleted folder only when its handle closes.
        let start = Instant::now();
        while std::fs::create_dir(&dir).is_err() {
            assert!(start.elapsed() < Duration::from_secs(10), "still held");
            std::thread::sleep(Duration::from_millis(50));
        }
        while rx.try_recv().is_ok() {}
        // Back: noticed by the retry, which reports it as a change.
        rx.recv_timeout(Duration::from_secs(12)).expect("the folder is back");
        unsafe { SetEvent(ev.0) }.unwrap();
        t.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
