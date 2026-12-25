//! The glass look's backdrop: the live picture of whatever lies behind the window, blurred by
//! Windows (`HostBackdropBrush`), with fm's frame composed over it.
//!
//! Not DWM's acrylic (`DWMSBT_TRANSIENTWINDOW`): that turns flat grey whenever the window is not
//! the active one, and a file manager is mostly looked at while another app has the focus.
//! A window has room for one composition target below its child windows (the EDITs must stay on
//! top), so in this look the swap chain moves into the same Windows.UI.Composition tree.
use std::{
    sync::{Mutex, mpsc::{RecvTimeoutError, Sender, channel}},
    time::Duration,
};
use windows::{
    System::{DispatcherQueueController, DispatcherQueueHandler},
    UI::Composition::{CompositionSurfaceBrush, Compositor, Desktop::DesktopWindowTarget},
    Win32::{
        Foundation::{E_FAIL, ERROR_TIMEOUT, HWND},
        Graphics::{
            Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute},
            Dxgi::IDXGISwapChain1,
        },
        System::WinRT::{
            Composition::{ICompositorDesktopInterop, ICompositorInterop},
            CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_DEDICATED, DispatcherQueueOptions,
        },
    },
    core::{BOOL, HRESULT, Interface, Result},
};
use windows_numerics::Vector2;

/// Made with the first glass window and kept, on a thread with a queue of its own. Changes of a
/// tree reach DWM when the loop of the compositor's thread turns. On the UI thread that was after
/// the window was shown and after all that fm does before its loop: so long the window was black,
/// or white in the light theme, but for its caption buttons.
static COMPOSITOR: Mutex<Option<(DispatcherQueueController, Compositor)>> = Mutex::new(None);

/// How long the UI thread waits for the graphics card or for DWM, which take a moment. Tests wait
/// for a machine that is overloaded.
pub const LIMIT: Duration = Duration::from_millis(if cfg!(test) { 60_000 } else { 500 });
/// The error of a wait that ended at its limit: what was waited for may still come.
pub const LATE: HRESULT = HRESULT::from_win32(ERROR_TIMEOUT.0);

/// What `ask` sends, or [`LATE`] and a line in the log. `kind` is for `FM_FAKE_DRAW`: nobody answers.
pub fn in_time<T>(kind: &str, mut limit: Duration, late: &str, ask: impl FnOnce(Sender<T>) -> Result<()>) -> Result<T> {
    let (tx, rx) = channel();
    let _silent = if crate::gfx::fake_failure(kind, LATE).is_ok() {
        ask(tx)?;
        None
    } else {
        limit = Duration::from_millis(100);
        ask(channel().0)?;
        Some(tx)
    };
    rx.recv_timeout(limit).map_err(|e| {
        if e == RecvTimeoutError::Disconnected {
            return E_FAIL.into();
        }
        crate::prefs::log(late);
        LATE.into()
    })
}

fn compositor() -> Result<Compositor> {
    let mut c = COMPOSITOR.lock().unwrap_or_else(|e| e.into_inner());
    if c.is_none() {
        *c = Some(make()?);
    }
    c.as_ref().map(|c| c.1.clone()).ok_or(E_FAIL.into())
}

fn make() -> Result<(DispatcherQueueController, Compositor)> {
    let opts = DispatcherQueueOptions {
        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_DEDICATED,
        apartmentType: DQTAT_COM_STA,
    };
    let q = unsafe { CreateDispatcherQueueController(opts)? };
    let ask = |tx: Sender<_>| {
        let made = DispatcherQueueHandler::new(move || {
            let _ = tx.send(Compositor::new());
            Ok(())
        });
        q.DispatcherQueue()?.TryEnqueue(&made).map(|_| ())
    };
    let k = in_time("thread", LIMIT, "the thread of the glass look did not start in time", ask).flatten().inspect_err(|_| end(&q))?;
    Ok((q, k))
}

/// The thread of a compositor that is not kept: it does not end with its last reference.
fn end(q: &DispatcherQueueController) {
    let _ = q.ShutdownQueueAsync();
}

/// Until DWM has what the compositor was told (about one of its frames), so that the window can be
/// shown now. One that is late may be slow or dead, nothing tells which: it is not asked again, the
/// next window gets a new one.
fn reach_dwm(k: &Compositor, limit: Duration) -> Result<()> {
    let ask = |tx: Sender<_>| k.RequestCommitAsync()?.when(move |r| _ = tx.send(r));
    in_time("late", limit, "DWM did not take the picture of a glass window in time: shown without glass", ask).flatten().inspect_err(|e| {
        let mut kept = COMPOSITOR.lock().unwrap_or_else(|e| e.into_inner());
        if e.code() == LATE && kept.as_ref().is_some_and(|c| c.1 == *k) {
            // Never released: with something still on its way to DWM that ends the process.
            std::mem::forget(kept.take());
        }
    })
}

/// Whether the window can have a [`Tree`] (Windows 11). Asked before anything is painted for it:
/// that is see-through.
pub fn ready(hwnd: HWND) -> Result<()> {
    host_backdrop(hwnd, true)?;
    compositor().map(|_| ()).inspect_err(|_| _ = host_backdrop(hwnd, false))
}

pub struct Tree {
    target: DesktopWindowTarget,
    frame: CompositionSurfaceBrush,
}

impl Tree {
    pub fn new(hwnd: HWND, swap: &IDXGISwapChain1) -> Result<Tree> {
        host_backdrop(hwnd, true)?;
        let t = Tree::with(&compositor()?, hwnd, swap, LIMIT);
        if t.as_ref().map_or_else(|e| e.code() == LATE, |_| true) {
            return t;
        }
        // The compositor is kept as long as fm runs and may be dead (a DWM that started anew).
        let (q, k) = make()?;
        let t = Tree::with(&k, hwnd, swap, LIMIT);
        if t.as_ref().is_err_and(|e| e.code() != LATE) {
            end(&q);
            return t;
        }
        // Never released: with something still on its way to DWM that ends the process.
        std::mem::forget(COMPOSITOR.lock().unwrap_or_else(|e| e.into_inner()).replace((q, k)));
        t
    }

    fn with(k: &Compositor, hwnd: HWND, swap: &IDXGISwapChain1, limit: Duration) -> Result<Tree> {
        let full = Vector2 { X: 1.0, Y: 1.0 };
        unsafe {
            let root = k.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(full)?;
            let behind = k.CreateSpriteVisual()?;
            behind.SetRelativeSizeAdjustment(full)?;
            behind.SetBrush(&k.CreateHostBackdropBrush()?)?;
            let surface = k.cast::<ICompositorInterop>()?.CreateCompositionSurfaceForSwapChain(swap)?;
            let brush = k.CreateSurfaceBrushWithSurface(&surface)?;
            // Pixel for pixel from the top left: a frame that lags a resize is cut, never stretched.
            brush.SetStretch(windows::UI::Composition::CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            let frame = k.CreateSpriteVisual()?;
            frame.SetRelativeSizeAdjustment(full)?;
            frame.SetBrush(&brush)?;
            root.Children()?.InsertAtBottom(&behind)?;
            root.Children()?.InsertAtTop(&frame)?;
            // Last: from here on a failure gives the window's place back (`drop`).
            let t = Tree { target: k.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, false)?, frame: brush };
            t.target.SetRoot(&root)?;
            reach_dwm(k, limit)?;
            Ok(t)
        }
    }

    /// Another swap chain's picture instead, in one step.
    pub fn show(&self, swap: &IDXGISwapChain1) -> Result<()> {
        let k = self.frame.Compositor()?;
        self.frame.SetSurface(&unsafe { k.cast::<ICompositorInterop>()?.CreateCompositionSurfaceForSwapChain(swap)? })?;
        reach_dwm(&k, LIMIT)
    }
}

impl Drop for Tree {
    /// Frees the window's one target slot now; the next look attaches in the same call.
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None);
        let _ = self.target.Close();
    }
}

/// Lets the window's composition tree read what is behind it (Windows 11; fails before).
pub fn host_backdrop(hwnd: HWND, on: bool) -> Result<()> {
    let on = BOOL::from(on);
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), 4) }
}

/// Settings → Personalization → Colors → Transparency effects, and never over Remote Desktop.
pub fn transparency_allowed() -> bool {
    use windows::Win32::{
        System::Registry::*,
        UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION},
    };
    let (mut v, mut n) = (1u32, 4u32);
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            windows::core::w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut n),
        );
        v != 0 && GetSystemMetrics(SM_REMOTESESSION) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test runs in a process of its own, where no other one uses the compositor beside it.
    /// False: this is not that process, and the test has passed there.
    fn alone(name: &str) -> bool {
        if std::env::var_os("FM_TEST_ALONE").is_some() {
            return true;
        }
        let exe = std::env::current_exe().unwrap();
        let out = crate::helper::quiet(exe.to_str().unwrap()).env("FM_TEST_ALONE", "1").args(["--exact", &format!("glass::tests::{name}")]).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains(" 1 passed"), "{said}");
        false
    }

    /// Its thread is stuck, so nothing it is told reaches DWM. The window is free for another
    /// picture then, and the compositor is not used again.
    #[test]
    fn a_compositor_that_does_not_answer_is_given_up() {
        use crate::gfx::{Gfx, tests::{logged, window}};
        if !alone("a_compositor_that_does_not_answer_is_given_up") {
            return;
        }
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, 64, 64, true).unwrap();
        let (q, k) = make().unwrap();
        let (go, wait) = channel::<()>();
        let stuck = DispatcherQueueHandler::new(move || {
            let _ = wait.recv();
            Ok(())
        });
        q.DispatcherQueue().unwrap().TryEnqueue(&stuck).unwrap();
        std::mem::forget(COMPOSITOR.lock().unwrap().replace((q, k.clone())));
        let before = logged("the picture of a glass window");
        g.frame(1.0, |_| ()).unwrap();
        // A tree has the compositor from its brush.
        let same = k.CreateSurfaceBrush().and_then(|b| b.Compositor()).is_ok_and(|c| c == k);
        let r = Tree::with(&k, h, g.swap(), Duration::from_millis(100)).map(|_| ()).map_err(|e| e.code());
        let after = logged("the picture of a glass window");
        let given_up = COMPOSITOR.lock().unwrap().is_none();
        // With a new one, while the thread of the first is still stuck, and after it.
        let mut shown = vec![g.show(h, || ())];
        drop(go);
        g.drop_device();
        g.attach(h, 64, 64, true).unwrap();
        g.frame(1.0, |_| ()).unwrap();
        shown.push(g.show(h, || ()));
        let glass = g.see_through();
        drop(g);
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
        assert!(same && r == Err(LATE) && given_up && shown == [Ok(true), Ok(true)] && glass, "{r:?} {given_up} {shown:?} {glass}");
        assert_ne!(after, before);
    }

    /// Closed while its answer is waited for: that is no answer, and no reason to wait any longer.
    #[test]
    fn a_commit_that_comes_to_nothing_is_an_error() {
        if !alone("a_commit_that_comes_to_nothing_is_an_error") {
            return;
        }
        let (q, k) = make().unwrap();
        let (go, wait) = channel::<()>();
        let (stuck, at_it) = channel();
        let handler = DispatcherQueueHandler::new(move || {
            let _ = (stuck.send(()), wait.recv());
            Ok(())
        });
        q.DispatcherQueue().unwrap().TryEnqueue(&handler).unwrap();
        at_it.recv().unwrap();
        let closer = std::thread::spawn({
            let k = k.clone();
            move || {
                std::thread::sleep(Duration::from_millis(300));
                k.Close().unwrap();
                drop(go);
            }
        });
        let r = reach_dwm(&k, LIMIT);
        closer.join().unwrap();
        std::mem::forget((q, k));
        assert!(r.as_ref().is_err_and(|e| e.code() != LATE), "{r:?}");
    }

    /// Another program holds the window's place for a picture: tried again with every new device, as
    /// long as fm runs, so nothing may be left of a try.
    #[test]
    fn a_refused_backdrop_leaves_no_thread_behind() {
        use crate::gfx::{Gfx, tests::window};
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        if !alone("a_refused_backdrop_leaves_no_thread_behind") {
            return;
        }
        let handles = || {
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n).unwrap() };
            n
        };
        let h = window();
        let device = |g: &mut Gfx| {
            g.drop_device();
            g.attach(h, 64, 64, true).unwrap();
            g.frame(1.0, |_| ()).unwrap();
            g.show(h, || ())
        };
        let (mut held, mut g) = (Gfx::new().unwrap(), Gfx::new().unwrap());
        let first = device(&mut held);
        let mut refused = Vec::new();
        for _ in 0..30 {
            let r = device(&mut g);
            refused.push((r, handles()));
        }
        // A thread and its queue hold some fifteen.
        let wait = std::time::Instant::now();
        while handles() > refused[0].1 + 100 && wait.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let end = handles();
        drop((g, held));
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
        assert!(first == Ok(true) && refused.iter().all(|r| r.0 == Ok(false)), "{first:?} {refused:?}");
        assert!(end <= refused[0].1 + 100, "{} handles, then {end}", refused[0].1);
    }

    /// As after a DWM that started anew, as far as that can be tried here.
    #[test]
    fn a_dead_compositor_is_made_anew() {
        use crate::gfx::{Gfx, tests::window};
        let (h, mut g) = (window(), Gfx::new().unwrap());
        g.attach(h, 64, 64, true).unwrap();
        let (q, k) = make().unwrap();
        k.Close().unwrap();
        std::mem::forget(COMPOSITOR.lock().unwrap().replace((q, k)));
        g.frame(1.0, |_| ()).unwrap();
        let shown = g.show(h, || ());
        let glass = g.see_through();
        drop(g);
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
        assert!(shown == Ok(true) && glass, "{shown:?} {glass}");
    }
}
