//! What the shell's copy engine talks to instead of Windows' own progress window. Everything here
//! runs on the operation's thread, inside the engine's calls.
//! The engine asks `GetOperationStatus` all the time and waits for the answer: a pause is an answer
//! that does not come. PDOPS_PAUSED must never be given: the data would flow on, and while the
//! engine counts, it would give the whole operation up.
use super::*;
use windows::Win32::System::Ole::{IOleWindow, IOleWindow_Impl};
use windows::Win32::UI::Shell::{PropertiesSystem::*, *};
use windows_core::{BOOL, Ref, Result, implement};

/// The engine shows Windows' own progress until the user can see and stop an operation in fm.
const ON: bool = cfg!(test);

/// Makes `fo` report to the operation of this thread, unless Windows is to show it.
pub fn watch(fo: &IFileOperation) {
    let Some(op) = mine().filter(|o| ON && !o.lock().rights) else { return };
    let d: IOperationsProgressDialog = Dialog { op }.into();
    if let Err(e) = unsafe { fo.SetProgressDialog(&d) } {
        // Windows' window shows it, as without us.
        crate::prefs::log(&format!("own progress: {e}"));
    }
}

#[implement(IOperationsProgressDialog, IOleWindow)]
struct Dialog {
    op: Arc<Op>,
}

impl Dialog {
    /// An answer to the engine, once there is one.
    fn gate(&self) -> PDOPSTATUS {
        let op = &self.op;
        let mut waited = false;
        loop {
            {
                let mut s = op.lock();
                s.heard = Some(Instant::now());
                if s.cancel {
                    break PDOPS_CANCELLED;
                }
                if !s.paused {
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
    fn StartProgressDialog(&self, _owner: HWND, _flags: u32) -> Result<()> {
        awake(true);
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
        let mut s = self.op.lock();
        s.clock.stop();
        s.asking = false;
        Ok(())
    }
    fn SetOperation(&self, _action: SPACTION) -> Result<()> {
        Ok(())
    }
    fn SetMode(&self, mode: u32) -> Result<()> {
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
    fn UpdateLocations(&self, _source: Ref<IShellItem>, _target: Ref<IShellItem>, _item: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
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
