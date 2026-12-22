//! What went wrong, in fm.log: panics (with their place), crashes (with the module that failed)
//! and freezes of the UI thread. And the guard for calls that come from COM: a panic must not
//! leave them, or Rust ends the process with every window and every running copy.
use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::{SMTO_BLOCK, SendMessageTimeoutW, WM_NULL};
use windows::core::Result;

/// Every method COM calls runs in this: a panic is logged and answered with E_FAIL.
pub fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    // The panic hook has logged it.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

/// The message the UI thread handles (or handled last), for the record of a freeze.
static DOING: AtomicU32 = AtomicU32::new(0);

pub fn doing(msg: u32) {
    DOING.store(msg, Ordering::Relaxed);
}

/// A UI thread that does not answer for this long is a freeze the user notices.
const FROZEN: Duration = Duration::from_secs(2);

/// Once, when the hub is up.
pub fn start(hub: HWND, resident: bool) {
    std::panic::set_hook(Box::new(|p| {
        let text = p.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        let place = p.location().map(|l| l.to_string()).unwrap_or_default();
        crate::prefs::log(&format!("panic at {place} in thread {}: {text}", std::thread::current().name().unwrap_or("-")));
    }));
    let log = crate::prefs::data_dir().join("fm.log");
    let _ = LOG.set(crate::fsys::wide(&log.to_string_lossy()));
    unsafe {
        SetUnhandledExceptionFilter(Some(crashed));
        if resident {
            // After a crash Windows starts the resident fm again (not after a restart or an update,
            // which start it themselves).
            RegisterApplicationRestart(windows::core::w!("--background").as_ptr(), 4 | 8);
        }
    }
    let hub = hub.0 as isize;
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(FROZEN);
            let asked = Instant::now();
            let answers = |wait: Duration| unsafe { SendMessageTimeoutW(HWND(hub as *mut c_void), WM_NULL, WPARAM(0), LPARAM(0), SMTO_BLOCK, wait.as_millis() as u32, None) }.0 != 0;
            if answers(FROZEN) {
                continue;
            }
            // The hub is gone at the end.
            if unsafe { GetLastError() } != ERROR_TIMEOUT {
                return;
            }
            crate::prefs::log(&format!("the window does not answer; message {:#06x}", DOING.load(Ordering::Relaxed)));
            while !answers(Duration::from_secs(10)) {
                if unsafe { GetLastError() } != ERROR_TIMEOUT {
                    return;
                }
            }
            crate::prefs::log(&format!("the window answers again after {} s", asked.elapsed().as_secs()));
        }
    });
}

/// fm.log, for the crash handler, which must not allocate.
static LOG: OnceLock<Vec<u16>> = OnceLock::new();

/// Text on the stack; what does not fit is cut.
struct Line([u8; 600], usize);

impl std::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.0.len() - self.1);
        self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
        self.1 += n;
        Ok(())
    }
}

/// EXCEPTION_POINTERS and the head of EXCEPTION_RECORD.
#[repr(C)]
struct Pointers {
    record: *const Record,
    context: *const c_void,
}
#[repr(C)]
struct Record {
    code: u32,
    flags: u32,
    next: *const Record,
    address: *const c_void,
}

unsafe extern "system" {
    fn SetUnhandledExceptionFilter(f: Option<unsafe extern "system" fn(*const Pointers) -> i32>) -> *const c_void;
    fn RegisterApplicationRestart(args: *const u16, flags: u32) -> i32;
}

/// The process is about to die (often in a shell extension or a driver): which module, and where
/// in it. The heap may be broken or locked by the very thread that failed, so nothing here uses it.
unsafe extern "system" fn crashed(p: *const Pointers) -> i32 {
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::LibraryLoader::*;
    use windows::core::PCWSTR;
    unsafe {
        let r = &*(*p).record;
        crate::guard::contain(r.code as i32, r.address);
        let mut module = HMODULE::default();
        let mut name = [0u16; 260];
        let at = PCWSTR(r.address.cast());
        let n = if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, at, &mut module).is_ok() { GetModuleFileNameW(Some(module), &mut name) as usize } else { 0 };
        let file = name[..n].rsplit(|&c| c == b'\\' as u16).next().unwrap_or_default();
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut line = Line([0; 600], 0);
        let _ = write!(line, "{secs} crash {:#x} in ", r.code);
        for c in char::decode_utf16(file.iter().copied()) {
            let _ = line.write_char(c.unwrap_or('?'));
        }
        let _ = writeln!(line, "+{:#x}; message {:#06x}", r.address as usize - module.0 as usize, DOING.load(Ordering::Relaxed));
        if let Some(log) = LOG.get()
            && let Ok(h) = CreateFileW(PCWSTR(log.as_ptr()), FILE_APPEND_DATA.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, None)
        {
            let _ = WriteFile(h, Some(&line.0[..line.1]), None, None);
            let _ = CloseHandle(h);
        }
    }
    // EXCEPTION_CONTINUE_SEARCH: Windows deals with it as before.
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_stays_inside_a_com_call() {
        let r: Result<()> = guard(|| {
            let none: Vec<u8> = Vec::new();
            let i = none.len() + 3;
            let _ = none[i];
            Ok(())
        });
        assert_eq!(r.unwrap_err().code(), E_FAIL);
        assert_eq!(guard(|| Ok(5)).unwrap(), 5);
    }
}
