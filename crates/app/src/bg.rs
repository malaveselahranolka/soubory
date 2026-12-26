//! Work off the UI thread. Anything that can wait for a disk, a server or a shell extension runs
//! in `work`; `done` gets its result back on the UI thread, in the window that asked.
use crate::app::App;
use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// A result arrived (hub): wparam = the job's id, lparam = the boxed result or 0.
pub const WM_APP_BG: u32 = WM_APP + 26;

type Payload = Box<dyn Any + Send>;
type Done = Box<dyn FnOnce(&mut App, Payload)>;

thread_local! {
    static NEXT: RefCell<usize> = const { RefCell::new(1) };
    /// Jobs under way: id, window, what to do with the result.
    static WAITING: RefCell<Vec<(usize, isize, Done)>> = const { RefCell::new(Vec::new()) };
    /// Results that arrived under a press, a drag or a rename (App::busy).
    static READY: RefCell<Vec<(isize, Done, Payload)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `work` on a thread of its own (COM initialised, single-threaded apartment), then `done`
/// in this window. `done` is dropped when the window has closed or `work` panicked, and waits
/// while the user holds a press, drags or renames. It must check that what it was asked for is
/// still wanted: the tab may show another place by then.
pub fn run<T: Send + 'static>(app: &mut App, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut App, T) + 'static) {
    // Tests and offscreen renders have no message loop.
    if app.offscreen || crate::win::hub().is_invalid() {
        done(app, work());
        return;
    }
    let reply = reply(app, done);
    std::thread::spawn(move || {
        if let Some(r) = in_com(work) {
            reply.send(r);
        }
    });
}

/// [`run`] for what is mostly instant: the result is used at once when it comes within a moment.
pub fn run_quick<T: Send + 'static>(app: &mut App, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut App, T) + Copy + 'static) {
    let late = reply(app, done);
    // Without a buffer the result is either taken here or comes back to the worker.
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    std::thread::spawn(move || {
        if let Some(r) = in_com(work)
            && let Err(e) = tx.send(r)
        {
            late.send(e.0);
        }
    });
    let limit = if app.offscreen || crate::win::hub().is_invalid() { LONG } else { MOMENT };
    if let Ok(r) = rx.recv_timeout(limit) {
        done(app, r);
    }
}

/// How long the UI thread waits for what is mostly instant.
pub const MOMENT: std::time::Duration = std::time::Duration::from_millis(150);
pub const LONG: std::time::Duration = std::time::Duration::from_secs(600);

/// `work` on a thread of its own for a caller that cannot go on without the result (a drag):
/// None when it does not come within `limit`.
pub fn within<T: Send + 'static>(limit: std::time::Duration, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || in_com(work).map(|r| tx.send(r)));
    rx.recv_timeout(limit).ok()
}

/// Files of fm's own that are still to be written, and whether a thread is at it.
static SAVES: (Mutex<(VecDeque<Box<dyn FnOnce() + Send>>, bool)>, Condvar) = (Mutex::new((VecDeque::new(), false)), Condvar::new());

/// Writes a small file of fm's own (settings, tags, the open tabs) off the UI thread: while the disk is
/// busy even a few bytes take seconds. One after another in the order given, and the process stays until
/// all are written. Only the UI thread goes on at once; anywhere else, and in tests, it is written by now.
pub fn save(job: impl FnOnce() + Send + 'static) {
    let mut s = SAVES.0.lock().unwrap();
    s.0.push_back(Box::new(job));
    if !std::mem::replace(&mut s.1, true) {
        let guard = crate::win::OpGuard::new();
        std::thread::spawn(move || {
            let _guard = guard;
            loop {
                let mut s = SAVES.0.lock().unwrap();
                let Some(job) = s.0.pop_front() else {
                    s.1 = false;
                    SAVES.1.notify_all();
                    return;
                };
                drop(s);
                in_com(job);
            }
        });
    }
    drop(s);
    if crate::win::hub().is_invalid() {
        saved(LONG);
    }
}

/// Waits for what [`save`] still has to write, `limit` at most. True: all of it is done.
pub fn saved(limit: std::time::Duration) -> bool {
    !SAVES.1.wait_timeout_while(SAVES.0.lock().unwrap(), limit, |s| s.1).unwrap().1.timed_out()
}

/// The disk is busy: nothing is saved before what this returns is dropped.
#[cfg(test)]
pub fn slow_disk() -> std::sync::mpsc::Sender<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let hub = crate::win::hub();
    assert!(!hub.is_invalid(), "it would wait for itself");
    save(move || _ = rx.recv_timeout(LONG));
    tx
}

/// None when `work` panicked.
pub fn in_com<T>(work: impl FnOnce() -> T) -> Option<T> {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    if com {
        unsafe { CoUninitialize() };
    }
    r.inspect_err(|e| crate::prefs::log(&format!("panic in background work: {}", crate::win::panic_text(e)))).ok()
}

/// The way back for work that runs on a thread of somebody else's (the shell menu host): `done`
/// as in [`run`], once [`Reply::send`] is called; never when the reply is dropped unsent.
pub fn reply<T: Send + 'static>(app: &App, done: impl FnOnce(&mut App, T) + 'static) -> Reply<T> {
    let id = NEXT.with(|n| {
        let id = *n.borrow();
        *n.borrow_mut() += 1;
        id
    });
    let done: Done = Box::new(move |app, r| {
        if let Ok(r) = r.downcast::<T>() {
            done(app, *r);
        }
    });
    WAITING.with(|w| w.borrow_mut().push((id, app.hwnd.0 as isize, done)));
    Reply { id, hub: crate::win::hub().0 as isize, sent: false, _of: std::marker::PhantomData }
}

pub struct Reply<T> {
    id: usize,
    hub: isize,
    sent: bool,
    _of: std::marker::PhantomData<fn(T)>,
}

impl<T: Send + 'static> Reply<T> {
    pub fn send(mut self, r: T) {
        self.sent = true;
        let l = Box::into_raw(Box::new(Box::new(r) as Payload)) as isize;
        unsafe {
            if PostMessageW(Some(HWND(self.hub as *mut _)), WM_APP_BG, WPARAM(self.id), LPARAM(l)).is_err() {
                drop(Box::from_raw(l as *mut Payload));
            }
        }
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        // Nothing will come: the job is forgotten.
        if !self.sent {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hub as *mut _)), WM_APP_BG, WPARAM(self.id), LPARAM(0));
            }
        }
    }
}

/// WM_APP_BG in the hub.
pub fn arrived(w: WPARAM, l: LPARAM) {
    let r = (l.0 != 0).then(|| unsafe { *Box::from_raw(l.0 as *mut Payload) });
    let job = WAITING.with(|j| {
        let mut j = j.borrow_mut();
        j.iter().position(|x| x.0 == w.0).map(|i| j.remove(i))
    });
    let (Some((_, hwnd, done)), Some(r)) = (job, r) else { return };
    let Some(app) = window(hwnd) else { return };
    if app.busy() {
        READY.with(|q| q.borrow_mut().push((hwnd, done, r)));
    } else {
        // It holds the App and may open a menu or a dialog (win::nested).
        let _busy = crate::win::Busy::new();
        done(app, r);
    }
}

/// Results that waited for the window's press, drag or rename to end.
pub fn flush(app: &mut App) {
    loop {
        let next = READY.with(|q| {
            let mut q = q.borrow_mut();
            q.retain(|x| window(x.0).is_some());
            q.iter().position(|x| x.0 == app.hwnd.0 as isize).map(|i| q.remove(i))
        });
        let Some((_, done, r)) = next else { return };
        done(app, r);
    }
}

fn window<'a>(hwnd: isize) -> Option<&'a mut App> {
    let h = HWND(hwnd as *mut _);
    if !crate::win::windows().contains(&h) {
        return None;
    }
    unsafe { crate::win::app_of(h).as_mut() }
}
