//! Protection against the shell extensions other programs install into every file manager. They
//! run inside fm; these are the known ways one of them ends the whole process, taken away.
use std::collections::HashSet;
use std::sync::Mutex;
use windows::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, HMODULE};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleFileNameExW};
use windows::Win32::System::Threading::{GetCurrentProcess, Sleep};
use windows::core::PCWSTR;

/// Once, before the first window.
pub fn install() {
    unsafe {
        // No "there is no disk in the drive" box from inside a menu.
        SetErrorMode(THREAD_ERROR_MODE(GetErrorMode() | SEM_FAILCRITICALERRORS.0));
        AddVectoredExceptionHandler(1, Some(float_trap));
    }
}

thread_local! {
    /// This thread runs nothing but shell extensions: a crash there costs only the thread.
    static EXPENDABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// The commands this thread runs. Out of their closures, where a crash would keep them for good
    /// and fm would never end again.
    static RUNS: std::cell::RefCell<Vec<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `op` (what holds fm meanwhile) until this is dropped or the thread crashes, whichever comes first.
pub struct Run(());

impl Run {
    pub fn new(op: impl std::any::Any) -> Run {
        RUNS.with_borrow_mut(|r| r.push(Box::new(op)));
        Run(())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let op = RUNS.with_borrow_mut(|r| r.pop());
        drop(op);
    }
}

/// The calling thread serves the shell's menus (shell/host.rs).
pub fn expendable() {
    EXPENDABLE.with(|e| e.set(true));
    // GDI+ stays up from here on: extensions start and stop it from their DllMain, where the
    // first start or the last stop can deadlock.
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        use windows::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput};
        let mut token = 0usize;
        let _ = GdiplusStartup(&mut token, &GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() }, std::ptr::null_mut());
    });
}

/// An extension that switched floating-point traps on for a thread: the next division by zero,
/// anyone's, would end the process. Masked again, and the instruction runs once more.
#[cfg_attr(not(target_arch = "x86_64"), allow(unused_variables))]
unsafe extern "system" fn float_trap(info: *mut EXCEPTION_POINTERS) -> i32 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let (rec, ctx) = (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord);
        if is_float_trap(rec.ExceptionCode.0 as u32) {
            let fx = &mut ctx.Anonymous.FltSave;
            let masked = ctx.MxCsr & 0x1F80 == 0x1F80 && fx.ControlWord & 0x3F == 0x3F;
            ctx.MxCsr = (ctx.MxCsr | 0x1F80) & !0x3F;
            fx.MxCsr = ctx.MxCsr;
            fx.ControlWord |= 0x3F;
            fx.StatusWord &= !0x80FF;
            // Raised by hand rather than by the processor: running on would raise it for ever.
            if !masked {
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

fn is_float_trap(code: u32) -> bool {
    matches!(code, 0xC000_008D..=0xC000_0093 | 0xC000_02B4 | 0xC000_02B5)
}

/// A crash nobody handled (health.rs). In an extension's own code on a menu thread, that thread
/// stops here for good (the host replaces it, as one that hangs); any other crash ends the process.
pub fn contain(code: i32, at: *const std::ffi::c_void) {
    let fault = [EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION].iter().any(|e| e.0 == code);
    if fault && EXPENDABLE.with(|e| e.get()) {
        let name = module_at(at);
        if foreign(&name) {
            crate::prefs::log(&format!("shell extension crashed: {name} ({code:#x})"));
            drop(RUNS.take());
            loop {
                unsafe { Sleep(u32::MAX) };
            }
        }
    }
}

/// Not Windows' code (which may hold locks everybody needs) and not fm's.
fn foreign(module: &str) -> bool {
    let m = module.to_lowercase();
    let own = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase() + "\\";
    !m.is_empty() && m != own && !m.starts_with(&win)
}

fn module_at(address: *const std::ffi::c_void) -> String {
    unsafe {
        let mut m = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(address as *const u16), &mut m).is_err() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let n = K32GetModuleFileNameExW(Some(GetCurrentProcess()), Some(m), &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

/// Keeps every library loaded so far: COM unloads an extension that claims to be done while a
/// timer, a thread or an object of its own still points into it. Explorer keeps them too.
pub fn pin_modules() {
    static PINNED: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
    let mut mods = vec![HMODULE::default(); 1024];
    let mut need = 0u32;
    let size = std::mem::size_of::<HMODULE>();
    unsafe {
        if !K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), (mods.len() * size) as u32, &mut need).as_bool() {
            return;
        }
        mods.truncate(need as usize / size);
        let mut pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner());
        let pinned = pinned.get_or_insert_default();
        for m in mods {
            if !pinned.contains(&(m.0 as usize)) {
                let mut out = HMODULE::default();
                if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, PCWSTR(m.0 as *const u16), &mut out).is_ok() {
                    pinned.insert(m.0 as usize);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;

    #[test]
    fn a_pinned_library_outlives_its_last_release() {
        unsafe {
            let m = LoadLibraryW(w!("mscms.dll")).unwrap();
            pin_modules();
            for _ in 0..4 {
                let _ = windows::Win32::Foundation::FreeLibrary(m);
            }
            assert!(GetModuleHandleW(w!("mscms.dll")).is_ok());
        }
    }

    #[test]
    fn only_other_programs_code_may_crash_alone() {
        assert!(foreign(r"C:\Program Files\7-Zip\7-zip.dll"));
        assert!(!foreign(r"C:\Windows\System32\ntdll.dll"));
        assert!(!foreign(""));
        assert!(!foreign(&std::env::current_exe().unwrap().to_string_lossy()));
    }

    /// Traps switched on, as such an extension leaves them: the division gives NaN, not a crash.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_float_trap_is_masked_again() {
        install();
        let mut csr = 0u32;
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr);
            let on = csr & !0x1F80;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &on);
        }
        let x = std::hint::black_box(0.0f64) / std::hint::black_box(0.0f64);
        assert!(x.is_nan());
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr) };
        assert_eq!(csr & 0x1F80, 0x1F80);
    }
}
