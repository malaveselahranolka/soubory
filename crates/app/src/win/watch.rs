//! Watching the folders a window shows, each once and on a thread of its own: the folder of every
//! pane on screen and, in column view, the columns beside it. A change posts WM_APP_FS, and every
//! pane that shows the folder follows it, as its list or as a column.
use super::*;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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

/// Stops every watch on the drive `root` ("E:\"), in all windows, also of a folder behind a link.
pub fn stop_on(root: &str) -> Vec<std::thread::JoinHandle<()>> {
    take(|_, w| crate::links::on(&w.dir, root)).into_iter().filter_map(stop).collect()
}

fn take(mut which: impl FnMut(isize, &Watch) -> bool) -> Vec<Watch> {
    WATCHES.with(|w| w.borrow_mut().extract_if(.., |(h, w)| which(*h, w)).map(|x| x.1).collect())
}

/// Watches the folders on screen (not their subtrees). Watches already running stay; call it
/// before listing, and have the listing wait for the result, the open folder's watch.
pub fn watch_current(app: &mut App) -> Armed {
    if app.offscreen || app.hwnd.is_invalid() {
        return Armed::done();
    }
    let hwnd = app.hwnd.0 as isize;
    let (mut dirs, mut places) = (Vec::new(), Vec::new());
    for t in crate::panes::shown(app).map(|k| &app.tabs[k]) {
        match &t.loc {
            Loc::Shell { id, .. } => places.push(id.clone()),
            l => dirs.extend(l.folder().map(Path::to_path_buf)),
        }
        dirs.extend(crate::views::pane_dirs(t));
    }
    // A finished thread is a watch that gave up (it never does on its own) or was stopped.
    let wanted = |w: &Watch| w.place.as_ref().map_or_else(|| dirs.contains(&w.dir), |p| places.contains(p));
    take(|h, w| h == hwnd && !wanted(w)).into_iter().for_each(|w| {
        stop(w);
    });
    let have = |is: &dyn Fn(&Watch) -> bool| WATCHES.with(|v| v.borrow().iter().any(|(h, w)| *h == hwnd && is(w)));
    for dir in dirs {
        if !have(&|w| w.place.is_none() && w.dir == dir) && !crate::fsys::hung(&dir) && !crate::removal::away(&dir) {
            start(app.hwnd, dir, false);
        }
    }
    for id in places {
        if !have(&|w| w.place.as_ref() == Some(&id))
            && let shell @ 1.. = crate::shellns::watch(app.hwnd, &id)
            && let Ok(ev) = unsafe { CreateEventW(None, true, false, None) }
        {
            let w = Watch { stop: Arc::new(StopEvent(ev)), thread: None, shell, place: Some(id), id: 0, dir: PathBuf::new(), armed: Armed::done() };
            WATCHES.with(|v| v.borrow_mut().push((hwnd, w)));
        }
    }
    app.tab().loc.folder().map_or_else(Armed::done, |dir| armed_for(app.hwnd, dir))
}

/// The machine woke up: a watch over the network may be dead without knowing it. Every one arms
/// again, and lists its folder once it is up (a share is often back only seconds later).
pub fn rearm(app: &mut App) {
    let hwnd = app.hwnd.0 as isize;
    for w in take(|h, w| h == hwnd && w.place.is_none()) {
        let dir = w.dir.clone();
        stop(w);
        start(app.hwnd, dir, true);
    }
    let shown: Vec<usize> = crate::panes::shown(app).collect();
    app.tabs.iter_mut().enumerate().filter(|(k, _)| !shown.contains(k)).for_each(|(_, t)| t.stale = true);
}

/// The watch of a folder on show, for the listing that follows it.
pub fn armed_for(hwnd: HWND, dir: &Path) -> Armed {
    WATCHES.with(|v| v.borrow().iter().find(|(h, w)| *h == hwnd.0 as isize && w.place.is_none() && w.dir == dir).map(|(_, w)| w.armed.clone())).unwrap_or_else(Armed::done)
}

/// WM_APP_FS from the watch number `id`, or from the shell for one of its places.
pub fn watch_told(app: &mut App, id: usize, shell: bool) {
    let hwnd = app.hwnd.0 as isize;
    let dir = WATCHES.with(|v| v.borrow().iter().find(|(h, w)| *h == hwnd && w.place.is_none() && w.id == id).map(|(_, w)| w.dir.clone())).filter(|_| !shell);
    crate::panes::each_shown(app, |app| {
        if shell && matches!(app.tab().loc, Loc::Shell { .. }) || dir.is_some() && app.tab().loc.folder() == dir.as_deref() {
            folder_changed(app);
        }
        if let Some(d) = &dir {
            crate::views::pane_changed(app, d);
        }
    });
}

fn start(hwnd: HWND, dir: PathBuf, again: bool) {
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
                let _ = PostMessageW(Some(HWND(target as *mut c_void)), WM_APP_FS, WPARAM(id), LPARAM(0));
            };
            watch(&ev, &dir, &armed, again, &changed);
        }
    });
    let w = Watch { stop: ev, thread: Some(thread), shell: 0, place: None, id, dir, armed };
    WATCHES.with(|v| v.borrow_mut().push((hwnd.0 as isize, w)));
}

/// How often a watch asks whether the operation of fm's that has its folder is over.
const OPERATION: Duration = Duration::from_millis(250);

/// The watch thread. A folder that cannot be watched (deleted, the server dropped the connection)
/// is tried again, less and less often, and listed when it is back. While fm itself renames, moves
/// or deletes a folder above it, it is not watched: Windows would refuse that. If it is not there
/// afterwards, nobody has said so yet, and it is listed too: a moment later, for a window that hears where
/// the folder is now ends this watch. A new name another program gives it is heard of only in the folder it
/// is in.
fn watch(stop: &StopEvent, dir: &Path, armed: &Armed, again: bool, changed: &dyn Fn()) {
    let w = crate::fsys::wide_path(dir);
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_ATTRIBUTES;
    let (mut missed, mut lent, mut gone) = (again, false, false);
    let mut pause = Duration::from_secs(1);
    let stopped = |d: Duration| unsafe { WaitForSingleObject(stop.0, d.as_millis() as u32) } == WAIT_OBJECT_0;
    let Ok(ev) = (unsafe { CreateEventW(None, false, false, None) }) else { return };
    let taken = Arc::new(StopEvent(ev));
    loop {
        let held = crate::preview::hold::watch_folder(dir, {
            let taken = taken.clone();
            move || {
                let _ = unsafe { SetEvent(taken.0) };
            }
        });
        // A dying drive is left alone until it answers somebody who asks for it.
        let ch = if held.is_none() || crate::fsys::hung(dir) { None } else { unsafe { FindFirstChangeNotificationW(PCWSTR(w.as_ptr()), false, filter) }.ok() };
        missed |= armed.up();
        if held.is_none() {
            (missed, lent) = (true, true);
            if stopped(OPERATION) {
                return;
            }
            continue;
        }
        let Some(ch) = ch else {
            missed = true;
            // No operation has to wait for this one.
            drop(held);
            if std::mem::take(&mut lent) {
                gone = true;
                if stopped(OPERATION) {
                    return;
                }
                continue;
            }
            if std::mem::take(&mut gone) {
                changed();
            }
            if stopped(pause) {
                return;
            }
            pause = (pause * 2).min(Duration::from_secs(60));
            continue;
        };
        if std::mem::take(&mut missed) {
            changed();
        }
        gone = false;
        let up = dir.parent().and_then(|p| unsafe { FindFirstChangeNotificationW(PCWSTR(crate::fsys::wide_path(p).as_ptr()), false, FILE_NOTIFY_CHANGE_DIR_NAME) }.ok());
        let on: Vec<HANDLE> = [stop.0, ch, taken.0].into_iter().chain(up).collect();
        let armed_at = Instant::now();
        let over;
        (over, lent) = loop {
            let r = unsafe { WaitForMultipleObjects(&on, false, INFINITE) };
            if let (WAIT_EVENT(3), Some(up)) = (r, up) {
                if !crate::shell::ops::there(dir) {
                    changed();
                    break (false, false);
                }
                if unsafe { FindNextChangeNotification(up) }.is_ok() {
                    continue;
                }
                break (false, false);
            }
            if r != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                let lent = r == WAIT_EVENT(WAIT_OBJECT_0.0 + 2);
                break (!lent, lent);
            }
            changed();
            if unsafe { FindNextChangeNotification(ch) }.is_err() {
                // It went meanwhile, and what was told may have been listed before that.
                changed();
                break (false, false);
            }
        };
        unsafe {
            let _ = FindCloseChangeNotification(ch);
            up.into_iter().for_each(|h| _ = FindCloseChangeNotification(h));
        }
        drop(held);
        if over {
            return;
        }
        missed = true;
        if lent {
            continue;
        }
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
    let show = |w: &Watch| format!("{} running={} id={}", w.dir.file_name().unwrap_or_default().to_string_lossy(), w.thread.as_ref().is_some_and(|t| !t.is_finished()), w.id);
    WATCHES.with(|v| v.borrow().iter().filter(|(h, _)| *h == app.hwnd.0 as isize).map(|(_, w)| show(w)).collect::<Vec<_>>().join(", ")) + if app.busy() { " BUSY" } else { "" }
}

/// When to list after a change: shortly after the last one, but no later than a while after the
/// first one not served yet, so a stream that never pauses cannot hold the listing off. A folder
/// that takes long to list is listed in proportion, not back to back.
fn delay(since_first: Duration, took: Duration) -> Duration {
    QUIET.max(took).min(latest(took).saturating_sub(since_first)).max(Duration::from_millis(10))
}

/// How long after the first change the listing may be put off by the ones that follow.
fn latest(took: Duration) -> Duration {
    (took * 4).clamp(AT_LEAST, AT_MOST)
}

/// The open folder changed on disk. Bursts (a copy of 1 000 files) become one listing.
pub fn folder_changed(app: &mut App) {
    let now = Instant::now();
    let t = app.tab_mut();
    let first = t.changed.map_or(now, |c| c.0);
    // Overdue: the timer set before fires next. Setting it again and again would hold it off.
    if now - first > latest(t.took) {
        return;
    }
    t.changed = Some((first, now + delay(now - first, t.took)));
    arm_changes(app);
}

/// The timer for the first pane due.
fn arm_changes(app: &App) {
    let Some(due) = app.tabs.iter().filter_map(|t| t.changed).map(|c| c.1).min() else { return };
    unsafe {
        SetTimer(Some(app.hwnd), TIMER_FS, due.saturating_duration_since(Instant::now()).as_millis() as u32, None);
    }
}

/// TIMER_FS: lists the panes whose folder changed.
pub fn list_changed(app: &mut App) {
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER_FS);
    }
    let shown: Vec<usize> = crate::panes::shown(app).collect();
    // A hidden tab lists again when it is shown.
    app.tabs.iter_mut().enumerate().filter(|(k, _)| !shown.contains(k)).for_each(|(_, t)| t.changed = None);
    crate::thumbs::refresh();
    // The timer may be a little early.
    let now = Instant::now() + Duration::from_millis(20);
    crate::panes::each_shown(app, |app| {
        if app.tab().changed.is_some_and(|c| c.1 <= now) {
            app.tab_mut().changed = None;
            crate::tree::folder_changed(app);
            app.reload(None);
        }
    });
    arm_changes(app);
    app.invalidate();
}

/// A column says that it loads only after this long: most are listed before.
pub const SHOW_WAIT: Duration = Duration::from_millis(150);

/// A view or a column with nothing to show yet says so, and says more after 3 and 20 seconds:
/// repaints then (TIMER_WAIT, which arms the next step).
pub fn arm_waiting(app: &App) {
    if app.offscreen || app.hwnd.is_invalid() {
        return;
    }
    let since = crate::panes::shown(app).map(|k| &app.tabs[k]).flat_map(|t| {
        let columns = t.cols_left.iter().chain(t.col_right.as_ref()).filter(|p| p.req != 0 || p.waiting).filter_map(|p| p.since);
        t.since.filter(|_| t.loading && t.loaded_dir.is_none()).into_iter().chain(columns)
    });
    let steps = [SHOW_WAIT, Duration::from_secs(3), Duration::from_secs(20)];
    let next = since.filter_map(|s| steps.iter().find_map(|d| d.checked_sub(s.elapsed()))).min();
    if let Some(d) = next {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_WAIT, d.as_millis() as u32 + 30, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handle of such a watch is on the drive the link leads to.
    #[test]
    fn a_watch_behind_a_link_ends_with_its_drive() {
        let (d, link) = crate::links::tests::elsewhere("watch");
        let dirs = [link.join("a"), PathBuf::from(r"N:\b"), d.0.clone()];
        for dir in &dirs {
            let stop = Arc::new(StopEvent(unsafe { CreateEventW(None, true, false, None) }.unwrap()));
            WATCHES.with(|v| v.borrow_mut().push((7, Watch { stop, thread: Some(std::thread::spawn(|| ())), shell: 0, place: None, id: 0, dir: dir.clone(), armed: Armed::done() })));
        }
        assert_eq!((stop_on(r"N:\").len(), stop_on(r"M:\").len()), (2, 0));
        assert_eq!(take(|h, _| h == 7).iter().map(|w| w.dir.clone()).collect::<Vec<_>>(), [d.0.clone()]);
    }

    /// Every folder on screen is watched once, and a change reaches each pane that shows it.
    #[test]
    fn both_panes_follow_their_folders() {
        use crate::app::Loc;
        let (mut app, d) = crate::panes::tests::real("watch");
        // A window for messages only, this test's own.
        app.hwnd = unsafe { CreateWindowExW(Default::default(), w!("STATIC"), None, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.unwrap();
        let hwnd = app.hwnd.0 as isize;
        app.offscreen = false;
        let dirs = || WATCHES.with(|v| v.borrow().iter().filter(|(h, _)| *h == hwnd).map(|(_, w)| w.place.as_ref().map_or_else(|| w.dir.file_name().unwrap().to_string_lossy().into_owned(), |_| "::".into())).collect::<Vec<_>>());
        let id_of = |dir: &Path| WATCHES.with(|v| v.borrow().iter().find(|(h, w)| *h == hwnd && w.dir == dir).unwrap().1.id);
        let told = |app: &App| [0, 1].map(|k| app.tabs[k].changed.is_some());
        watch_current(&mut app).wait();
        // That was the open folder's; a change before the other one is up goes unheard.
        armed_for(app.hwnd, &d.join("b")).wait();
        assert_eq!(dirs(), ["a", "b"]);
        let (a, b) = (id_of(&d.join("a")), id_of(&d.join("b")));
        watch_told(&mut app, b, false);
        assert_eq!(told(&app), [false, true]);
        watch_told(&mut app, a, false);
        assert_eq!(told(&app), [true, true]);
        // A real change arrives under the same number.
        std::fs::write(d.join("b").join("new.txt"), "x").unwrap();
        let (mut msg, start) = (MSG::default(), Instant::now());
        while !unsafe { PeekMessageW(&mut msg, Some(app.hwnd), WM_APP_FS, WM_APP_FS, PM_REMOVE) }.as_bool() {
            assert!(start.elapsed() < Duration::from_secs(20), "no change came");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((msg.wParam.0, msg.lParam.0), (b, 0));
        // The same folder twice.
        app.tabs.iter_mut().for_each(|t| t.changed = None);
        app.tabs[1].loc = Loc::Folder(d.join("a"));
        watch_current(&mut app);
        assert_eq!(dirs(), ["a"]);
        watch_told(&mut app, a, false);
        assert_eq!(told(&app), [true, true]);
        // A folder that is a column in the other pane: its list and the column both follow.
        app.tabs.iter_mut().for_each(|t| t.changed = None);
        app.tabs[0].view = crate::app::View::Columns;
        app.tabs[1].loc = Loc::Folder(d.join("b"));
        app.tabs[0].sel = crate::sel::Selection::new(app.tabs[0].entries.len());
        let mut column = crate::views::Pane::new(d.join("b"));
        (column.due, column.since) = (false, None);
        app.tabs[0].col_right = Some(column);
        watch_current(&mut app);
        assert_eq!(dirs(), ["a", "b"]);
        watch_told(&mut app, id_of(&d.join("b")), false);
        assert_eq!((told(&app), app.tabs[0].col_right.as_ref().unwrap().due), ([false, true], true));
        // A place of the shell beside a folder: neither stops the other's watch.
        (app.tabs[0].col_right, app.tabs[1].changed) = (None, None);
        let id = crate::shellns::ShellId::parse(&d.join("b").to_string_lossy()).unwrap();
        app.tabs[1].loc = Loc::Shell { id, name: "b".into() };
        for _ in 0..2 {
            watch_current(&mut app);
            assert_eq!(dirs(), ["a", "::"]);
        }
        watch_told(&mut app, 12345, true);
        assert_eq!(told(&app), [false, true]);
        // An older message of the shell's carries a number too, but only its kind counts.
        app.tabs[1].changed = None;
        watch_told(&mut app, a, false);
        assert_eq!(told(&app), [true, false]);
        stop_watch(app.hwnd);
        assert!(dirs().is_empty());
        let _ = unsafe { DestroyWindow(app.hwnd) };
        app.hwnd = HWND::default();
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Windows renames no folder while one inside it is watched: fm's own operation gets it, and the tab
    /// that stood in there is watched where it is now.
    #[test]
    fn a_folder_with_a_watched_one_inside_can_be_renamed() {
        use crate::app::Loc;
        let (mut app, d) = crate::panes::tests::real("watch-rename");
        std::fs::create_dir_all(d.join(r"a\sub")).unwrap();
        app.hwnd = unsafe { CreateWindowExW(Default::default(), w!("STATIC"), None, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.unwrap();
        app.offscreen = false;
        app.tabs[1].loc = Loc::Folder(d.join(r"a\sub"));
        watch_current(&mut app);
        let armed = |app: &App, dir: &Path| {
            assert!(WATCHES.with(|v| v.borrow().iter().any(|(h, w)| *h == app.hwnd.0 as isize && w.dir == dir)));
            armed_for(app.hwnd, dir).wait();
        };
        armed(&app, &d.join(r"a\sub"));
        assert_eq!(crate::shell::rename_raw(&d.join("a"), &d.join("c")), Ok(()));
        app.tabs[0].loc = Loc::Folder(d.join("c"));
        app.tabs[1].loc = Loc::Folder(d.join(r"c\sub"));
        watch_current(&mut app);
        armed(&app, &d.join(r"c\sub"));
        stop_watch(app.hwnd);
        let _ = unsafe { DestroyWindow(app.hwnd) };
        app.hwnd = HWND::default();
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Its own handle hears nothing of that, and stays valid.
    #[test]
    fn a_folder_that_another_program_renames_is_listed_at_once() {
        let d = std::env::temp_dir().join(format!("fm-watch-away-{}", std::process::id()));
        let dir = d.join("Faktury");
        std::fs::create_dir_all(&dir).unwrap();
        let stop = StopEvent(unsafe { CreateEventW(None, true, false, None) }.unwrap());
        let (armed, told) = (Armed::default(), std::sync::mpsc::channel());
        std::thread::scope(|s| {
            s.spawn(|| watch(&stop, &dir, &armed, false, &move || _ = told.0.send(())));
            armed.wait();
            // (A moment later it has the folder above, too.)
            std::thread::sleep(Duration::from_millis(500));
            std::fs::create_dir(d.join("jina")).unwrap();
            let other = told.1.recv_timeout(Duration::from_millis(500));
            std::fs::rename(&dir, d.join("Faktury 2026")).unwrap();
            let heard = told.1.recv_timeout(Duration::from_secs(20));
            let _ = unsafe { SetEvent(stop.0) };
            assert_eq!((other.is_ok(), heard), (false, Ok(())));
            let said = crate::fsys::list_dir(&dir, true).map(|v| v.len()).map_err(|e| crate::app::describe_io(&e));
            assert_eq!(said, Err("Složka neexistuje nebo byla přesunuta.".into()));
        });
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A folder that fm's own operation takes away is listed once more, whether it was watched before the
    /// operation or came on screen during it. While it is gone, it is in no other operation's way.
    #[test]
    fn a_folder_that_an_operation_takes_away_is_listed_once_more() {
        use crate::preview::hold;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        /// This machine may be busy with other work for minutes.
        const LONG: Duration = Duration::from_secs(300);
        let until = |what: &str, is: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !is() {
                assert!(t.elapsed() < LONG, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        for before in [true, false] {
            let d = std::env::temp_dir().join(format!("fm-watch-gone-{before}-{}", std::process::id()));
            let (above, dir) = (d.join("a"), d.join(r"a\sub"));
            std::fs::create_dir_all(&dir).unwrap();
            let stop = Arc::new(StopEvent(unsafe { CreateEventW(None, true, false, None) }.unwrap()));
            let (armed, told) = (Armed::default(), Arc::new(AtomicUsize::new(0)));
            let run = || {
                let its = (stop.clone(), dir.clone(), armed.clone(), told.clone());
                let t = std::thread::spawn(move || {
                    watch(&its.0, &its.1, &its.2, false, &|| {
                        its.3.fetch_add(1, SeqCst);
                    })
                });
                until("it is up", &|| *armed.0.0.lock().unwrap() == Arming::Done);
                t
            };
            let early = before.then(run);
            let away = hold::let_go([&*above]);
            let t = early.unwrap_or_else(run);
            std::fs::remove_dir_all(&above).unwrap();
            // (In the middle of its wait, not at the beginning.)
            std::thread::sleep(OPERATION / 2);
            let over = Instant::now();
            drop(away);
            until("it is listed", &|| told.load(SeqCst) == 1);
            assert!(over.elapsed() >= OPERATION, "not before a window can say where it is now");
            // It is tried again and again now, without a hold on it in between.
            until("nobody waits for it", &|| {
                (0..20).all(|_| {
                    std::thread::sleep(Duration::from_millis(10));
                    !hold::watched(&dir)
                })
            });
            std::thread::sleep(Duration::from_millis(1500));
            assert_eq!(told.load(SeqCst), 1, "once");
            std::fs::create_dir_all(&dir).unwrap();
            until("it is back", &|| told.load(SeqCst) == 2);
            let _ = unsafe { SetEvent(stop.0) };
            t.join().unwrap();
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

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
        // On a busy machine the thread may come too late, which is the second case below.
        let in_time = (0..200).any(|_| {
            let a = Armed::default();
            let b = a.clone();
            let s = Instant::now();
            let t = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                b.up()
            });
            a.wait();
            let (took, missed) = (s.elapsed(), t.join().unwrap());
            assert!(took >= Duration::from_millis(40) && (!missed || took >= ARM_FOR), "{took:?} {missed}");
            !missed
        });
        assert!(in_time, "waited for: nothing missed");
        // The watch never comes up in time: the listing goes ahead and the watch reports a miss.
        let a = Armed::default();
        a.wait();
        assert!(a.up());
        assert!(!a.up());
    }

    /// The folder goes before the watch looks further: the change that was told may have been listed already.
    #[test]
    fn a_folder_that_goes_right_after_a_change_is_told() {
        let dir = std::env::temp_dir().join(format!("fm-watch-went-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let ev = Arc::new(StopEvent(unsafe { CreateEventW(None, true, false, None) }.unwrap()));
        let armed = Armed::default();
        let t = std::thread::spawn({
            let (ev, dir, armed) = (ev.clone(), dir.clone(), armed.clone());
            move || {
                watch(&ev, &dir, &armed, false, &|| {
                    let _ = std::fs::remove_dir_all(&dir);
                    let _ = tx.send(());
                })
            }
        });
        armed.wait();
        std::fs::write(dir.join("a"), "x").unwrap();
        rx.recv_timeout(Duration::from_secs(60)).expect("a new file");
        rx.recv_timeout(Duration::from_secs(20)).expect("the folder went away");
        unsafe { SetEvent(ev.0) }.unwrap();
        t.join().unwrap();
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
        rx.recv_timeout(Duration::from_secs(60)).expect("a new file");
        std::fs::remove_dir_all(&dir).unwrap();
        rx.recv_timeout(Duration::from_secs(60)).expect("the folder went away");
        // The watch lets go of the deleted folder only when its handle closes.
        let start = Instant::now();
        while std::fs::create_dir(&dir).is_err() {
            assert!(start.elapsed() < Duration::from_secs(60), "still held");
            std::thread::sleep(Duration::from_millis(50));
        }
        while rx.try_recv().is_ok() {}
        // Back: noticed by the retry, which reports it as a change.
        rx.recv_timeout(Duration::from_secs(60)).expect("the folder is back");
        unsafe { SetEvent(ev.0) }.unwrap();
        t.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
