//! What the shell's copy engine talks to instead of Windows' own progress window. Everything here
//! runs on the operation's thread, inside the engine's calls.
//! The engine asks `GetOperationStatus` all the time and waits for the answer: a pause is an answer
//! that does not come. PDOPS_PAUSED must never be given: the data would flow on, and while the
//! engine counts, it would give the whole operation up.
use super::*;
use std::cell::OnceCell;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::{IOleWindow, IOleWindow_Impl};
use windows::Win32::UI::Shell::{PropertiesSystem::*, *};
use windows_core::{BOOL, Interface, Ref, Result, implement};

/// Makes `fo` report to the operation of this thread, unless Windows is to show it.
pub fn watch(fo: &IFileOperation) {
    let Some(op) = mine().filter(|o| !o.lock().rights) else { return };
    {
        // No fm window is left: Windows' own window from the start.
        let mut s = op.lock();
        if s.native {
            s.seen = true;
            return;
        }
    }
    let d: IOperationsProgressDialog = Dialog { op, native: Default::default(), above: Default::default(), said: Default::default(), taskbar: Default::default(), drawn: Default::default() }.into();
    if let Err(e) = unsafe { fo.SetProgressDialog(&d) } {
        // Windows' window shows it, as without us.
        crate::prefs::log(&format!("own progress: {e}"));
    }
}

#[implement(IOperationsProgressDialog, IOleWindow)]
struct Dialog {
    op: Arc<Op>,
    /// Windows' own progress window: it takes over once no fm window is left to show ours.
    native: RefCell<Option<IOperationsProgressDialog>>,
    /// The anchor belongs to that window, so that a question stays above it.
    above: Cell<bool>,
    /// What the engine has said that it must be told then: flags, action, mode, places.
    said: RefCell<(u32, SPACTION, u32, [Option<IShellItem>; 3])>,
    taskbar: OnceCell<Option<ITaskbarList3>>,
    drawn: Cell<Option<Instant>>,
}

impl Dialog {
    /// Windows' window, if it is to show this operation.
    fn native(&self) -> Option<IOperationsProgressDialog> {
        if self.native.borrow().is_none() {
            if !self.op.lock().native {
                return None;
            }
            match self.hand_over() {
                Ok(d) => *self.native.borrow_mut() = Some(d),
                Err(e) => {
                    crate::prefs::log(&format!("Windows' progress window: {e}"));
                    let mut s = self.op.lock();
                    // An fm window has to show it instead (`tick`).
                    (s.native, s.unseen) = (false, true);
                    return None;
                }
            }
        }
        let d = self.native.borrow().clone()?;
        if !self.above.get() {
            if let Ok(h) = d.cast::<IOleWindow>().and_then(|w| unsafe { w.GetWindow() }) {
                if unsafe { IsWindow(Some(h)) }.as_bool() {
                    self.above.set(true);
                    unsafe { SetWindowLongPtrW(self.op.anchor(), GWLP_HWNDPARENT, h.0 as isize) };
                }
            }
        }
        Some(d)
    }

    fn hand_over(&self) -> Result<IOperationsProgressDialog> {
        if cfg!(debug_assertions) && std::env::var_os("FM_FAKE_NO_PROGRESS").is_some() {
            return Err(E_FAIL.into());
        }
        let (flags, action, mode, [a, b, c]) = self.said.borrow().clone();
        let (p, y, i) = {
            let s = self.op.lock();
            (s.points, s.bytes, s.items)
        };
        unsafe {
            let d: IOperationsProgressDialog = CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_INPROC_SERVER)?;
            d.StartProgressDialog(HWND::default(), flags)?;
            d.SetOperation(action)?;
            d.SetMode(mode)?;
            let _ = d.UpdateLocations(a.as_ref(), b.as_ref(), c.as_ref());
            let _ = d.UpdateProgress(p.0, p.1, y.0, y.1, i.0, i.1);
            Ok(d)
        }
    }

    /// The taskbar button of the fm window fills up with what was started in it: yellow while that
    /// stands, red with a question. The calls reach another process, so they are made here and only
    /// now and then. `ends`: without this one any more.
    fn button(&self, now: bool, ends: bool) {
        if !now && !ends && self.drawn.get().is_some_and(|t| t.elapsed() < Duration::from_millis(250)) {
            return;
        }
        let home = window(self.op.anchor());
        let ops = self.op.list.lock().unwrap().clone();
        let briefs: Vec<_> = ops
            .iter()
            .filter(|o| !(ends && o.id == self.op.id) && window(o.anchor()) == home)
            .filter_map(|o| {
                let s = o.lock();
                (s.shows() && !s.rights && !s.native).then(|| s.brief())
            })
            .collect();
        let strip = words::strip_of(&briefs);
        if home.is_invalid() || strip.is_none() && self.drawn.get().is_none() {
            return;
        }
        self.drawn.set(Some(Instant::now()));
        let list = self.taskbar.get_or_init(|| unsafe { CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok().filter(|b| unsafe { b.HrInit() }.is_ok()));
        let Some(list) = list else { return };
        let part = strip.as_ref().and_then(|s| s.part);
        let state = match strip.map(|s| s.now) {
            None => TBPF_NOPROGRESS,
            Some(Now::Asking) => TBPF_ERROR,
            Some(Now::Paused | Now::Waiting) => TBPF_PAUSED,
            Some(_) if part.is_some() => TBPF_NORMAL,
            Some(_) => TBPF_INDETERMINATE,
        };
        unsafe {
            let _ = list.SetProgressState(home, state);
            if state != TBPF_NOPROGRESS && state != TBPF_INDETERMINATE {
                // A question while nothing is done yet is red all over.
                let _ = list.SetProgressValue(home, (part.unwrap_or(1.0) * 400.0) as u64, 400);
            }
        }
    }

    /// An answer to the engine, once there is one.
    fn gate(&self) -> PDOPSTATUS {
        let op = &self.op;
        let mut waited = false;
        loop {
            self.button(false, false);
            let waits = op.queued();
            let status = self.native().map(|d| unsafe { d.GetOperationStatus() }.unwrap_or(PDOPS_RUNNING));
            {
                let mut s = op.lock();
                s.heard = Some(Instant::now());
                s.cancel |= matches!(status, Some(PDOPS_CANCELLED | PDOPS_STOPPED));
                if s.cancel {
                    break PDOPS_CANCELLED;
                }
                s.waits = waits;
                if s.waits.is_none() && !s.paused && status != Some(PDOPS_PAUSED) {
                    if s.phase == Phase::Running {
                        s.clock.go();
                    }
                    break PDOPS_RUNNING;
                }
                s.clock.stop();
            }
            if !waited {
                awake(false);
                waited = true;
            }
            op.wait();
        }
    }
}

/// The computer does not fall asleep by itself while an operation works.
fn awake(on: bool) {
    windows_core::link!("kernel32.dll" "system" fn SetThreadExecutionState(flags: u32) -> u32);
    const CONTINUOUS: u32 = 0x8000_0000;
    const SYSTEM_REQUIRED: u32 = 1;
    unsafe { SetThreadExecutionState(if on { CONTINUOUS | SYSTEM_REQUIRED } else { CONTINUOUS }) };
}

#[allow(non_snake_case)]
impl IOperationsProgressDialog_Impl for Dialog_Impl {
    fn StartProgressDialog(&self, _owner: HWND, flags: u32) -> Result<()> {
        awake(true);
        self.said.borrow_mut().0 = flags;
        let mut s = self.op.lock();
        s.seen = true;
        s.phase = Phase::None;
        (s.points, s.bytes, s.items) = Default::default();
        s.heard = Some(Instant::now());
        s.clock.stop();
        s.clock.marks.clear();
        Ok(())
    }
    fn StopProgressDialog(&self) -> Result<()> {
        awake(false);
        if let Some(d) = self.native.borrow().as_ref() {
            let _ = unsafe { d.StopProgressDialog() };
        }
        {
            let mut s = self.op.lock();
            s.clock.stop();
            s.asking = false;
        }
        self.button(true, true);
        Ok(())
    }
    fn SetOperation(&self, action: SPACTION) -> Result<()> {
        self.said.borrow_mut().1 = action;
        if let Some(d) = self.native() {
            let _ = unsafe { d.SetOperation(action) };
        }
        Ok(())
    }
    fn SetMode(&self, mode: u32) -> Result<()> {
        self.said.borrow_mut().2 = mode;
        if let Some(d) = self.native() {
            let _ = unsafe { d.SetMode(mode) };
        }
        let has = |m: _PDMODE| mode & m.0 as u32 != 0;
        let mut s = self.op.lock();
        s.heard = Some(Instant::now());
        s.asking = has(PDM_ERRORSBLOCKING);
        if has(PDM_PREFLIGHT) {
            s.phase = Phase::Counting;
        } else if has(PDM_RUN) {
            s.phase = Phase::Running;
        }
        if s.asking || s.phase != Phase::Running { s.clock.stop() } else { s.clock.go() }
        // The engine asks for nothing more until it has its answer.
        if s.asking {
            drop(s);
            self.button(true, false);
        }
        Ok(())
    }
    fn UpdateProgress(&self, points: u64, points_all: u64, bytes: u64, bytes_all: u64, items: u64, items_all: u64) -> Result<()> {
        let mut s = self.op.lock();
        s.heard = Some(Instant::now());
        s.asking = false;
        s.points = (points, points_all);
        s.bytes = (bytes, bytes_all);
        s.items = (items, items_all);
        if s.phase == Phase::Running {
            let at = s.clock.worked();
            s.clock.mark(at, bytes, points);
        }
        drop(s);
        if let Some(d) = self.native() {
            let _ = unsafe { d.UpdateProgress(points, points_all, bytes, bytes_all, items, items_all) };
        }
        #[cfg(test)]
        {
            let hook = self.op.hook.lock().unwrap().take();
            if let Some(mut f) = hook {
                f(&self.op);
                *self.op.hook.lock().unwrap() = Some(f);
            }
        }
        Ok(())
    }
    fn UpdateLocations(&self, source: Ref<IShellItem>, target: Ref<IShellItem>, item: Ref<IShellItem>) -> Result<()> {
        if let Some(d) = self.native() {
            let _ = unsafe { d.UpdateLocations(source.as_ref(), target.as_ref(), item.as_ref()) };
        }
        self.said.borrow_mut().3 = [source, target, item].map(|i| i.cloned());
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        self.native().map_or(Ok(()), |d| unsafe { d.ResetTimer() })
    }
    fn PauseTimer(&self) -> Result<()> {
        self.native().map_or(Ok(()), |d| unsafe { d.PauseTimer() })
    }
    fn ResumeTimer(&self) -> Result<()> {
        self.native().map_or(Ok(()), |d| unsafe { d.ResumeTimer() })
    }
    fn GetMilliseconds(&self, elapsed: *mut u64, left: *mut u64) -> Result<()> {
        for p in [elapsed, left] {
            if let Some(p) = unsafe { p.as_mut() } {
                *p = 0;
            }
        }
        Ok(())
    }
    fn GetOperationStatus(&self) -> Result<PDOPSTATUS> {
        slowly();
        Ok(self.gate())
    }
}

/// The engine asks once, at the start, and this window owns every later question. Were it gone by
/// then, the engine would give up the rest of the operation without a word.
#[allow(non_snake_case)]
impl IOleWindow_Impl for Dialog_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        let h = self.op.anchor();
        if h.is_invalid() { Err(E_FAIL.into()) } else { Ok(h) }
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

/// `FM_FAKE_SLOW_COPY=ms` (debug builds) holds each question of the engine, to try things out while
/// an operation runs.
pub(super) fn slowly() {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if cfg!(debug_assertions) {
        let ms = *MS.get_or_init(|| std::env::var("FM_FAKE_SLOW_COPY").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
        if ms > 0 {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
}
