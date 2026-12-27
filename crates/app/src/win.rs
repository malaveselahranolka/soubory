//! Win32 window: custom title bar over Mica, composition swap chain, input routing, child EDITs
//! for search / rename / go-to-folder, folder watching.
use crate::app::{App, Cap, Drag, Focus, Hit, Loc};
use crate::fsys::wide;

use crate::paint;
use std::{
    cell::RefCell,
    ffi::c_void,
    path::{Path, PathBuf},
    rc::Rc,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        Storage::FileSystem::*,
        System::{DataExchange::COPYDATASTRUCT, LibraryLoader::*, Threading::*},
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

pub(crate) mod dev;
mod edits;
mod full;
mod launch;
mod watch;
pub use edits::*;
pub use full::*;
pub use launch::{Launch, opening};
pub use watch::*;

pub const WM_APP_FS: u32 = WM_APP + 10;
pub const WM_APP_THUMB: u32 = WM_APP + 11;
/// Search results (hub, search.rs).
pub const WM_APP_RESULTS: u32 = WM_APP + 56;
/// Folder sizes from the index (search.rs).
pub const WM_APP_SIZES: u32 = WM_APP + 18;
/// An action a UI Automation client asked for (uia.rs).
pub const WM_APP_UIA: u32 = WM_APP + 19;
pub const WM_APP_INDEX: u32 = WM_APP + 13;
pub const WM_APP_OPDONE: u32 = WM_APP + 14;
pub const WM_APP_SHELLLIST: u32 = WM_APP + 15;
pub const WM_APP_DRIVES: u32 = WM_APP + 16;
/// The last running file operation finished (see [`OpGuard`]).
const WM_APP_OPS_IDLE: u32 = WM_APP + 17;
/// Open the command lines other launches handed over (PENDING).
const WM_APP_OPEN: u32 = WM_APP + 20;
/// What a handed-over command line names has been found (hub): lparam = (window asked for, target).
const WM_APP_FOUND: u32 = WM_APP + 55;
/// `fm --quit` from another process (hub).
const WM_APP_QUIT: u32 = WM_APP + 22;
/// Open the picker another app's Open dialog asked for (lparam: pick::start_soon).
const WM_APP_PICK: u32 = WM_APP + 23;
/// Phones, network locations: 0 may have changed, 1 did.
pub const WM_APP_DEVICES: u32 = WM_APP + 60;
/// A late off-thread drive probe completed (fsys.rs).
pub const WM_APP_DRIVES_READY: u32 = WM_APP + 24;
/// A late off-thread folder listing completed (fsys.rs).
pub const WM_APP_DIRLIST: u32 = WM_APP + 25;
/// Something fsys.rs reads off the UI thread is known now (hub): wparam = fsys::KNOWN_*.
pub const WM_APP_KNOWN: u32 = WM_APP + 45;

/// Work still running off the windows: fm's own copy/move/delete threads ([`OpGuard`]) and the
/// shell's (a drop from Explorer, Properties, Extract All) through the process reference below.
/// Closing the last window does not end the process while any runs, as in Explorer.
static OPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The hub for threads that cannot read the UI thread's [`hub`].
pub static HUB_ANY: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn ops_add() {
    OPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn ops_release() -> u32 {
    let left = OPS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) - 1;
    if left == 0 || launch::only_openings(left) {
        let hub = HWND(HUB_ANY.load(std::sync::atomic::Ordering::SeqCst) as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hub), WM_APP_OPS_IDLE, WPARAM(0), LPARAM(0));
        }
    }
    left as u32
}

/// Held by a worker thread for the length of one file operation; create it on the UI thread
/// before the worker starts.
pub struct OpGuard(());

impl OpGuard {
    pub fn new() -> OpGuard {
        ops_add();
        OpGuard(())
    }
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        ops_release();
    }
}

/// The process reference shell threads take with `SHGetInstanceExplorer` (`CTF_PROCESS_REF`)
/// and release when done. A static object: its count is [`OPS`], and [`SHELL`] for those alone.
#[repr(C)]
struct ProcRef {
    vtbl: *const windows::core::IUnknown_Vtbl,
}
// SAFETY: immutable; its methods touch only atomics.
unsafe impl Sync for ProcRef {}

static PROC_REF_VTBL: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
    QueryInterface: proc_ref_qi,
    AddRef: proc_ref_add,
    Release: proc_ref_release,
};
static PROC_REF: ProcRef = ProcRef { vtbl: &PROC_REF_VTBL };

unsafe extern "system" fn proc_ref_qi(this: *mut c_void, iid: *const windows::core::GUID, out: *mut *mut c_void) -> windows::core::HRESULT {
    if out.is_null() {
        return windows::Win32::Foundation::E_POINTER;
    }
    unsafe {
        if !iid.is_null() && *iid == <windows::core::IUnknown as windows::core::Interface>::IID {
            proc_ref_add(this);
            *out = this;
            return windows::Win32::Foundation::S_OK;
        }
        *out = std::ptr::null_mut();
    }
    windows::Win32::Foundation::E_NOINTERFACE
}

unsafe extern "system" fn proc_ref_add(this: *mut c_void) -> u32 {
    // In OPS first, and out of it last: launch.rs compares the two.
    let n = OPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) as u32 + 1;
    if !launch::taken(this) {
        SHELL.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    n
}

unsafe extern "system" fn proc_ref_release(this: *mut c_void) -> u32 {
    if !launch::given_back(this) {
        SHELL.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
    ops_release()
}

static SHELL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// How many threads of the shell's hold this process for work (not for a file they opened).
pub fn shell_threads() -> i32 {
    shell_working() + launch::others()
}

/// Those of them that certainly do: from here a wait for new ones counts. One in doubt may be over, and
/// its end would pass for that of a new one.
pub fn shell_working() -> i32 {
    // Tests have no window that offered it.
    #[cfg(test)]
    launch::offer();
    SHELL.load(std::sync::atomic::Ordering::SeqCst)
}

/// Hub timer that coalesces a burst of drive notifications (one USB stick sends several).
const TIMER_DRIVES: usize = 0xD1;
const TIMER_DEVICES: usize = 0xE4;
/// Ends the window in which fm's own Explorer launch is let through (hub).
const TIMER_EXPLORER: usize = 0xE1;
/// Hub timer: reads the Recent folder's shortcuts ahead of the first visit.
const TIMER_RECENTS: usize = 0xE2;
/// Hub: gives up thumbnails and icons that take too long (`watch_pools`).
const TIMER_POOLS: usize = 0xF1;
static POOLS_WATCHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Window: the next try to draw after a failure (`draw_failed`).
const TIMER_DRAW: usize = 0xF2;
/// The next try to have the blurred desktop behind the window (`Gfx::again`).
const TIMER_GLASS: usize = 0xF3;
/// Gfx::nudge.
const TIMER_AWAKE: usize = 0xF4;
const TIMER_FS: usize = 1;
const TIMER_NOTE: usize = 2;
/// A close that came during a menu, drag or shell dialog, tried again (nested()).
const TIMER_CLOSE: usize = 3;
/// A picker checks that its host still waits (pick::tick).
pub const TIMER_PICK: usize = 0xE3;
const EDIT_SEARCH: usize = 100;
const EDIT_RENAME: usize = 101;
const EDIT_PATH: usize = 102;
const EDIT_BATCH_A: usize = 103;
const EDIT_BATCH_B: usize = 104;
const EDIT_PALETTE: usize = 105;
const EDIT_SIDE: usize = 106;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Search,
    Rename,
    Path,
    BatchA,
    BatchB,
    Palette,
    /// The resize sheet's number.
    Side,
}

struct Edit {
    /// The main window the edit belongs to.
    owner: HWND,
    hwnd: HWND,
    kind: EditKind,
    index: usize,
    /// Rename: the item's path (the list can change under the field).
    path: PathBuf,
    font: HFONT,
    brush: HBRUSH,
    bg: COLORREF,
    fg: COLORREF,
    /// The scale its font was made for.
    scale: f32,
}

struct StopEvent(HANDLE);
unsafe impl Send for StopEvent {}
unsafe impl Sync for StopEvent {}
impl Drop for StopEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Watch {
    stop: std::sync::Arc<StopEvent>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Shell locations are watched through SHChangeNotifyRegister instead.
    shell: u32,
    place: Option<crate::shellns::ShellId>,
    /// Number in WM_APP_FS.
    id: usize,
    dir: PathBuf,
    armed: Armed,
}

thread_local! {
    static EDITS: RefCell<Vec<Edit>> = const { RefCell::new(Vec::new()) };
    static WATCHES: RefCell<Vec<(isize, Watch)>> = const { RefCell::new(Vec::new()) };
    /// Our main windows, oldest first. Each one's App lives behind GWLP_USERDATA.
    static WINDOWS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// Message-only window for process-wide events: thumbnails, the index, a second launch.
    static HUB: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// The window whose TIMER_AWAKE runs.
    static AWAKE: std::cell::Cell<Option<isize>> = const { std::cell::Cell::new(None) };
}

const MAIN_CLASS: PCWSTR = w!("FmMainWindow");
const HUB_CLASS: PCWSTR = w!("FmHub");
/// The resident fm's door for other launches (open_door); solo test runs have none.
const DOOR_CLASS: PCWSTR = w!("FmDoor");
const COPY_OPEN: usize = 0x666D_0001;
/// `fm --quit`: close every window and end the process (installers, instead of a hard kill).
const COPY_QUIT: usize = 0x666D_0003;

/// The App behind one of our main windows; null for any other window.
pub fn app_of(hwnd: HWND) -> *mut App {
    if hwnd.is_invalid() || !WINDOWS.with(|w| w.borrow().contains(&(hwnd.0 as isize))) {
        return std::ptr::null_mut();
    }
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App }
}

pub fn windows() -> Vec<HWND> {
    WINDOWS.with(|w| w.borrow().iter().map(|&h| HWND(h as *mut c_void)).collect())
}

/// A window nobody sees stands for `app`'s, for tests; it goes with the test's thread.
#[cfg(test)]
pub fn stand_in(app: &mut App) {
    unsafe {
        app.hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 10, 10, None, None, None, None).unwrap();
        SetWindowLongPtrW(app.hwnd, GWLP_USERDATA, app as *mut App as isize);
    }
    WINDOWS.with(|w| w.borrow_mut().push(app.hwnd.0 as isize));
}

/// [`app_of`] for a window whose App nobody up the stack holds.
pub fn app_at(hwnd: HWND) -> Option<&'static mut App> {
    unsafe { app_of(hwnd).as_mut() }
}

/// The fm window at this point of the screen, if one is on top there.
pub fn main_window_at(pt: POINT) -> Option<HWND> {
    let h = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
    windows().into_iter().find(|&w| w == h)
}

/// Runs `f` on every open window's App (prefs and favorites changes, index events).
pub fn for_each_app(mut f: impl FnMut(&mut App)) {
    for h in windows() {
        if let Some(app) = unsafe { app_of(h).as_mut() } {
            f(app);
        }
    }
}

/// `f` for every window but `except` (whose App the caller already holds).
pub fn for_each_other_app(except: HWND, mut f: impl FnMut(&mut App)) {
    for h in windows().into_iter().filter(|&h| h != except) {
        if let Some(app) = unsafe { app_of(h).as_mut() } {
            f(app);
        }
    }
}

/// (No App is touched: the caller may hold one.)
pub fn invalidate_all() {
    for h in windows() {
        unsafe { _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false) };
    }
}

pub fn hub() -> HWND {
    HUB.with(|h| HWND(h.get() as *mut c_void))
}

/// This thread is the UI thread of a running fm, for tests; nobody reads what is posted to it.
#[cfg(test)]
pub fn stand_in_hub() {
    let h = unsafe { CreateWindowExW(Default::default(), w!("STATIC"), None, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.unwrap();
    HUB.with(|c| c.set(h.0 as isize));
}

/// The user's environment as it is now (Explorer does the same): programs fm starts get today's
/// PATH, not the one from sign-in or from the terminal that started fm.
pub fn refresh_env() {
    use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock, SetEnvironmentStringsW};
    // fm's own data stays where this process started it.
    let _ = crate::prefs::data_dir();
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token).is_err() {
            return;
        }
        let mut block = std::ptr::null_mut();
        if CreateEnvironmentBlock(&mut block, Some(token), false).is_ok() {
            let _ = SetEnvironmentStringsW(PCWSTR(block as *const u16));
            let _ = DestroyEnvironmentBlock(block);
        }
        let _ = CloseHandle(token);
    }
}

/// `fm --quit`: asks a running fm to close its windows and exit (it finishes running copies and
/// saves prefs and the index first). Never starts one; returns at once.
pub fn ask_quit() {
    unsafe {
        let Ok(m) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\fm.main")) else { return };
        let _ = CloseHandle(m);
        let Ok(door) = FindWindowExW(Some(HWND_MESSAGE), None, DOOR_CLASS, None) else { return };
        let cds = COPYDATASTRUCT { dwData: COPY_QUIT, cbData: 0, lpData: std::ptr::null_mut() };
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(door, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const COPYDATASTRUCT as isize), SMTO_ABORTIFHUNG, 5000, Some(&mut res));
    }
}

/// How a launch joins the single instance (`Local\fm.main`).
pub enum Join {
    /// No fm runs: this process becomes the resident one.
    Owner,
    /// The running fm got the command line (or, for `--background`, simply runs).
    HandedOver,
    /// One runs but cannot be reached (elevated, quitting, hung): this process runs on its own,
    /// for its window only.
    Unjoinable,
}

/// A second launch hands its command line and folder to the resident fm, which opens what it
/// names. An elevated launch never becomes the resident one (a normal launch could not reach
/// it): it hands over to a normal fm or runs alone.
pub fn hand_over(cwd: &Path, raw: &str, background: bool, elevated: bool) -> Join {
    join(cwd, raw, background, elevated, false)
}

fn join(cwd: &Path, raw: &str, background: bool, elevated: bool, retried: bool) -> Join {
    use std::os::windows::ffi::OsStrExt;
    unsafe {
        let name = w!("Local\\fm.main");
        if elevated {
            match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) {
                Ok(m) => {
                    let _ = CloseHandle(m);
                }
                Err(_) => return Join::Unjoinable,
            }
        } else {
            match CreateMutexW(None, false, name) {
                Err(_) => return Join::Unjoinable,
                // The owner's handle stays open for the life of the process: it marks the instance.
                Ok(_) if GetLastError() != ERROR_ALREADY_EXISTS => return Join::Owner,
                // Others let go, so a new resident can start once this one has ended.
                Ok(m) => {
                    let _ = CloseHandle(m);
                }
            }
        }
        if background {
            return Join::HandedOver;
        }
        // The resident fm answers on its own thread, so a busy window never makes this wait.
        for _ in 0..30 {
            if let Ok(door) = FindWindowExW(Some(HWND_MESSAGE), None, DOOR_CLASS, None) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(door, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                // "<cwd>\0<raw>": relative paths resolve against the sender's folder.
                let s: Vec<u16> = cwd.as_os_str().encode_wide().chain([0]).chain(raw.encode_utf16()).collect();
                let cds = COPYDATASTRUCT { dwData: COPY_OPEN, cbData: (s.len() * 2) as u32, lpData: s.as_ptr() as *mut c_void };
                let mut res = 0usize;
                let ok = SendMessageTimeoutW(door, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const COPYDATASTRUCT as isize), SMTO_ABORTIFHUNG, 5000, Some(&mut res));
                if ok.0 != 0 && res != 0 {
                    return Join::HandedOver;
                }
                if ok.0 != 0 && !retried {
                    // Turned away: that fm is quitting. Once it is gone, this launch is the new one.
                    if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                        let _ = WaitForSingleObject(h, 15000);
                        let _ = CloseHandle(h);
                    }
                    return join(cwd, raw, background, elevated, true);
                }
                return Join::Unjoinable;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Join::Unjoinable
    }
}

/// Run as administrator over a normal session (the full half of a split token). With UAC off
/// or as the built-in Administrator every process has that token, and that is the normal one.
pub fn is_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevationType, TokenElevationTypeFull};
    if cfg!(debug_assertions) && std::env::var_os("FM_FAKE_ELEVATED").is_some() {
        return true;
    }
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut t = TOKEN_ELEVATION_TYPE::default();
        let mut n = 0u32;
        let ok = GetTokenInformation(token, TokenElevationType, Some(&mut t as *mut _ as *mut c_void), std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32, &mut n).is_ok();
        let _ = CloseHandle(token);
        ok && t == TokenElevationTypeFull
    }
}

/// The resident fm's door: a message-only window on its own thread that takes handed-over
/// command lines and `--quit`, answers at once and passes them to the UI thread (the hub). A
/// window stuck on a slow share then never makes a launch time out and start a second fm.
/// `class`: DOOR_CLASS, or a test's own (`--dev-door`) so a test never meets the user's fm.
fn open_door(class: Vec<u16>) {
    std::thread::spawn(move || unsafe {
        let class = PCWSTR(class.as_ptr());
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(door_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        if CreateWindowExW(WINDOW_EX_STYLE(0), class, None, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst.into()), None).is_err() {
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
}

unsafe extern "system" fn door_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg != WM_COPYDATA || l.0 == 0 {
            return DefWindowProcW(hwnd, msg, w, l);
        }
        let cds = &*(l.0 as *const COPYDATASTRUCT);
        let hub = Some(HWND(HUB_ANY.load(std::sync::atomic::Ordering::SeqCst) as *mut c_void));
        match cds.dwData {
            COPY_QUIT => {
                let _ = PostMessageW(hub, WM_APP_QUIT, WPARAM(0), LPARAM(0));
                LRESULT(1)
            }
            COPY_OPEN => {
                let n = cds.cbData as usize / 2;
                let text = if n == 0 || cds.lpData.is_null() {
                    String::new()
                } else {
                    String::from_utf16_lossy(std::slice::from_raw_parts(cds.lpData as *const u16, n))
                };
                let (cwd, raw) = text.split_once('\0').unwrap_or(("", &text));
                let Ok(mut p) = PENDING.lock() else { return LRESULT(0) };
                if QUITTING.load(std::sync::atomic::Ordering::SeqCst) {
                    return LRESULT(0);
                }
                p.push((PathBuf::from(cwd), raw.to_string()));
                let _ = PostMessageW(hub, WM_APP_OPEN, WPARAM(0), LPARAM(0));
                LRESULT(1)
            }
            // Another app's Open dialog (fm_dialog_shim): the explicit ACK tells it a picker comes.
            fm_dialog_shim::proto::COPY_PICK => {
                let words = if cds.cbData < 2 || cds.lpData.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2)
                };
                let Some(req) = fm_dialog_shim::proto::Request::decode(words) else { return LRESULT(0) };
                if QUITTING.load(std::sync::atomic::Ordering::SeqCst) {
                    return LRESULT(0);
                }
                crate::pick::start_soon(req.pipe, HUB_ANY.load(std::sync::atomic::Ordering::SeqCst), WM_APP_PICK);
                LRESULT(fm_dialog_shim::proto::ACK)
            }
            _ => LRESULT(0),
        }
    }
}

/// The message loop of the process. `resident`: it stays when the last window closes, as Explorer
/// does (folder opens are instant and the index stays warm); "Ukončit Soubory" ends it.
pub fn run(raw: &str, cwd: &Path, background: bool, resident: bool, pick: Option<&str>) -> i32 {
    RESIDENT.store(resident, std::sync::atomic::Ordering::SeqCst);
    unsafe {
        crate::gfx::prewarm();
        let _ = windows::Win32::System::Ole::OleInitialize(None);
        crate::win::trace("ole");
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        menu_mode(crate::theme::Shade::System);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let (icon, small) = app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: MAIN_CLASS,
            hIcon: icon,
            hIconSm: small,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hub_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(hub_proc),
            hInstance: hinst.into(),
            lpszClassName: HUB_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&hub_wc);
        if let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HUB_CLASS,
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        ) {
            HUB.with(|c| c.set(h.0 as isize));
            HUB_ANY.store(h.0 as isize, std::sync::atomic::Ordering::SeqCst);
            launch::offer();
            watch_drives(h);
            let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(h);
            crate::shell::clipboard_changed();
            crate::health::start(h);
        }
        // A test run may open a door under its own class: the resident's way into fm, tested.
        let dev_door = std::env::args().skip_while(|a| a != "--dev-door").nth(1);
        if resident {
            open_door(DOOR_CLASS.as_wide().iter().copied().chain([0]).collect());
        } else if let Some(c) = dev_door {
            open_door(wide(&c));
        }
        if resident {
            crate::defaultfm::heal_at_start();
            // Message-only windows get no broadcasts: this hidden one hears the session end.
            let _ = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                HUB_CLASS,
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            );
        }

        if pick.is_none() {
            crate::shelf::start();
        }
        // After OleInitialize: shell places (`::{…}`, `shell:`) parse through COM.
        let first = match pick {
            Some(pipe) => crate::pick::start(pipe),
            None if background => crate::session::at_logon(),
            None if raw.trim() == "--restore" => crate::session::resume(),
            None => (raw.trim().is_empty() || crate::session::dev())
                .then(crate::session::start)
                .flatten()
                .or_else(|| open_target(crate::target::parse_soon(raw, cwd), None)),
        };
        if resident {
            crate::session::register();
        }
        if first.is_none() && !resident {
            return 1;
        }
        // A started picker has no index: searches filter the folder's listing (search.rs).
        if pick.is_none() {
            crate::search::start();
            crate::batch::recover();
        }
        // Recents reads every shortcut in Windows' Recent folder the first time; do that while
        // nobody waits for it.
        if !dev_run() && pick.is_none() {
            SetTimer(Some(hub()), TIMER_RECENTS, 3000, None);
        }
        crate::removal::sync();
        if let Some(app) = first.and_then(|h| app_of(h).as_mut()) {
            dev_flags(app);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Files copied here must stay pasteable after we are gone (Explorer never exits). First,
        // so a paste elsewhere does not wait for the snapshot; retried while another app holds
        // the clipboard open.
        for _ in 0..10 {
            if windows::Win32::System::Ole::OleFlushClipboard().is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        crate::search::stop();
        crate::shellwin::finish();
        // (What still writes keeps the process anyway, unless Windows ends it.)
        crate::bg::saved(std::time::Duration::from_secs(10));
        msg.wParam.0 as i32
    }
}

fn taskbar_created() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

thread_local! {
    /// How many fm window messages are being handled on this thread, one inside another.
    static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A message handled inside another fm window message: a menu, dialog, drag or COM call is
/// running its own message loop with some window's App up the stack. Whatever would free or
/// rework an App (a close, a selection from outside) waits until that loop is over.
pub fn nested() -> bool {
    DEPTH.with(|d| d.get()) > 1
}

/// One level of DEPTH for a frame that holds an App: wndproc, the edit subclass, OLE's drop calls.
pub struct Busy(());

impl Busy {
    pub fn new() -> Busy {
        DEPTH.with(|d| d.set(d.get() + 1));
        Busy(())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

static RESIDENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_resident() -> bool {
    RESIDENT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Command lines handed over by other launches (door thread), opened by WM_APP_OPEN on the UI
/// thread: (sender's folder, line).
static PENDING: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());


/// The process ends once no window is left, unless resident; a copy or move still running keeps
/// it (windowless) until it ends, a file being opened only for a while.
fn quit_if_done() {
    if windows().is_empty() && !RESIDENT.load(std::sync::atomic::Ordering::SeqCst) {
        if let Some(d) = launch::stays(ASKED.load(std::sync::atomic::Ordering::SeqCst)) {
            if d < std::time::Duration::MAX {
                unsafe { SetTimer(Some(hub()), launch::TIMER_LAUNCH, d.as_millis() as u32 + 1, None) };
            }
            return;
        }
        // A handed-over line not opened yet opens first (its window then ends the process).
        let Ok(p) = PENDING.lock() else { return };
        if !p.is_empty() {
            return;
        }
        QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(p);
        unsafe { PostQuitMessage(0) };
    }
}

/// Set (under the PENDING lock) once the message loop is ending: the door turns launches away.
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The user or an installer told fm to end.
static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// "Ukončit Soubory": every window closes and the process ends (a resident one too).
pub fn quit_all(_: &mut App) {
    quit_everything();
}

fn quit_everything() {
    RESIDENT.store(false, std::sync::atomic::Ordering::SeqCst);
    ASKED.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::session::end(false);
    let open = windows();
    for &h in &open {
        unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    // No window to close: the last-window check never runs, so end here (or when copies end).
    if open.is_empty() {
        quit_if_done();
    }
}

/// What a command line names: a window on it, Explorer for places only Explorer shows, or a
/// message when nothing is there.
pub fn open_target(t: crate::target::Target, near: Option<HWND>) -> Option<HWND> {
    use crate::target::Target;
    match t {
        Target::Open { loc, select } => {
            let h = open_window(loc, near, None)?;
            if let Some(app) = unsafe { app_of(h).as_mut() } {
                if select.is_some() {
                    app.reload(select.as_deref());
                }
            }
            unsafe {
                let _ = SetForegroundWindow(h);
            }
            Some(h)
        }
        Target::Later(text) => {
            let h = open_window(crate::target::start_loc("home"), near, None)?;
            if let Some(app) = unsafe { app_of(h).as_mut() } {
                crate::address::enter(app, &text, crate::address::How::Here);
            }
            unsafe {
                let _ = SetForegroundWindow(h);
            }
            Some(h)
        }
        Target::Explorer(args) => {
            launch_explorer(&args);
            None
        }
        Target::Missing(text) => {
            unsafe {
                MessageBoxW(None, &HSTRING::from(text), w!("Soubory"), MB_ICONWARNING | MB_SETFOREGROUND);
            }
            None
        }
    }
}

/// Another program sends this window to a place (the shell's window list).
pub fn navigate(app: &mut App, text: String) {
    use crate::target::Target;
    let cwd = app.tab().loc.folder().map(Path::to_path_buf).unwrap_or_default();
    crate::bg::run(app, move || crate::target::parse_soon(&text, &cwd), |app, t| match t {
        Target::Open { loc, select } => app.go_select(loc, select),
        Target::Later(s) => crate::address::enter(app, &s, crate::address::How::Here),
        Target::Explorer(a) => launch_explorer(&a),
        Target::Missing(m) => app.fail(&m),
    });
}

/// A folder another app opened, as a tab of `near` (the user's choice). False when it needs a
/// window after all: nothing was named, or that window is a picker or inside a menu or a drag.
fn open_as_tab(t: &crate::target::Target, near: Option<HWND>) -> bool {
    let crate::target::Target::Open { loc, select } = t else { return false };
    let Some(app) = near.and_then(|h| unsafe { app_of(h).as_mut() }) else { return false };
    if !app.prefs.open_in_tab || app.pick.is_some() || app.sheet_open() || app.busy() || DEPTH.with(|d| d.get()) > 0 {
        return false;
    }
    match app.tabs.iter().position(|t| t.loc == *loc) {
        Some(i) => crate::panes::show(app, i),
        None => app.new_tab(loc.clone()),
    }
    if select.is_some() {
        app.reload(select.as_deref());
    }
    unsafe {
        if IsIconic(app.hwnd).as_bool() {
            let _ = ShowWindow(app.hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(app.hwnd);
    }
    true
}

/// A message that needs an answer or must not be missed.
pub fn alert(app: &App, text: &str) {
    unsafe {
        MessageBoxW(Some(app.hwnd), &HSTRING::from(text), w!("Soubory"), MB_ICONWARNING);
    }
}

/// A longer answer to a question, to be read in peace.
pub fn tell(app: &App, text: &str) {
    unsafe {
        MessageBoxW(Some(app.hwnd), &HSTRING::from(text), w!("Soubory"), MB_ICONINFORMATION);
    }
}

/// Yes or no; No is the default.
pub fn confirm(app: &App, text: &str) -> bool {
    unsafe { MessageBoxW(Some(app.hwnd), &HSTRING::from(text), w!("Soubory"), MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2) == IDYES }
}

/// The keyboard goes to the window itself; open text fields see their focus end.
pub fn focus_window(app: &App) {
    if !app.offscreen {
        unsafe {
            let _ = SetFocus(Some(app.hwnd));
        }
    }
}

/// Signalled for a few seconds while fm itself starts Explorer, so the dialogkit watcher (which
/// replaces new Explorer windows by fm) leaves that one alone.
fn explorer_event() -> Option<HANDLE> {
    thread_local! {
        static EV: std::cell::Cell<Option<HANDLE>> = const { std::cell::Cell::new(None) };
    }
    EV.with(|c| {
        if c.get().is_none() {
            c.set(unsafe { CreateEventW(None, true, false, w!("Local\\fm.explorer-allow")) }.ok());
        }
        c.get()
    })
}

/// Starts Explorer itself (never a folder verb, which would come back to fm) with `args`.
pub fn launch_explorer(args: &str) {
    if let Some(e) = explorer_event() {
        unsafe {
            let _ = SetEvent(e);
            SetTimer(Some(hub()), TIMER_EXPLORER, 8000, None);
        }
    }
    let exe = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("explorer.exe");
    let mut cmd = std::process::Command::new(exe);
    // Explorer reads its own command line (no escapes): pass it verbatim.
    std::os::windows::process::CommandExt::raw_arg(&mut cmd, args);
    if cmd.spawn().is_err() {
        crate::prefs::log("explorer.exe could not be started");
    }
}

/// "Otevřít v Průzkumníkovi": the escape hatch to Explorer for what this window shows.
pub fn open_in_explorer(app: &mut App) {
    let t = app.tab();
    if t.loc.folder().is_some_and(|d| crate::shell::refused(app.hwnd, &[d.into()])) {
        return;
    }
    // (It would select the twin of an odd one.)
    let focused = t.sel.focus.filter(|&f| t.sel.is(f) && f < t.entries.len()).map(|f| t.path_of(f)).filter(|p| !crate::fsys::odd(p));
    launch_explorer(&crate::target::explorer_args(&t.loc, focused.as_deref()));
}

/// Opens a main window on `loc`. `near`: cascade from that window (Ctrl+N, a second launch);
/// otherwise it goes where the last window was closed. `pick`: a picker, centred over its host's
/// window and foreground.
pub fn open_window(loc: Loc, near: Option<HWND>, pick: Option<crate::pick::Picker>) -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let mut app = Box::new(App::new(loc));
        crate::win::trace("app_new");
        crate::prefs::load(&mut app);
        app.prefs.window = crate::session::place().or(app.prefs.window);
        crate::viewstore::enter(app.tab_mut(), false);
        // Its listing (file types, hidden files) and layout (bottom bar) follow from the request.
        let select = pick.as_ref().map(|p| p.req.name.clone()).filter(|n| !n.is_empty());
        if let Some(p) = pick {
            app.prefs.show_hidden |= p.req.hidden;
            app.pick = Some(p);
        }
        // App::new built the sidebar and the theme from default prefs.
        if !app.prefs.favorites.is_empty() || !app.prefs.saved.is_empty() || !app.prefs.side_hidden.is_empty() || app.prefs.side_tree || app.prefs.start == "overview" {
            crate::sidebar::rebuild(&mut app);
        }
        if app.prefs.style != Default::default() {
            app.theme = crate::theme::Theme::of(app.prefs.style);
            menu_mode(app.prefs.style.shade);
        }
        app.reload(None);
        let app_raw: *mut App = Box::into_raw(app);
        crate::win::trace("prefs_sidebar_reload");

        // Initial size in DIPs, scaled for the primary monitor.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let (s, work) = (scale_on(mon, dx), work_area(mon));
        // A picker cannot be minimized, like the system dialog it replaces: its host stays
        // disabled until it answers, and a minimized picker left the host unusable.
        let style = if (*app_raw).pick.is_some() { WS_OVERLAPPEDWINDOW & !WS_MINIMIZEBOX } else { WS_OVERLAPPEDWINDOW };
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
            MAIN_CLASS,
            w!("Soubory"),
            style | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            ((1120.0 * s) as i32).min(work.right - work.left),
            ((720.0 * s) as i32).min(work.bottom - work.top),
            None,
            None,
            Some(hinst.into()),
            Some(app_raw as *const c_void),
        );
        // shortcut: if creation fails before WM_NCCREATE the App leaks; it never does in practice.
        let Ok(hwnd) = hwnd else { return None };
        crate::win::trace("create_window");
        let app = &mut *app_raw;
        setup_dwm(app);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        set_title(app);
        watch_current(app);
        // reload ran before the window existed; async replies need its handle.
        if matches!(app.tab().loc, Loc::Search { .. } | Loc::Shell { .. }) || app.tab().loading {
            app.reload(None);
        } else {
            crate::search::request_sizes(app);
        }
        if app.tab().loc == Loc::Home {
            crate::home::look(app);
        }
        crate::win::trace("dwm_title_watch");
        crate::droptarget::register(hwnd);
        if app.pick.is_some() {
            if select.is_some() {
                app.reload(select.as_deref());
            }
            place_picker(app);
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            SetTimer(Some(hwnd), TIMER_PICK, 1000, None);
            // The host stopped waiting meanwhile: nobody to pick for.
            if app.pick.as_mut().is_some_and(|p| !p.ready(hwnd)) {
                close(app);
            }
        } else if let Some(r) = near.filter(|&n| !IsIconic(n).as_bool()).and_then(beside) {
            // Twice: a move to a monitor with another scale resizes the window by the ratio.
            for _ in 0..2 {
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        } else {
            let restored = crate::prefs::restore_window(app);
            let maximized = restored && app.prefs.window.is_some_and(|w| w.1);
            // Windows' own place for a first window does not ask whether a large one still fits.
            let mut r = RECT::default();
            if !restored && GetWindowRect(hwnd, &mut r).is_ok() {
                let r = cascade(r, work_area(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)), 0);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            let _ = ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else if restored { SW_SHOWNORMAL } else { SW_SHOWDEFAULT });
        }
        crate::win::trace("shown");
        crate::jumplist::refresh(app.prefs.favorites.clone());
        if !dev_run() && app.pick.is_none() && crate::prefs::first_run(app) {
            crate::sidebar::first_run(app);
            app.welcome();
        }
        if std::env::args().any(|a| a == "--dev-first-run") {
            app.welcome();
        }
        crate::shelf::opened(app);
        Some(hwnd)
    }
}

/// Where a window opened from `near` goes: its size, a little down and right, on its monitor. A
/// maximized or snapped neighbour counts with the place it would be restored to.
fn beside(near: HWND) -> Option<RECT> {
    unsafe {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(near, &mut wp).ok()?;
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(near, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return None;
        }
        // Workspace coordinates: a taskbar at the top or left shifts them.
        let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
        let n = wp.rcNormalPosition;
        let off = 26 * GetDpiForWindow(near) as i32 / 96;
        Some(cascade(RECT { left: n.left + dx, top: n.top + dy, right: n.right + dx, bottom: n.bottom + dy }, mi.rcWork, off))
    }
}

/// `near` moved by `off`, whole inside `work`; past its edge a new cascade starts at the top left.
fn cascade(near: RECT, work: RECT, off: i32) -> RECT {
    let w = (near.right - near.left).min(work.right - work.left);
    let h = (near.bottom - near.top).min(work.bottom - work.top);
    let (mut x, mut y) = (near.left + off, near.top + off);
    if x < work.left || y < work.top || x + w > work.right || y + h > work.bottom {
        (x, y) = (work.left, work.top);
    }
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// A picker is dialog-sized and centred over its host's window, inside that monitor's work area.
fn place_picker(app: &App) {
    unsafe {
        let owner = HWND(app.pick.as_ref().map_or(0, |p| p.req.owner) as *mut c_void);
        let mut r = RECT::default();
        let over_owner = !owner.is_invalid() && IsWindow(Some(owner)).as_bool() && !IsIconic(owner).as_bool() && GetWindowRect(owner, &mut r).is_ok();
        let mon = MonitorFromWindow(if over_owner { owner } else { app.hwnd }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return;
        }
        let work = mi.rcWork;
        if !over_owner {
            r = work;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = scale_on(mon, dx);
        let w = ((940.0 * s) as i32).min(work.right - work.left);
        let h = ((620.0 * s) as i32).min(work.bottom - work.top);
        let x = ((r.left + r.right) / 2 - w / 2).clamp(work.left, work.right - w);
        let y = ((r.top + r.bottom) / 2 - h / 2).clamp(work.top, work.bottom - h);
        let _ = SetWindowPos(app.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Drives and media come and go (USB sticks, mapped network drives, eject, a disc): every
/// sidebar and "Tento počítač" follows, as in Explorer.
fn watch_drives(hub: HWND) {
    crate::fsys::set_drive_hub(hub.0 as isize);
    let Some(pc) = crate::shellns::ShellId::known(&FOLDERID_ComputerFolder) else { return };
    let entry = SHChangeNotifyEntry { pidl: pc.as_ptr() as *mut windows::Win32::UI::Shell::Common::ITEMIDLIST, fRecursive: false.into() };
    let events = SHCNE_DRIVEADD.0 | SHCNE_DRIVEREMOVED.0 | SHCNE_MEDIAINSERTED.0 | SHCNE_MEDIAREMOVED.0;
    let reg = unsafe { SHChangeNotifyRegister(hub, SHCNRF_ShellLevel | SHCNRF_InterruptLevel, events as i32, WM_APP_DRIVES, 1, &entry) };
    trace(if reg != 0 { "drive_watch" } else { "drive_watch_failed" });
    // The registration lives as long as the process; keep its ID list alive with it.
    std::mem::forget(pc);
    crate::devices::watch(hub);
}

/// Drives may have changed, says a window's own work: all of them follow once it is finished.
pub fn check_drives() {
    unsafe {
        let _ = PostMessageW(Some(hub()), WM_APP_DRIVES, WPARAM(0), LPARAM(0));
    }
}

fn drives_changed() {
    crate::fsys::drives_changed();
    // What a search leaves out is another list now.
    crate::search::rerun_soon();
    follow_drives(crate::fsys::gone);
    for_each_app(crate::search::check_disks);
    crate::removal::sync();
}

/// The drive `root` is to be ejected: every tab leaves it.
pub fn leave_drive(root: &str) {
    follow_drives(|p| crate::links::on(p, root));
}

/// Sidebars, "Tento počítač" and tabs on drives that went away, in every window.
fn follow_drives(left: impl Fn(&Path) -> bool) {
    for_each_app(|a| follow_drives_in(a, &left));
}

pub(crate) fn follow_drives_in(a: &mut App, left: impl Fn(&Path) -> bool) {
    let gone = |loc: &Loc| loc.dir_shown().is_some_and(&left);
    // What the shelf holds comes back with its drive.
    let drives = |loc: &Loc| matches!(loc, Loc::Computer | Loc::Shelf | Loc::Home);
    crate::sidebar::rebuild(a);
    crate::placebar::drives_changed(a);
    crate::dups::forget(&left);
    crate::usage::forget(&left);
    crate::compare::leave(a, &left);
    crate::search::leave_drives(a, &left);
    // Tabs on a drive that went away go to "Tento počítač", like Explorer; a rename there is
    // cancelled first so its edit does not outlive the item.
    let (cur, focus) = (a.cur, a.focus);
    for i in 0..a.tabs.len() {
        let on_gone = gone(&a.tabs[i].loc);
        // What could not be shown may be there now (another stick on that letter).
        if !on_gone && a.tabs[i].error.is_some() {
            a.tabs[i].stale = true;
            if i == cur && !a.busy() {
                a.reload(None);
            }
            continue;
        }
        if !on_gone && i != cur && drives(&a.tabs[i].loc) {
            a.tabs[i].stale = true;
            continue;
        }
        if !on_gone && !(i == cur && drives(&a.tabs[i].loc)) {
            continue;
        }
        a.cur = i;
        if on_gone {
            if i == cur {
                commit_rename(a, true);
            }
            crate::dups::leave(a.tab_mut());
            a.go(Loc::Computer);
        } else if a.busy() {
            // Under a press or band: flush_deferred lists it once the rows may move.
            a.tabs[i].stale = true;
        } else {
            a.reload(None);
        }
    }
    // Layout, search field, focus, watch and title are per window: back to the visible tab.
    a.cur = cur;
    a.focus = focus;
    sync_search_field(a);
    a.relayout();
    watch_current(a);
    set_title(a);
    a.invalidate();
}

/// Late answers of drive probes: names, icons, sizes, and whether a disc is in.
fn drives_ready() {
    follow_drives(crate::fsys::gone);
    crate::removal::sync();
    answered();
}

/// Drives or shares that kept someone waiting answered, or failed after all.
fn answered() {
    crate::media::recheck();
    for_each_app(crate::app::roots_answered);
    if crate::fsys::owed() {
        known(crate::fsys::KNOWN_ITEMS);
    }
}

/// WM_APP_KNOWN: names, free space or a drive that kept everyone waiting.
pub(crate) fn known(what: usize) {
    if what == crate::fsys::KNOWN_ANSWER {
        return answered();
    }
    if what == crate::fsys::KNOWN_TAGS {
        return for_each_app(|a| crate::shell::show_tags(a, a.busy()));
    }
    if what == crate::fsys::KNOWN_NAMES {
        crate::fsys::names_heard();
    }
    for_each_app(|a| match what {
        crate::fsys::KNOWN_SPACE => {
            crate::sidebar::refresh_usage(&mut a.side_rows);
            crate::facts::follow(a);
        }
        crate::fsys::KNOWN_ITEMS => crate::app::paths_answered(a),
        _ => {
            crate::sidebar::rebuild(a);
            set_title(a);
            a.invalidate();
        }
    });
}

unsafe extern "system" fn hub_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != WM_NULL {
        crate::health::doing(msg);
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        match msg {
            WM_APP_THUMB => {
                crate::thumbs::arrived(w, l);
                invalidate_all();
                crate::quicklook::repaint();
                Some(LRESULT(0))
            }
            crate::preview::WM_APP_PREVIEW => {
                crate::preview::arrived(l);
                Some(LRESULT(0))
            }
            crate::icons::WM_APP_ICON => {
                crate::icons::arrived(l);
                invalidate_all();
                Some(LRESULT(0))
            }
            WM_APP_INDEX => {
                crate::search::index_event(w, l);
                Some(LRESULT(0))
            }
            WM_APP_RESULTS => {
                crate::search::arrived(l);
                Some(LRESULT(0))
            }
            crate::shelf::WM_APP_SHELF => {
                crate::shelf::arrived(*Box::from_raw(l.0 as *mut crate::shelf::News));
                Some(LRESULT(0))
            }
            crate::bg::WM_APP_BG => {
                crate::bg::arrived(w, l);
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                crate::shell::clipboard_changed();
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == launch::TIMER_LAUNCH => {
                let _ = KillTimer(Some(hwnd), launch::TIMER_LAUNCH);
                quit_if_done();
                Some(LRESULT(0))
            }
            WM_APP_OPS_IDLE => {
                quit_if_done();
                Some(LRESULT(0))
            }
            WM_APP_OPEN => {
                let mut pending = PENDING.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
                if pending.iter().any(|p| p.1.trim() == "--restore") {
                    pending.retain(|p| p.1.trim() != "--restore");
                    crate::session::resume();
                }
                // Looked up off this thread; the guard keeps a process without windows until the
                // answer has been posted.
                let guard = OpGuard::new();
                std::thread::spawn(move || {
                    let _guard = guard;
                    let com = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok();
                    for (cwd, raw) in pending {
                        // Without a place (Win+E) a window is asked for.
                        let found = Box::into_raw(Box::new((raw.trim().is_empty(), crate::target::parse_soon(&raw, &cwd))));
                        let hub = HWND(HUB_ANY.load(std::sync::atomic::Ordering::SeqCst) as *mut c_void);
                        if PostMessageW(Some(hub), WM_APP_FOUND, WPARAM(0), LPARAM(found as isize)).is_err() {
                            drop(Box::from_raw(found));
                        }
                    }
                    if com {
                        windows::Win32::System::Com::CoUninitialize();
                    }
                });
                Some(LRESULT(0))
            }
            WM_APP_FOUND => {
                let near = GetForegroundWindow();
                let near = if app_of(near).is_null() { windows().last().copied() } else { Some(near) };
                let (window, t) = *Box::from_raw(l.0 as *mut (bool, crate::target::Target));
                if window && crate::session::start().is_some() {
                    return Some(LRESULT(0));
                }
                if window || !open_as_tab(&t, near) {
                    open_target(t, near);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == TIMER_EXPLORER => {
                let _ = KillTimer(Some(hwnd), TIMER_EXPLORER);
                if let Some(e) = explorer_event() {
                    let _ = windows::Win32::System::Threading::ResetEvent(e);
                }
                Some(LRESULT(0))
            }
            WM_APP_QUIT => {
                quit_everything();
                Some(LRESULT(0))
            }
            WM_APP_PICK => {
                crate::pick::opened(l);
                Some(LRESULT(0))
            }
            // Restart Manager (an installer) asks to close the app: not while a copy runs.
            // Environment variables changed (System settings, an installer): only the session
            // window gets this broadcast, so it runs once.
            WM_SETTINGCHANGE if l.0 != 0 && PCWSTR(l.0 as *const u16).to_string().is_ok_and(|s| s == "Environment") => {
                refresh_env();
                None
            }
            WM_QUERYENDSESSION => Some(LRESULT(
                (l.0 as u32 & ENDSESSION_CLOSEAPP == 0 || launch::stays(true).is_none()) as isize,
            )),
            WM_ENDSESSION => {
                // Logging off, shutting down, or Restart Manager closing the app: save, then end
                // (a logoff ends the process anyway; Restart Manager may not).
                if w.0 != 0 {
                    let since = crate::progress::cancel_all();
                    for_each_app(|a| {
                        crate::prefs::save(a);
                    });
                    crate::session::end(true);
                    crate::bg::saved(std::time::Duration::from_secs(4));
                    crate::search::stop();
                    crate::progress::wait_for_end(since);
                    QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
                    PostQuitMessage(0);
                }
                Some(LRESULT(0))
            }
            WM_APP_DRIVES => {
                SetTimer(Some(hwnd), TIMER_DRIVES, 300, None);
                Some(LRESULT(0))
            }
            WM_APP_DEVICES if w.0 == 1 && l.0 == 0 => {
                drives_changed();
                Some(LRESULT(0))
            }
            WM_APP_DEVICES => {
                SetTimer(Some(hwnd), TIMER_DEVICES, 1500, None);
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == TIMER_DEVICES => {
                let _ = KillTimer(Some(hwnd), TIMER_DEVICES);
                crate::devices::look(hwnd);
                Some(LRESULT(0))
            }
            WM_APP_DRIVES_READY => {
                drives_ready();
                Some(LRESULT(0))
            }
            WM_APP_KNOWN => {
                known(w.0);
                Some(LRESULT(0))
            }
            WM_DEVICECHANGE => Some(crate::removal::device_change(w, l)),
            crate::removal::WM_APP_REMOVAL => {
                crate::removal::message(w, l);
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == crate::removal::TIMER_AWAY => {
                crate::removal::tick();
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == TIMER_DRIVES => {
                let _ = KillTimer(Some(hwnd), TIMER_DRIVES);
                crate::devices::look(hwnd);
                drives_changed();
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == TIMER_RECENTS => {
                let _ = KillTimer(Some(hwnd), TIMER_RECENTS);
                std::thread::spawn(|| {
                    let com = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok();
                    crate::shell::recent_items(200);
                    if com {
                        windows::Win32::System::Com::CoUninitialize();
                    }
                });
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == crate::progress::TIMER => {
                crate::progress::tick();
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == crate::session::TIMER => {
                crate::session::tick();
                Some(LRESULT(0))
            }
            WM_TIMER if w.0 == TIMER_POOLS => {
                if !(crate::thumbs::watch() | crate::icons::watch() | crate::preview::watch() | crate::quicklook::rest()) {
                    let _ = KillTimer(Some(hwnd), TIMER_POOLS);
                    POOLS_WATCHED.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                Some(LRESULT(0))
            }
            WM_TIMER => {
                crate::search::tick(w.0);
                Some(LRESULT(0))
            }
            WM_APP_OPDONE => {
                crate::undo::done(Box::from_raw(l.0 as *mut crate::undo::Done));
                // The drives' fill bars follow what the operation wrote or freed.
                for_each_app(|a| {
                    crate::sidebar::refresh_usage(&mut a.side_rows);
                    let here = crate::panes::shown(a).filter_map(|k| a.tabs[k].loc.dir_shown().map(Path::to_path_buf)).collect();
                    crate::facts::ask(a, here);
                    crate::tree::refresh(a);
                    a.invalidate();
                });
                Some(LRESULT(0))
            }
            _ => None,
        }
    }));
    match r {
        Ok(Some(r)) => r,
        Ok(None) => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        Err(e) => {
            crate::prefs::log(&format!("panic in hub (msg {msg:#x}): {}", panic_text(&e)));
            LRESULT(0)
        }
    }
}

/// Test hooks for scripts/dev (no synthesized input): --dev-select N, --dev-rename,
/// --dev-search TEXT, --dev-goto, --dev-usage, --dev-view icons|list|columns|gallery.
fn dev_flags(app: &mut App) {
    let args: Vec<String> = std::env::args().collect();
    let val = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    if let Some(v) = val("--dev-view") {
        let view = match v.as_str() {
            "icons" => crate::app::View::Icons,
            "columns" => crate::app::View::Columns,
            "gallery" => crate::app::View::Gallery,
            "tiles" => crate::app::View::Tiles,
            "names" => crate::app::View::Names,
            _ => crate::app::View::List,
        };
        app.set_view(view);
    }
    if let Some(k) = val("--dev-sort") {
        use crate::fsys::SortKey;
        let key = match k.as_str() {
            "modified" => SortKey::Modified,
            "created" => SortKey::Created,
            "size" => SortKey::Size,
            "kind" => SortKey::Kind,
            _ => SortKey::Name,
        };
        app.set_sort(key);
    }
    if let Some(g) = val("--dev-group") {
        app.set_group(crate::groups::GroupKey::from_pref(&g));
    }
    if let Some(y) = val("--dev-scroll").and_then(|v| v.parse::<f32>().ok()) {
        app.tab_mut().scroll = y;
        app.clamp_scroll();
    }
    if args.iter().any(|a| a == "--dev-usage") {
        crate::usage::toggle(app);
    }
    if let Some(p) = val("--dev-settings").and_then(|v| v.parse::<usize>().ok()) {
        crate::settings::open(app);
        crate::settings::show_page(app, p);
    }
    if let Some(l) = val("--dev-look") {
        dev::look(app, &l);
    }
    if let Some(n) = val("--dev-select").and_then(|v| v.parse::<usize>().ok()) {
        if n < app.tab().entries.len() {
            app.tab_mut().sel.select_only(n);
        }
    }
    if args.iter().any(|a| a == "--dev-rename") {
        begin_rename(app);
    }
    if let Some(t) = val("--dev-search") {
        focus_search(app);
        if let Some((h, _)) = edit_of(app.hwnd, EditKind::Search) {
            let w = wide(&t);
            unsafe {
                let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
            }
        }
    }
    if let Some(q) = val("--dev-palette") {
        crate::palette::open(app);
        if let Some((h, _)) = edit_of(app.hwnd, EditKind::Palette) {
            let w = wide(&q);
            unsafe {
                let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
            }
        }
    }
    if args.iter().any(|a| a == "--dev-goto") {
        go_to_folder(app);
    }
    if args.iter().any(|a| a == "--dev-ql") {
        crate::quicklook::toggle(app);
    }
    crate::droptarget::dev(app, &args);
    // Clicks the sidebar row with this label through the real hit test and click handlers.
    if let Some(label) = val("--dev-side") {
        let row = app.side_rows.iter().position(|r| matches!(r, crate::sidebar::Row::Item { label: l, .. } if *l == label));
        if let Some(r) = row.map(|i| crate::paint::side_row_rect(app, i)) {
            app.mouse_down(r.cx(), r.cy(), false, false);
            app.mouse_up(r.cx(), r.cy(), false, false);
        }
    }
    if let Some(script) = val("--dev-keys") {
        if !dev_keys(app, &script, val("--dev-out")) {
            return;
        }
    }
    app.invalidate();
}

/// `--dev-keys "sel:0,ctrl+d,wait:1500,dump,ctrl+z,…"`: feeds keys to the app's own key handler
/// (never synthesized input), pumping messages between steps; `dump` appends the folder listing
/// and the status note to `--dev-out`. False once a step closed the window (a picker's Enter or
/// Esc): its App is gone, and the script stops there.
fn dev_keys(app: &mut App, script: &str, out: Option<String>) -> bool {
    let mut log = String::new();
    let hwnd = app.hwnd;
    // The longest the UI thread spent on one message ("longest" logs and resets it).
    let longest = std::cell::Cell::new((0, 0));
    // False when the window went away; the process's WM_QUIT is posted again for the main loop.
    let pump = |ms: u64| unsafe {
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(ms) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return false;
                }
                let _ = TranslateMessage(&msg);
                let t = std::time::Instant::now();
                DispatchMessageW(&msg);
                longest.set(longest.get().max((t.elapsed().as_millis(), msg.message)));
            }
            if !IsWindow(Some(hwnd)).as_bool() {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        true
    };
    let mut alive = true;
    for step in script.split(',').map(str::trim) {
        let (mods, key) = match step.rsplit_once('+') {
            Some((m, k)) => (m, k),
            None => ("", step),
        };
        let (ctrl, shift) = (mods.contains("ctrl"), mods.contains("shift"));
        if dev::step(app, step, &mut log) {
            if !pump(50) {
                alive = false;
                break;
            }
            continue;
        }
        if let Some(n) = step.strip_prefix("sel:").and_then(|n| n.parse::<usize>().ok()) {
            if n < app.tab().entries.len() {
                app.tab_mut().sel.select_only(n);
                app.invalidate();
            }
        } else if let Some(ms) = step.strip_prefix("wait:").and_then(|n| n.parse::<u64>().ok()) {
            if !pump(ms) {
                alive = false;
                break;
            }
        } else if step == "ended" || step.starts_with("gone:") {
            // Until every file operation has ended, until PATH is no longer there: at most a minute.
            for _ in 0..3000 {
                if step.strip_prefix("gone:").map_or(!crate::progress::running(), |p| !Path::new(p).exists()) {
                    break;
                }
                alive = pump(20);
                if !alive {
                    break;
                }
            }
            if !alive {
                break;
            }
        } else if step == "go:bin" || step == "go:net" {
            let loc = if step == "go:bin" { crate::shellns::recycle_bin() } else { crate::shellns::network() };
            if let Some(l) = loc {
                app.go(l);
            }
        } else if let Some(p) = step.strip_prefix("go:") {
            app.go(Loc::Folder(PathBuf::from(p)));
        } else if let Some(p) = step.strip_prefix("eject:") {
            crate::removal::eject(app, Path::new(p));
        } else if let Some(p) = step.strip_prefix("removal:").filter(|_| cfg!(debug_assertions)) {
            #[cfg(debug_assertions)]
            {
                log += &crate::removal::dev(p);
            }
            let _ = p;
        } else if let Some(ms) = step.strip_prefix("stall:").and_then(|n| n.parse::<u64>().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        } else if step == "crash" && cfg!(debug_assertions) {
            unsafe { std::ptr::read_volatile(8 as *const u8) };
        } else if step == "recents" {
            app.go(Loc::Recents);
        } else if let Some(n) = step.strip_prefix("tab:").and_then(|n| n.parse::<usize>().ok()) {
            app.switch_tab(n);
        } else if step == "state" {
            // What is on screen now, with nothing listed for it.
            let t = app.tab();
            let pane = |p: &crate::views::Pane| format!("{}:{}{}{}", p.dir.file_name().unwrap_or_default().to_string_lossy(), p.entries.len(), if p.since.is_some() { " loading" } else { "" }, p.error.as_deref().unwrap_or_default());
            log += &format!("{} {:?} n={} loading={} waiting={} says={:?} error={:?} left={:?} right={:?} title={} took={:?} req={:?} watch=[{}]\n", since_start_ms(), t.loc, t.entries.len(), t.loading, t.waiting, crate::app::waiting_text(t).0, t.error, t.cols_left.iter().map(pane).collect::<Vec<_>>(), t.col_right.as_ref().map(pane), t.loc.title(), t.took, t.req.as_ref().map(|r| r.id), watch_state(app));
        } else if cfg!(debug_assertions) && (step.starts_with("sidemenu:") || step.starts_with("tabmenu:") || step.starts_with("chevron:") || step.starts_with("crumbmenu:")) {
            // sidemenu:LABEL:MS[:PICK], tabmenu:N:MS…, crumbmenu:N:MS… (N "-": beside them)
            #[cfg(debug_assertions)]
            {
                let mut it = step.splitn(3, ':');
                let (kind, what, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or("1000"));
                crate::shell::menudev::arm(rest);
                let pt = to_screen(app, 80.0, 80.0);
                match kind {
                    "sidemenu" => {
                        let k = app.side_rows.iter().position(|r| match r {
                            crate::sidebar::Row::Item { label, .. } => label.contains(what),
                            crate::sidebar::Row::Tag(k) => crate::theme::TAGS[*k].1 == what,
                            _ => false,
                        });
                        crate::shell::sidebar_menu(app, k.unwrap_or(0), pt)
                    }
                    "chevron" => crate::shell::crumb_menu(app, what.parse().unwrap_or(0)),
                    "tabmenu" => crate::tabs::menu(app, what.parse().ok(), pt),
                    _ => crate::shell::path_menu(app, what.parse().ok(), pt),
                }
                log += &format!("{step}\n{}", crate::shell::menudev::log());
            }
        } else if cfg!(debug_assertions) && (step.starts_with("menu:") || step.starts_with("bgmenu:") || step.starts_with("moremenu:")) {
            // The context menu of the selection, of the folder, the ⋯ menu: MS on screen, then written out.
            #[cfg(debug_assertions)]
            {
                let (kind, rest) = step.split_once(':').unwrap_or_default();
                crate::shell::menudev::arm(rest);
                let mut pt = to_screen(app, app.lay.body.x + 60.0, app.lay.body.y + 60.0);
                if std::env::var_os("FM_MENU_LOW").is_some() {
                    pt.y = unsafe { GetSystemMetrics(SM_CYSCREEN) } - 300;
                }
                let t = std::time::Instant::now();
                match kind {
                    "menu" => crate::shell::item_menu(app, pt),
                    "moremenu" => crate::shell::more_menu(app),
                    _ => crate::shell::background_menu(app, pt),
                }
                log += &format!("{step} {} ms\n{}", t.elapsed().as_millis(), crate::shell::menudev::log());
            }
        } else if let Some(spec) = step.strip_prefix("batch:") {
            // batch:Mode:a:b — opens the sheet on the selection and fills it.
            let mut it = spec.splitn(3, ':');
            let mode = match it.next() {
                Some("Add") => crate::batch::Mode::Add,
                Some("Format") => crate::batch::Mode::Format,
                _ => crate::batch::Mode::Replace,
            };
            if app.batch.is_none() {
                crate::batch::open(app);
            }
            crate::batch::set_mode(app, mode);
            if let Some(b) = app.batch.as_mut() {
                b.a = it.next().unwrap_or("").to_string();
                b.b = it.next().unwrap_or("").to_string();
            }
            batch_fields(app);
            app.invalidate();
        } else if let Some(side) = step.strip_prefix("resize:") {
            // resize:SIDE opens the sheet on the selection and types the number.
            crate::resize::open(app);
            if let Some((h, _)) = edit_of(app.hwnd, EditKind::Side).filter(|_| !side.is_empty()) {
                let w = wide(side);
                let _ = unsafe { SetWindowTextW(h, PCWSTR(w.as_ptr())) };
            }
        } else if step == "merge" {
            // The merge sheet on the selection; keys order the rows and start it.
            crate::actions::merge::open(app);
        } else if crate::devlist::step(app, step, &mut log) || crate::tree::dev(app, step, &mut log) {
        } else if step == "longest" {
            let (ms, msg) = longest.replace((0, 0));
            log += &format!("longest message {ms} ms ({msg:#x})\n");
        } else if let Some(text) = step.strip_prefix("fail:") {
            app.fail(text);
        } else if step == "pane" {
            app.preview_on = !app.preview_on;
            app.relayout();
            app.invalidate();
        } else if step == "pane?" {
            let focus = unsafe { GetFocus() };
            log += &format!("pane {} focus {} {:?} hover {:?} {}\n", app.pane.state(), if focus == app.hwnd { "fm" } else if focus.is_invalid() { "none here" } else { "other" }, app.focus, app.hover, app.pane.dev());
            for_each_other_app(hwnd, |a| log += &format!("  other window: {:?} {} {}\n", a.tab().loc.title(), a.pane.state(), a.pane.dev()));
        } else if let (true, Some(v)) = (cfg!(debug_assertions), step.strip_prefix("textsize:")) {
            // Another Windows text size, as the broadcast brings it.
            unsafe {
                std::env::set_var("FM_FAKE_TEXT", v);
                SendMessageW(app.hwnd, WM_SETTINGCHANGE, None, None);
            }
        } else if step == "rects" {
            let mut say = |h: HWND| {
                let mut r = RECT::default();
                unsafe {
                    let _ = GetWindowRect(h, &mut r);
                    log += &format!("{},{} {}x{} max={}\n", r.left, r.top, r.right - r.left, r.bottom - r.top, IsZoomed(h).as_bool());
                }
            };
            say(hwnd);
            for_each_other_app(hwnd, |a| say(a.hwnd));
        } else if step == "compare?" {
            log += &crate::compare::dev(app);
            crate::panes::beside(app, |a| log += &crate::compare::dev(a));
        } else if step == "settings" {
            crate::settings::open(app);
        } else if let Some(n) = step.strip_prefix("other:").and_then(|n| n.parse::<usize>().ok()) {
            // Selects an item in the other windows.
            for_each_other_app(hwnd, |a| {
                let n = n.min(a.tab().entries.len().saturating_sub(1));
                a.tab_mut().sel.select_only(n);
                a.invalidate();
            });
        } else if let Some(what) = step.strip_prefix("until:") {
            // Until Quick Look, or the pane without it, says WHAT: at most a minute.
            let t = std::time::Instant::now();
            let said = |app: &App| {
                let ql = crate::quicklook::dev("place");
                if ql == "closed" { format!("{} {}", app.pane.state(), app.pane.dev()) } else { format!("{} {ql}", crate::quicklook::dev("?")) }.contains(what)
            };
            while alive && !said(app) && t.elapsed().as_secs() < 60 {
                alive = pump(5);
            }
            if !alive {
                break;
            }
            log += &format!("until {what}: {} after {} ms\n", said(app), t.elapsed().as_millis());
        } else if step == "ql" {
            crate::quicklook::toggle(app);
        } else if let Some(what) = step.strip_prefix("ql:") {
            let t = std::time::Instant::now();
            let r = crate::quicklook::dev(what);
            let ms = t.elapsed().as_millis();
            if !r.is_empty() || ms > 300 {
                log += &format!("ql {what} [{ms} ms]: {r}\n");
            }
        } else if step == "batchok" {
            crate::batch::apply(app);
        } else if step == "selall" {
            app.tab_mut().sel.select_all();
        } else if step == "dumpshell" {
            // Counts only, plus items that came from the scratch folder: never the user's own.
            let t = app.tab();
            log += &format!("loc={} count={} loading={} error={:?}\n", t.loc.title(), t.entries.len(), t.loading, t.error);
            for e in t.entries.iter().filter(|e| e.origin.as_deref().unwrap_or("").contains("scratchpad")) {
                log += &format!("  {} | from {} | deleted>0={} | shell={}\n", e.name, e.origin.clone().unwrap_or_default(), e.modified > 0, e.shell.is_some());
            }
        } else if step == "place" {
            // Where the tab is, its path bar and what it shows.
            let t = app.tab();
            let path: Vec<String> = (0..20).map_while(|k| crate::paint::crumb_path(app, k)).map(|l| l.title()).collect();
            let names: Vec<String> = t.entries.iter().take(12).map(|e| format!("{}{}", e.name, if e.is_dir { "/" } else { "" })).collect();
            log += &format!("place {} | {} | {} položek: {} | sel {:?} | tabs {} | err {:?} | note {:?}\n", t.loc.title(), path.join(" > "), t.entries.len(), names.join(" ; "), t.focused_name(), app.tabs.len(), t.error, app.status_note.as_ref().map(|n| n.text.clone()));
        } else if let Some(n) = step.strip_prefix("name:") {
            if let Some(i) = app.tab().entries.iter().position(|e| e.name == n) {
                app.tab_mut().sel.select_only(i);
                app.invalidate();
            }
        } else if step == "parent" {
            app.up();
        } else if step == "groups" {
            // Labels and sizes, then a hit-test round trip over the real window geometry.
            let gs: Vec<String> = app.shown_groups().iter().map(|g| format!("{}:{}+{}", g.label, g.start, g.len)).collect();
            log += &format!("groups [{}] scroll={}
", gs.join(" | "), app.tab().scroll);
            let b = app.lay.body;
            let pinned = app.pinned_header().map(|(_, r)| r);
            let (mut ok, mut bad) = (0, Vec::new());
            for i in app.visible_items() {
                let r = app.item_rect(i);
                let (x, y) = if app.tab().view == crate::app::View::Icons {
                    let (icon, _) = crate::paint::tile_parts(app, i);
                    (icon.cx(), icon.cy())
                } else if app.tab().view == crate::app::View::Tiles {
                    let (_, name) = crate::paint::tiles_parts(app, i);
                    (name.cx(), name.cy())
                } else {
                    (r.x + 40.0, r.cy())
                };
                if !b.contains(x, y) || pinned.is_some_and(|p| p.contains(x, y)) {
                    continue;
                }
                if app.hit(x, y) == crate::app::Hit::Row(i) { ok += 1 } else { bad.push(i) }
            }
            for g in 0..app.shown_groups().len() {
                let r = app.group_header_rect(g);
                let (x, y) = (r.x + 30.0, r.cy());
                if b.contains(x, y) && !pinned.is_some_and(|p| p.contains(x, y)) && app.hit(x, y) != crate::app::Hit::Group(g) {
                    bad.push(10_000 + g);
                }
            }
            log += &format!("hit ok={ok} bad={bad:?} pinned={:?}
", app.pinned_header().map(|(g, r)| (g, r.y)));
        } else if step == "sizes" {
            let t = app.tab();
            let v: Vec<String> = t.entries.iter().filter(|e| e.is_dir).map(|e| if e.size_known() { format!("{}={}", e.name, e.size) } else { format!("{}=?", e.name) }).collect();
            log += &format!("sizes [{}] order [{}]\n", v.join(" "), t.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(" "));
        } else if step == "procref" {
            // What a shell thread with CTF_PROCESS_REF sees.
            let before = OPS.load(std::sync::atomic::Ordering::SeqCst);
            let held = unsafe { windows::Win32::UI::Shell::SHGetInstanceExplorer() };
            let during = OPS.load(std::sync::atomic::Ordering::SeqCst);
            let ok = held.is_ok();
            drop(held);
            log += &format!("procref ok={ok} ops {before} -> {during} -> {}\n", OPS.load(std::sync::atomic::Ordering::SeqCst));
        } else if step == "close" {
            // Last step: the window goes once the message loop runs.
            unsafe {
                let _ = PostMessageW(Some(app.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            log += &format!("close with ops={}\n", OPS.load(std::sync::atomic::Ordering::SeqCst));
            break;
        } else if step == "sel" {
            let t = app.tab();
            let names: Vec<&str> = t.sel.indices().into_iter().filter_map(|i| t.entries.get(i)).map(|e| e.name.as_str()).collect();
            log += &format!("sel {:?} [{}] focus {:?}
", t.loc, names.join(" ; "), t.sel.focus.and_then(|f| t.entries.get(f)).map(|e| e.name.clone()));
        } else if step == "dump" {
            app.reload(None);
            alive = pump(300);
            if !alive {
                break;
            }
            let names: Vec<String> = app.tab().entries.iter().map(|e| e.name.clone()).collect();
            log += &format!("{} | note: {}\n", names.join(" ; "), app.status_note.as_ref().map(|n| n.text.clone()).unwrap_or_default());
        } else {
            let vk = match key {
                "del" => VK_DELETE,
                "ins" => VK_INSERT,
                "enter" => VK_RETURN,
                "esc" => VK_ESCAPE,
                "tab" => VK_TAB,
                "space" => VK_SPACE,
                "f2" => VK_F2,
                "f5" => VK_F5,
                "left" => VK_LEFT,
                "right" => VK_RIGHT,
                "down" => VK_DOWN,
                "up" => VK_UP,
                "back" => VK_BACK,
                "add" => VK_ADD,
                "sub" => VK_SUBTRACT,
                "mul" => VK_MULTIPLY,
                k if k.len() == 1 => VIRTUAL_KEY(k.to_ascii_uppercase().as_bytes()[0] as u16),
                _ => continue,
            };
            app.key(vk, ctrl, shift, false);
            if !pump(50) {
                alive = false;
                break;
            }
        }
    }
    if let Some(o) = out {
        let _ = std::fs::write(o, log);
    }
    alive
}

/// `--dev-startup FILE`: phase timings (ms since process creation) go to FILE.trace.
pub fn trace(label: &str) {
    static OUT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let out = OUT.get_or_init(|| {
        let args: Vec<String> = std::env::args().collect();
        args.iter().position(|a| a == "--dev-startup").and_then(|i| args.get(i + 1)).cloned()
    });
    let Some(out) = out else { return };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{out}.trace")) {
        let _ = writeln!(f, "{label}: {}", since_start_ms());
    }
}

fn since_start_ms() -> u64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = Default::default();
        if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_err() {
            return 0;
        }
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let now = (unix.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
        let created: FILETIME = c;
        let t = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
        now.saturating_sub(t) / 10_000
    }
}

/// `--dev-startup FILE`: after the first presented frame, writes the ms since the process was
/// created (the cold-start budget is 300 ms).
fn startup_probe() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let args: Vec<String> = std::env::args().collect();
    let Some(out) = args.iter().position(|a| a == "--dev-startup").and_then(|i| args.get(i + 1)) else { return };
    unsafe {
        let (mut c, mut e, mut k, mut u) = Default::default();
        if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_ok() {
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let now = (unix.as_nanos() / 100) as u64 + 116_444_736_000_000_000; // FILETIME ticks
            let created: FILETIME = c;
            let t = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
            let _ = std::fs::write(out, format!("{}", now.saturating_sub(t) / 10_000));
        }
    }
}

/// Dev/test runs (`--dev-*`) must not overwrite the user's saved window and view.
pub fn dev_run() -> bool {
    std::env::args().any(|a| a.starts_with("--dev-"))
}

/// fm.exe's own icon (resource 1, from assets\fm.ico) at the large and small system sizes; the
/// stock folder icon if it is missing.
fn app_icons() -> (HICON, HICON) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let load = |m: SYSTEM_METRICS_INDEX| {
            let s = GetSystemMetrics(m);
            LoadImageW(Some(hinst.into()), PCWSTR(1 as _), IMAGE_ICON, s, s, LR_DEFAULTCOLOR).map(|h| HICON(h.0)).ok()
        };
        match (load(SM_CXICON), load(SM_CXSMICON)) {
            (Some(big), Some(small)) => (big, small),
            _ => (folder_icon(), folder_icon()),
        }
    }
}

fn folder_icon() -> HICON {
    unsafe {
        let mut sii = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        if SHGetStockIconInfo(SIID_FOLDER, SHGSI_ICON | SHGSI_LARGEICON, &mut sii).is_ok() {
            sii.hIcon
        } else {
            HICON::default()
        }
    }
}

/// Undocumented uxtheme ordinals 135/136 (SetPreferredAppMode, FlushMenuThemes): native menus
/// dark with Windows, or as the user fixed it. Absent on old builds, then menus stay light.
fn menu_mode(shade: crate::theme::Shade) {
    unsafe {
        let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return;
        };
        if let Some(f) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(match shade {
                crate::theme::Shade::System => 1, // AllowDark
                crate::theme::Shade::Dark => 2,   // ForceDark
                crate::theme::Shade::Light => 3,  // ForceLight
            });
        }
        if let Some(f) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

/// The theme again after the user's choice or Windows' colours changed, in one window.
pub fn restyle(app: &mut App) {
    let theme = crate::theme::Theme::of(app.prefs.style);
    // The last picture of the plain look covers the change (`Gfx::show`): without the holes that show
    // the Mica, or the new one would be seen through it.
    if app.mica && theme.glass.is_some() && crate::glass::transparency_allowed() {
        app.mica = false;
        paint_now(app);
    }
    app.theme = theme;
    menu_mode(app.prefs.style.shade);
    // Its text carries the colours of the theme it was set in.
    app.pane.forget_bitmap();
    // The backdrop is part of the device's composition tree: another kind needs a new one. The
    // window's frame changes with its first picture (paint_now), not under the old one.
    if app.gfx.as_ref().is_some_and(|g| !g.has_device() || g.see_through() != wants_backdrop(app)) {
        drop_device(app);
        // Its first picture lies over the last one for a moment, and nobody knows yet whether there
        // will be Mica: paint_now asks for the next one when there is.
        app.mica = false;
    } else {
        setup_dwm(app);
    }
    app.relayout();
    rebuild_edits(app);
    crate::quicklook::restyle(app);
    app.invalidate();
}

/// Glass with the blurred desktop behind it; without it (transparency effects off, Remote
/// Desktop) the same glass lies on a painted ground.
fn wants_backdrop(app: &App) -> bool {
    app.theme.glass.is_some() && crate::glass::transparency_allowed()
}

/// Shell work started in a pool: watched until it ends.
pub fn watch_pools() {
    let hub = hub();
    // Setting a running timer again would put it off for as long as work keeps coming.
    if !hub.is_invalid() && !POOLS_WATCHED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        unsafe {
            SetTimer(Some(hub), TIMER_POOLS, 1000, None);
        }
    }
}

/// Frees what was made for the window's device; the next paint attaches a new one.
fn drop_device(app: &mut App) {
    forget_bitmaps(app);
    if let Some(g) = app.gfx.as_mut() {
        g.drop_device();
    }
}

fn forget_bitmaps(app: &mut App) {
    if let Some(dc) = app.gfx.as_ref().and_then(|g| g.dc()).map(|dc| dc.as_raw() as usize) {
        app.icons.forget_device(dc);
        crate::thumbs::forget_dc(dc);
    }
    app.pane.forget_bitmap();
}

fn setup_dwm(app: &mut App) {
    unsafe {
        let dark = BOOL::from(app.theme.is_dark());
        let _ = DwmSetWindowAttribute(
            app.hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            4,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            app.hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            4,
        );
        let hc = app.theme.mode == crate::theme::Mode::HighContrast;
        let glass = app.theme.glass.is_some();
        let backdrop = if hc || glass { DWMSBT_NONE } else { DWMSBT_MAINWINDOW };
        app.mica = !hc
            && !glass
            && DwmSetWindowAttribute(
                app.hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&backdrop as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
                4,
            )
            .is_ok();
        let m = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(app.hwnd, &m);
    }
}

/// The window's name for Windows.
fn title(app: &App) -> String {
    match &app.tab().loc {
        Loc::Folder(p) if app.prefs.path_title => p.display().to_string(),
        loc => loc.title(),
    }
}

pub fn set_title(app: &mut App) {
    // Every navigation, tab switch and change of the pane passes here.
    crate::tree::follow_open(app);
    if app.offscreen || app.hwnd.is_invalid() {
        return;
    }
    if app.guest {
        // The title is the other pane's; what comes back after a restart is of both.
        return crate::session::touch();
    }
    // A picker carries its dialog's title and stays out of the shell's window list ("Show in
    // folder" must not navigate it).
    if let Some(p) = &app.pick {
        let t = wide(p.title());
        unsafe {
            let _ = SetWindowTextW(app.hwnd, PCWSTR(t.as_ptr()));
        }
        return;
    }
    crate::shellwin::sync(app);
    crate::session::touch();
    let t = wide(&title(app));
    unsafe {
        let _ = SetWindowTextW(app.hwnd, PCWSTR(t.as_ptr()));
    }
}

pub fn close(app: &App) {
    unsafe {
        let _ = PostMessageW(Some(app.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn caption(app: &mut App, c: Cap) {
    unsafe {
        match c {
            // A picker is modal for its host (open_window): minimized, it would leave it blocked.
            Cap::Min if app.pick.is_some() => {}
            Cap::Min => {
                let _ = ShowWindow(app.hwnd, SW_MINIMIZE);
            }
            Cap::Max if app.full.is_some() => toggle_full(app),
            Cap::Max => {
                let _ = ShowWindow(
                    app.hwnd,
                    if IsZoomed(app.hwnd).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
            }
            Cap::Close => close(app),
        }
    }
}

pub fn wheel_lines() -> u32 {
    let mut n = 3u32;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&mut n as *mut u32).cast()),
            Default::default(),
        );
    }
    n.clamp(1, 20)
}

pub fn to_screen(app: &App, x: f32, y: f32) -> POINT {
    let mut p = POINT {
        x: (x * app.scale) as i32,
        y: (y * app.scale) as i32,
    };
    unsafe {
        let _ = ClientToScreen(app.hwnd, &mut p);
    }
    p
}

pub fn to_client(app: &App, mut p: POINT) -> (f32, f32) {
    unsafe {
        let _ = ScreenToClient(app.hwnd, &mut p);
    }
    (p.x as f32 / app.scale, p.y as f32 / app.scale)
}

/// Puts a window made from a tab of `from` under the pointer, as big as that window is when not
/// maximized, with its top edge on the monitor.
pub fn place_at(from: &App, app: &App, p: POINT) {
    let Some(([l, t, r, b], _)) = crate::prefs::placement(from) else { return };
    unsafe {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut mi);
        let (dx, dy) = ((160.0 * app.scale) as i32, (24.0 * app.scale) as i32);
        let y = (p.y - dy).clamp(mi.rcWork.top, (mi.rcWork.bottom - 2 * dy).max(mi.rcWork.top));
        let _ = SetWindowPos(app.hwnd, None, p.x - dx, y, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Ctrl+N: a new window on the same folder (Explorer), in this process.
pub fn new_window(app: &App) {
    // A picker answers one dialog; a --pick fm would live on for a window that is not one.
    if app.pick.is_some() {
        return;
    }
    let loc = match &app.tab().loc {
        Loc::Search { .. } => crate::fsys::known_place(&FOLDERID_Profile).map_or(Loc::Computer, Loc::Folder),
        other => other.clone(),
    };
    if let Some(h) = open_window(loc, Some(app.hwnd), None) {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
    }
}

// ---- painting ------------------------------------------------------------------------------------------

/// One frame now (devlist.rs measures it).
pub fn paint_for_dev(app: &mut App) {
    paint_now(app);
}

/// A frame that could not be drawn: tried again after a pause that grows. Only a lost device is
/// made anew; after any other error the bitmaps are, in case one of them was the cause, and the
/// device when that did not help: the next one does without the graphics card.
fn draw_failed(app: &mut App, e: &Error) {
    if crate::gfx::device_lost(e) {
        drop_device(app);
    } else if e.code() != crate::glass::LATE {
        forget_bitmaps(app);
    }
    let Some(g) = app.gfx.as_mut() else { return };
    let wait = g.trouble.failed();
    if g.trouble.first() {
        crate::prefs::log(&format!("drawing failed: {e}"));
    }
    if g.trouble.leaves_card() {
        drop_device(app);
    }
    unsafe {
        SetTimer(Some(app.hwnd), TIMER_DRAW, wait.as_millis() as u32, None);
    }
}

/// The graphics card of this window stays awake after a frame in it or in one it owns ([`Gfx::nudge`]).
/// One window does it for all, and a frame does not put its next time off: Quick Look may draw on
/// another card, and the one that is to stay awake fell asleep meanwhile.
pub fn keep_awake(window: HWND) {
    let runs = AWAKE.get().is_some_and(|w| unsafe { IsWindow(Some(HWND(w as _))) }.as_bool());
    if !runs && !window.is_invalid() && unsafe { SetTimer(Some(window), TIMER_AWAKE, crate::gfx::NUDGE, None) } != 0 {
        AWAKE.set(Some(window.0 as isize));
    }
}

/// DWM was late with the blurred desktop: a new device tries it again, unless the look is another one
/// by now or has it already.
fn glass_again(app: &mut App) {
    if wants_backdrop(app) && app.gfx.as_ref().is_some_and(|g| !g.see_through()) {
        drop_device(app);
        app.invalidate();
    }
}

fn paint_now(app: &mut App) {
    crate::panes::catch_up(app);
    crate::panes::each_shown(app, crate::scroll::step);
    let Some(mut g) = app.gfx.take() else { return };
    // Something else invalidated the window before the next try is due.
    if !g.on_window() && g.trouble.waiting() {
        app.gfx = Some(g);
        return;
    }
    if !g.has_device() {
        let (w, h) = (
            (app.w * app.scale).round() as u32,
            (app.h * app.scale).round() as u32,
        );
        crate::win::trace("paint_begin");
        let attached = g.attach(app.hwnd, w, h, wants_backdrop(app));
        crate::win::trace("gfx_attach");
        if let Err(e) = attached {
            app.gfx = Some(g);
            draw_failed(app, &e);
            return;
        }
    }
    app.see_through = g.see_through();
    let g = Rc::new(g);
    app.gfx_ref = Some(g.clone());
    // A panic while painting must not take the renderer with it (a blank window until the end).
    let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.frame(app.scale, |c| paint::paint(app, c))));
    crate::win::trace("frame");
    app.gfx_ref = None;
    let mut g = Rc::try_unwrap(g).ok();
    // The first picture of a new device goes on the window, with the frame of its look.
    let mica = app.mica;
    let painted = painted.map(|r| r.and_then(|()| g.as_mut().map_or(Ok(true), |g| g.show(app.hwnd, || setup_dwm(app)))));
    if let Some(wait) = g.as_mut().and_then(|g| g.again.take()) {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_GLASS, wait.as_millis() as u32, None);
        }
    }
    app.gfx = g;
    if app.mica != mica {
        app.invalidate();
    }
    match painted {
        Ok(Ok(false)) => return paint_now(app),
        Ok(Ok(true)) => {
            if let Some(g) = app.gfx.as_mut() {
                g.trouble.over();
                if g.nudge() {
                    keep_awake(app.hwnd);
                }
            }
            startup_probe();
        }
        Ok(Err(e)) => draw_failed(app, &e),
        Err(e) => {
            // Logged and left at that frame: painting again at once would only panic again.
            crate::prefs::log(&format!("panic in paint: {}", panic_text(&e)));
            drop_device(app);
        }
    }
    position_edits(app);
    crate::quicklook::follow(app);
}

// ---- window procedure ---------------------------------------------------------------------------------------

fn xy(l: LPARAM, scale: f32) -> (f32, f32) {
    let x = (l.0 & 0xFFFF) as i16 as f32;
    let y = ((l.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

pub fn mods() -> (bool, bool, bool) {
    unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_SHIFT.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0,
        )
    }
}

fn work_area(mon: HMONITOR) -> RECT {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(mon, &mut mi);
    }
    mi.rcWork
}

/// Pixels per DIP: the monitor's DPI times Windows' text size. The whole window grows with the
/// text, as web pages do, so rows, fields and sheets keep their proportions and nothing is cut
/// off; only so far that the smallest window still fits the monitor.
fn scale_on(mon: HMONITOR, dpi: u32) -> f32 {
    let (s, r, min) = (dpi as f32 / 96.0, work_area(mon), crate::layout::WIN_MIN);
    let fits = ((r.right - r.left) as f32 / (min.0 * s)).min((r.bottom - r.top) as f32 / (min.1 * s));
    s * crate::theme::text_factor().min(fits).max(1.0)
}

/// The scale of a window that has just appeared or been told about a new `dpi`.
pub fn scale_of(hwnd: HWND, dpi: Option<u32>) -> f32 {
    unsafe { scale_on(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), dpi.unwrap_or_else(|| GetDpiForWindow(hwnd))) }
}

/// Another text size was set in Windows: the window stays, what is in it grows or shrinks.
fn rescale(app: &mut App) {
    let s = scale_of(app.hwnd, None);
    if s == app.scale {
        return;
    }
    let k = app.scale / s;
    app.scale = s;
    app.w *= k;
    app.h *= k;
    app.top_inset *= k;
    app.caption_w *= k;
    app.pane.forget_bitmap();
    app.relayout();
    rebuild_edits(app);
    crate::quicklook::restyle(app);
    app.invalidate();
}

fn frame_thickness(hwnd: HWND) -> (i32, i32) {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (
            GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad,
            GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad,
        )
    }
}

/// Lays the window out for a client area of this many pixels.
unsafe fn fit(app: &mut App, w: u32, h: u32) {
    unsafe {
        app.top_inset = if app.maximized && app.full.is_none() { frame_thickness(app.hwnd).1 as f32 / app.scale } else { 0.0 };
        app.w = w as f32 / app.scale;
        app.h = h as f32 / app.scale;
        // Room for Windows' caption buttons, whose size depends on DPI and state.
        let mut b = RECT::default();
        if DwmGetWindowAttribute(app.hwnd, DWMWA_CAPTION_BUTTON_BOUNDS, (&mut b as *mut RECT).cast(), std::mem::size_of::<RECT>() as u32).is_ok()
            && b.right > b.left
        {
            app.caption_w = (b.right - b.left) as f32 / app.scale;
        }
        if app.full.is_some() {
            app.caption_w = 0.0;
        }
        if let Some(g) = app.gfx.as_mut() {
            g.resize(w, h);
        }
        if edit_of(app.hwnd, EditKind::Rename).is_some() {
            end_rename(app);
        }
        app.relayout();
        // In a narrower strip the current tab stays in sight.
        crate::tabs::reveal(app, app.cur);
        paint_now(app);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    crate::health::doing(msg);
    let r = {
        let _busy = Busy::new();
        crate::tooltip::message(hwnd, msg);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { wndproc_inner(hwnd, msg, wparam, lparam) }))
    };
    match r {
        Ok(r) => r,
        Err(e) => {
            crate::prefs::log(&format!("panic in wndproc (msg {msg:#x}): {}", panic_text(&e)));
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

pub fn panic_text(e: &Box<dyn std::any::Any + Send>) -> String {
    e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default()
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let app = cs.lpCreateParams as *mut App;
            (*app).hwnd = hwnd;
            (*app).scale = scale_of(hwnd, None);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
            WINDOWS.with(|w| w.borrow_mut().push(hwnd.0 as isize));
            let _ = EnableNonClientDpiScaling(hwnd);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            // Last message: the window's App goes with it.
            let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            WINDOWS.with(|w| w.borrow_mut().retain(|&h| h != hwnd.0 as isize));
            if !p.is_null() {
                drop(Box::from_raw(p));
            }
            quit_if_done();
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ptr = app_of(hwnd);
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let app = &mut *ptr;
        if app.guest {
            // Something in panes::with_pane let messages in: this one would act on the wrong pane.
            crate::prefs::log(&format!("message {msg:#x} while the other pane was served"));
            debug_assert!(false, "message {msg:#x} inside with_pane");
        }
        // The caption button under the mouse, for windows that draw them (paint.rs).
        if msg == WM_NCMOUSEMOVE {
            let h = match wparam.0 as u32 {
                HTMINBUTTON => Hit::Caption(Cap::Min),
                HTMAXBUTTON => Hit::Caption(Cap::Max),
                HTCLOSE => Hit::Caption(Cap::Close),
                _ => Hit::None,
            };
            if app.hover != h {
                app.hover = h;
                app.invalidate();
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
            }
        }
        if msg == WM_NCMOUSELEAVE && matches!(app.hover, Hit::Caption(_)) {
            app.hover = Hit::None;
            app.invalidate();
        }
        // The frame covers the whole window (Mica), so Windows draws the minimize, maximize and
        // close buttons over the toolbar; DWM hit-tests, highlights and clicks them (Snap Layouts too).
        let mut dwm = LRESULT(0);
        if DwmDefWindowProc(hwnd, msg, wparam, lparam, &mut dwm).as_bool() {
            return dwm;
        }
        if let Some(r) = crate::shell::menu_message(hwnd, msg, wparam, lparam) {
            return r;
        }
        match msg {
            // Screen readers: the window's own UI Automation tree (lParam is 32-bit).
            WM_GETOBJECT if lparam.0 as i32 == crate::uia::ROOT_OBJECT_ID => crate::uia::get_object(hwnd, wparam, lparam),
            WM_APP_UIA => {
                crate::uia::act(app, lparam);
                LRESULT(0)
            }
            crate::shellwin::WM_APP_SHELLWIN => {
                crate::shellwin::handle(app, wparam, lparam);
                LRESULT(0)
            }
            m if m == taskbar_created() => {
                // Explorer restarted: its window list is new.
                crate::shellwin::explorer_restarted(app);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_NCCALCSIZE if wparam.0 != 0 && app.full.is_some() => LRESULT(0),
            WM_NCHITTEST if app.full.is_some() => LRESULT(HTCLIENT as isize),
            WM_NCCALCSIZE if wparam.0 != 0 => {
                // Keep the side and bottom resize frames, drop the caption: the client area
                // starts at the window top, under Windows' caption buttons. Also when maximized:
                // with the top frame cut off DWM stops hit-testing its buttons, so the layout
                // moves the toolbar below the off-screen frame instead (App::top_inset).
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                DefWindowProcW(hwnd, msg, wparam, lparam);
                params.rgrc[0].top = top;
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let d = DefWindowProcW(hwnd, msg, wparam, lparam);
                if d.0 != HTCLIENT as isize {
                    return d;
                }
                let mut p = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut p);
                if !IsZoomed(hwnd).as_bool() && p.y < frame_thickness(hwnd).1 {
                    return LRESULT(HTTOP as isize);
                }
                let (x, y) = (p.x as f32 / app.scale, p.y as f32 / app.scale);
                match app.hit(x, y) {
                    Hit::Drag if !path_editing(app) => LRESULT(HTCAPTION as isize),
                    _ => LRESULT(HTCLIENT as isize),
                }
            }
            WM_NCMOUSELEAVE | WM_MOUSELEAVE => {
                if !matches!(app.drag, Drag::None) {
                    return LRESULT(0);
                }
                crate::panes::each_shown(app, |a| {
                    a.hover = Hit::None;
                    a.bars_left();
                });
                app.invalidate();
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                paint_now(app);
                let _ = EndPaint(hwnd, &ps);
                crate::uia::after_paint(app);
                if crate::scroll::wants_frame(app) {
                    app.invalidate();
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                let (w, h) = (
                    (lparam.0 & 0xFFFF) as u32,
                    ((lparam.0 >> 16) & 0xFFFF) as u32,
                );
                if wparam.0 == SIZE_MINIMIZED as usize {
                    app.pane.pause();
                    crate::quicklook::pause(hwnd);
                }
                if w > 0 && h > 0 {
                    app.maximized = wparam.0 == SIZE_MAXIMIZED as usize || app.full.is_some();
                    fit(app, w, h);
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                app.scale = scale_of(hwnd, Some((wparam.0 & 0xFFFF) as u32));
                // Pages are drawn anew in the new number of pixels.
                app.pane.forget_bitmap();
                // Full screen keeps to the monitor, not to its own size at the new scale.
                let asked = *(lparam.0 as *const RECT);
                let r = app.full.as_ref().and_then(|_| screen(MonitorFromRect(&asked, MONITOR_DEFAULTTONEAREST))).unwrap_or(asked);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                // As many pixels as before (another monitor, full screen) bring no WM_SIZE.
                let mut c = RECT::default();
                if GetClientRect(hwnd, &mut c).is_ok() && c.right > 0 && c.bottom > 0 {
                    fit(app, c.right as u32, c.bottom as u32);
                }
                rebuild_edits(app);
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                if let Some(r) = app.full.as_ref().and_then(|_| screen(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))) {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_GETMINMAXINFO => {
                let mi = &mut *(lparam.0 as *mut MINMAXINFO);
                mi.ptMinTrackSize = POINT {
                    x: (crate::layout::WIN_MIN.0 * app.scale) as i32,
                    y: (crate::layout::WIN_MIN.1 * app.scale) as i32,
                };
                LRESULT(0)
            }
            WM_ACTIVATE => {
                app.active = (wparam.0 & 0xFFFF) != WA_INACTIVE as usize;
                activated();
                crate::overlay::stale();
                if app.active {
                    rescale(app); // back from Windows' Settings
                    crate::tree::refresh(app);
                }
                app.invalidate();
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SETFOCUS => {
                let field = if path_editing(app) { EditKind::Path } else { EditKind::Search };
                if app.focus == Focus::Search || field == EditKind::Path {
                    if let Some((h, _)) = edit_of(app.hwnd, field) {
                        let _ = SetFocus(Some(h));
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                track_leave(hwnd, false);
                let (x, y) = xy(lparam, app.scale);
                if !crate::droptarget::right_move(app, x, y, wparam.0 & 2 != 0) {
                    app.mouse_move(x, y);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                app.eat_dblclk = false;
                let (x, y) = xy(lparam, app.scale);
                let (ctrl, shift, _) = mods();
                let named = renaming(app);
                // After a question about the name the button is long up: nothing to press or drag.
                if !crate::panes::press(app, x, y) || named && !renaming(app) && GetKeyState(VK_LBUTTON.0 as i32) >= 0 {
                    app.eat_dblclk = true;
                    return LRESULT(0);
                }
                // Same for a click on an item (it would select or drag whatever moved there).
                if renaming(app) && matches!(app.hit(x, y), Hit::Row(_) | Hit::Group(_) | Hit::GroupFold(_) | Hit::Empty | Hit::ColRow(..) | Hit::ColEmpty(_)) {
                    // A name that cannot be used keeps its field: the click only says so.
                    commit_rename(app, false);
                    // Nor does a double-click begun with it.
                    app.eat_dblclk = true;
                    return LRESULT(0);
                }
                app.down_on_row = matches!(app.hit(x, y), Hit::Row(_));
                SetCapture(hwnd);
                if !matches!(app.hit(x, y), Hit::Search | Hit::Suggest(_)) && !(path_editing(app) && app.hit(x, y) == Hit::PathBar)
                    && GetFocus() != Some(hwnd).unwrap_or_default()
                {
                    let _ = SetFocus(Some(hwnd));
                }
                app.mouse_down(x, y, ctrl, shift);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                if std::mem::take(&mut app.eat_dblclk) {
                    return LRESULT(0);
                }
                let (x, y) = xy(lparam, app.scale);
                let (ctrl, shift, _) = mods();
                let before = app.cur;
                if !crate::panes::press(app, x, y) {
                    return LRESULT(0);
                }
                app.down_on_row &= app.cur == before;
                SetCapture(hwnd);
                app.second_press(x, y, ctrl, shift);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // Capture lost with the button still down (a dialog came up, Alt+Tab): no
                // button-up will follow, so the press ends here. Our own release on button-up
                // comes with the button already up.
                // A drag out releases it on purpose (drag_out ends that state itself).
                if !matches!(app.drag, Drag::Out) && GetKeyState(VK_LBUTTON.0 as i32) < 0 && (!matches!(app.drag, Drag::None) || app.pressed != Hit::None) {
                    app.drag = Drag::None;
                    app.pressed = Hit::None;
                    app.pane.let_loose();
                    app.flush_deferred();
                    app.invalidate();
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                let (x, y) = xy(lparam, app.scale);
                let (ctrl, shift, _) = mods();
                app.mouse_up(x, y, ctrl, shift);
                LRESULT(0)
            }
            WM_MBUTTONDOWN => {
                let (x, y) = xy(lparam, app.scale);
                crate::panes::press(app, x, y);
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                // A live left press or drag owns the list (it would carry another item).
                if !matches!(app.drag, Drag::None) {
                    return LRESULT(0);
                }
                // Like the right button: closing a rename is all this click does. In the other
                // pane its press did that already, or the name cannot be used and stays.
                let (x, y) = xy(lparam, app.scale);
                if renaming(app) {
                    if !crate::panes::over(app, x, y) {
                        end_rename(app);
                    }
                    return LRESULT(0);
                }
                app.middle_click(x, y);
                LRESULT(0)
            }
            WM_XBUTTONUP => {
                let (x, y) = xy(lparam, app.scale);
                app.side_button(x, y, (wparam.0 >> 16) & 0xFFFF == XBUTTON1 as usize);
                LRESULT(1)
            }
            WM_RBUTTONDOWN => {
                let (x, y) = xy(lparam, app.scale);
                crate::panes::press(app, x, y);
                crate::droptarget::right_down(app, x, y);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                if !crate::droptarget::right_up() {
                    return LRESULT(0);
                }
                // A click that closes a rename does only that: the commit can move the rows
                // (a re-sort by the new name), so the menu would open on another item.
                let (x, y) = xy(lparam, app.scale);
                if renaming(app) {
                    if !crate::panes::over(app, x, y) {
                        end_rename(app);
                    }
                    return LRESULT(0);
                }
                let mut p = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ClientToScreen(hwnd, &mut p);
                app.right_click(x, y, p);
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let mut p = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut p);
                // The field would go away with its row, to the side even out of the list.
                if edit_of(app.hwnd, EditKind::Rename).is_some() {
                    end_rename(app);
                }
                if msg == WM_MOUSEWHEEL {
                    let (ctrl, shift, _) = mods();
                    let (x, y) = (p.x as f32 / app.scale, p.y as f32 / app.scale);
                    crate::panes::under(app, x, y, |app| {
                        if shift && !ctrl && !app.sheet_open() {
                            app.wheel_at(x, y, -delta, true);
                        } else {
                            app.wheel(x, y, delta, ctrl);
                        }
                    });
                } else if !app.sheet_open() {
                    let (x, y) = (p.x as f32 / app.scale, p.y as f32 / app.scale);
                    crate::panes::under(app, x, y, |app| app.wheel_at(x, y, delta, true));
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT
                    && (matches!(crate::panes::pointed(app).1, Hit::SideResize | Hit::PaneResize | Hit::HeaderEdge(_)) || matches!(app.drag, Drag::Sidebar { .. } | Drag::Panes { .. } | Drag::ColWidth { .. }))
                {
                    SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                    return LRESULT(1);
                }
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && matches!(app.hover, Hit::Preview(crate::preview::Part::Link(_))) {
                    SetCursor(LoadCursorW(None, IDC_HAND).ok());
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let (ctrl, shift, alt) = mods();
                if app.key(VIRTUAL_KEY(wparam.0 as u16), ctrl, shift, alt) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CHAR => {
                let (ctrl, _, alt) = mods();
                if !ctrl && !alt {
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        app.char_typed(ch);
                    }
                }
                LRESULT(0)
            }
            WM_SYSCHAR => {
                // No beeps for our own shortcuts (Alt+D, Alt+P); only Alt+Space is Windows'.
                if wparam.0 != 32 {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_COMMAND => {
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                let id = wparam.0 & 0xFFFF;
                if (id == EDIT_BATCH_A || id == EDIT_BATCH_B) && code == EN_CHANGE {
                    let kind = if id == EDIT_BATCH_A { EditKind::BatchA } else { EditKind::BatchB };
                    if let Some((h, _)) = edit_of(app.hwnd, kind) {
                        let t = edit_text(h);
                        if let Some(b) = app.batch.as_mut() {
                            if id == EDIT_BATCH_A { b.a = t } else { b.b = t }
                        }
                        app.invalidate();
                    }
                }
                if id == EDIT_SIDE && code == EN_CHANGE {
                    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Side) {
                        crate::resize::typed(app, edit_text(h));
                    }
                }
                if id == EDIT_PALETTE && code == EN_CHANGE {
                    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Palette) {
                        let t = edit_text(h);
                        crate::palette::filter(app, &t);
                    }
                }
                if id == EDIT_PATH && code == EN_CHANGE && !app.address.filling {
                    let t = field_text(app, crate::history::Kind::Address);
                    crate::suggest::typed(app, &t);
                }
                if id == EDIT_SEARCH && code == EN_CHANGE {
                    if let Some((h, _)) = edit_of(app.hwnd, EditKind::Search) {
                        let t = edit_text(h);
                        if t != app.search_text {
                            crate::suggest::close(app);
                            search_changed(app, t);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let child = HWND(lparam.0 as *mut c_void);
                let hdc = HDC(wparam.0 as *mut c_void);
                let found = EDITS.with(|e| {
                    e.borrow()
                        .iter()
                        .find(|x| x.hwnd == child)
                        .map(|x| (x.bg, x.fg, x.brush))
                });
                if let Some((bg, fg, brush)) = found {
                    SetTextColor(hdc, fg);
                    SetBkColor(hdc, bg);
                    return LRESULT(brush.0 as isize);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_TIMER => {
                match wparam.0 {
                    // While busy (press, drag, rename) the timer keeps ticking: the reload comes
                    // once the rows may move.
                    TIMER_FS if !app.busy() => list_changed(app),
                    TIMER_FS => {}
                    TIMER_NOTE => {
                        let _ = KillTimer(Some(hwnd), TIMER_NOTE);
                        app.pass_note();
                        app.invalidate();
                    }
                    TIMER_AWAKE => {
                        if !app.gfx.as_ref().is_some_and(|g| g.nudge()) {
                            let _ = KillTimer(Some(hwnd), TIMER_AWAKE);
                            AWAKE.set(None);
                        }
                    }
                    TIMER_DRAW => {
                        let _ = KillTimer(Some(hwnd), TIMER_DRAW);
                        if let Some(g) = app.gfx.as_mut() {
                            g.trouble.try_now();
                        }
                        app.invalidate();
                    }
                    TIMER_GLASS => {
                        let _ = KillTimer(Some(hwnd), TIMER_GLASS);
                        glass_again(app);
                    }
                    crate::shellwin::TIMER => crate::shellwin::replay(app),
                    TIMER_CLOSE => {
                        let _ = KillTimer(Some(hwnd), TIMER_CLOSE);
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    TIMER_PICK => crate::pick::tick(app),
                    crate::views::TIMER_PANE => {
                        let _ = KillTimer(Some(hwnd), crate::views::TIMER_PANE);
                        crate::panes::each_shown(app, crate::views::load_panes);
                        app.invalidate();
                    }
                    TIMER_WAIT => {
                        let _ = KillTimer(Some(hwnd), TIMER_WAIT);
                        arm_waiting(app);
                        app.invalidate();
                    }
                    crate::scroll::TIMER_BARS => {
                        let _ = KillTimer(Some(hwnd), crate::scroll::TIMER_BARS);
                        app.invalidate();
                    }
                    crate::scroll::TIMER_HOLD => app.hold_tick(),
                    crate::tooltip::TIMER_TIP => crate::tooltip::tick(app),
                    crate::viewstore::TIMER_VIEWS => crate::viewstore::flush(hwnd),
                    crate::droptarget::TIMER => crate::droptarget::tick(app),
                    crate::address::TIMER => crate::address::tick(app),
                    TIMER_SLOW => slow_tick(app),
                    crate::tabs::TIMER => crate::tabs::held(app),
                    _ => crate::shell::timer(app, wparam.0),
                }
                LRESULT(0)
            }
            WM_APP_FS => {
                watch_told(app, wparam.0, lparam.0 != 0);
                LRESULT(0)
            }
            WM_POWERBROADCAST if wparam.0 as u32 == PBT_APMRESUMEAUTOMATIC => {
                rearm(app);
                LRESULT(1)
            }
            WM_APP_SIZES => {
                crate::search::sizes_message(app, lparam);
                LRESULT(0)
            }
            WM_APP_SHELLLIST => {
                crate::shellns::message(app, lparam);
                LRESULT(0)
            }
            WM_APP_DIRLIST => {
                crate::app::dir_listed(app, lparam);
                LRESULT(0)
            }
            WM_SETTINGCHANGE
            | WM_THEMECHANGED
            | WM_SYSCOLORCHANGE
            | WM_DWMCOLORIZATIONCOLORCHANGED => {
                rescale(app);
                restyle(app);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // Alt+F4, the system and taskbar menus: closed from the message loop, never from
            // inside this call (DefWindowProc would send WM_CLOSE right here).
            WM_SYSCOMMAND if wparam.0 & 0xFFF0 == SC_CLOSE as usize => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_QUERYENDSESSION if crate::undo::holds_shutdown(hwnd, lparam) => LRESULT(0),
            WM_CLOSE => {
                if nested() {
                    // Quit from a script, "Ukončit Soubory" or fm --quit during a menu, drag or
                    // dialog: the App must outlive that loop. Tried again shortly.
                    SetTimer(Some(hwnd), TIMER_CLOSE, 200, None);
                    return LRESULT(0);
                }
                if crate::pick::closing(app) {
                    return LRESULT(0);
                }
                crate::quicklook::owner_closed(hwnd);
                app.pane.clear();
                crate::prefs::save(app);
                crate::tabs::window_closing(app);
                crate::session::closing(app);
                crate::progress::window_closing(hwnd);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                crate::shellwin::destroyed(hwnd);
                crate::uia::forget(hwnd);
                crate::droptarget::revoke(hwnd);
                stop_watch(hwnd);
                for k in [EditKind::Search, EditKind::Rename, EditKind::Path, EditKind::Palette, EditKind::BatchA, EditKind::BatchB, EditKind::Side] {
                    destroy_edit(hwnd, k);
                }
                crate::search::forget(hwnd);
                // fm stays resident: the window's device and bitmaps must not.
                drop_device(app);
                app.gfx = None;
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn track_leave(hwnd: HWND, nc: bool) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if nc {
            TME_LEAVE | TME_NONCLIENT
        } else {
            TME_LEAVE
        },
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

/// Note timer so the transient status text disappears on its own.
pub fn arm_note_timer(app: &App, ms: u32) {
    if !app.offscreen {
        unsafe {
            SetTimer(Some(app.hwnd), TIMER_NOTE, ms, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_is_the_name_or_the_whole_path() {
        let mut app = App::new(Loc::Folder(r"Q:\Práce\Smlouvy".into()));
        app.offscreen = true;
        assert_eq!(title(&app), "Smlouvy");
        app.prefs.path_title = true;
        assert_eq!(title(&app), r"Q:\Práce\Smlouvy");
        app.tab_mut().loc = Loc::Computer;
        assert_eq!(title(&app), "Tento počítač");
    }

    /// Windows' own mark for a compressed file comes through the listing to the colour.
    #[test]
    fn a_compressed_file_is_coloured_when_asked() {
        let d = std::env::temp_dir().join(format!("fm-ntfs-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "x".repeat(100_000)).unwrap();
        std::fs::write(d.join("b.txt"), "x").unwrap();
        assert!(crate::helper::quiet("compact").arg("/c").arg(d.join("a.txt")).output().unwrap().status.success());
        let mut app = App::new(Loc::Folder(d.clone()));
        app.offscreen = true;
        app.reload(None);
        let t = crate::theme::Theme::light(&crate::theme::AccentPalette::default());
        let blue = |app: &App| app.tab().entries.iter().map(|e| crate::paint::name_ink(app, &t, e) != t.ink).collect::<Vec<_>>();
        assert_eq!(blue(&app), [false, false]);
        app.prefs.ntfs_colors = true;
        assert_eq!(blue(&app), [true, false]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_new_window_stays_on_the_screen() {
        let r = |l, t, r, b| RECT { left: l, top: t, right: r, bottom: b };
        let work = r(0, 0, 1920, 1040);
        assert_eq!(cascade(r(100, 100, 1220, 820), work, 26), r(126, 126, 1246, 846));
        // At the edge the next one starts over at the top left, never outside.
        assert_eq!(cascade(r(790, 300, 1910, 1020), work, 26), r(0, 0, 1120, 720));
        // Larger than the monitor (its settings changed, or another monitor): it is cut to it.
        assert_eq!(cascade(r(-3000, 0, 1000, 2000), work, 26), r(0, 0, 1920, 1040));
        // A monitor left of the primary one.
        assert_eq!(cascade(r(-1900, 50, -900, 700), r(-1920, 0, 0, 1080), 26), r(-1874, 76, -874, 726));
    }

    /// A frame does not put the next order for the graphics card off, and when the window that gives it
    /// is gone, the next one that draws goes on.
    #[test]
    fn one_window_keeps_the_graphics_card_awake() {
        let [a, b] = [(); 2].map(|_| crate::gfx::tests::window());
        let runs = |h: HWND| unsafe { KillTimer(Some(h), TIMER_AWAKE) }.is_ok();
        keep_awake(HWND::default());
        keep_awake(a);
        keep_awake(b);
        assert_eq!((AWAKE.get(), runs(b)), (Some(a.0 as isize), false));
        assert!(runs(a));
        keep_awake(a);
        assert!(!runs(a), "started anew");
        unsafe { DestroyWindow(a) }.unwrap();
        keep_awake(b);
        assert_eq!((AWAKE.get(), runs(b)), (Some(b.0 as isize), true));
        let _ = unsafe { DestroyWindow(b) };
    }

    /// fm in the glass look with a real window that is not shown yet.
    fn glass_app() -> App {
        let hwnd = crate::gfx::tests::window();
        let mut app = App::new(Loc::Folder(std::path::PathBuf::from(r"Q:\seznam")));
        app.tab_mut().loading = false;
        app.hwnd = hwnd;
        (app.w, app.h) = (320.0, 240.0);
        app.prefs.style.look = crate::theme::Look::Glass;
        app.theme = crate::theme::Theme::of(app.prefs.style);
        app.relayout();
        app
    }

    fn end(mut app: App) {
        app.gfx = None;
        let _ = unsafe { DestroyWindow(app.hwnd) };
    }

    /// Windows gives no backdrop after all: the window must not wait for its loop to have a picture.
    #[test]
    fn without_a_backdrop_the_first_picture_is_there_at_once() {
        let mut app = glass_app();
        if !wants_backdrop(&app) {
            return end(app);
        }
        crate::gfx::tests::FAKE.set(Some("glass"));
        paint_now(&mut app);
        let g = app.gfx.as_ref().unwrap();
        let state = (g.has_device(), g.see_through(), g.trouble.waiting());
        let _ = unsafe { ShowWindow(app.hwnd, SW_SHOWNOACTIVATE) };
        // In the light and in the dark theme the empty window is one colour.
        let seen = |app: &App| dev::seen(app.hwnd);
        let t = std::time::Instant::now();
        while seen(&app).ends_with("colours 1") && t.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let what = seen(&app);
        end(app);
        assert_eq!(state, (true, false, false), "{what}");
        assert!(!what.ends_with("colours 1"), "{what}");
    }

    fn look(app: &mut App, l: crate::theme::Look) {
        app.prefs.style.look = l;
        restyle(app);
    }

    fn state(app: &App) -> (bool, bool, bool) {
        let g = app.gfx.as_ref().unwrap();
        (g.on_window(), g.see_through(), g.trouble.waiting())
    }

    /// Between two looks two pictures lie over each other for a moment: the upper one has no holes.
    #[test]
    fn a_picture_that_covers_another_is_opaque() {
        let mut app = glass_app();
        if !wants_backdrop(&app) {
            return end(app);
        }
        paint_now(&mut app);
        let alpha = |app: &App| app.gfx.as_ref().unwrap().alpha();
        // The first one of the plain look, and only the next one shows the Mica.
        look(&mut app, crate::theme::Look::Classic);
        paint_now(&mut app);
        let (first, mica) = (alpha(&app), app.mica);
        paint_now(&mut app);
        let next = alpha(&app);
        // The last one of the plain look, while the new device has not drawn.
        look(&mut app, crate::theme::Look::Glass);
        let last = alpha(&app);
        paint_now(&mut app);
        let glass = state(&app);
        end(app);
        assert_eq!((first, mica, next, last, glass), (255, true, 0, 255, (true, true, false)));
    }

    /// DWM does not take the picture over the blurred desktop in time: the window has an opaque one
    /// instead, whatever was there before, and the blurred desktop comes later.
    #[test]
    fn a_late_backdrop_is_not_waited_for() {
        let mut app = glass_app();
        if !wants_backdrop(&app) {
            return end(app);
        }
        crate::glass::ready(app.hwnd).unwrap();
        let mut was = Vec::new();
        // At first nothing is on the window, then a glass picture.
        for _ in 0..2 {
            crate::gfx::tests::FAKE.set(Some("late"));
            paint_now(&mut app);
            was.push((state(&app), unsafe { KillTimer(Some(app.hwnd), TIMER_GLASS).is_ok() }));
            glass_again(&mut app);
            paint_now(&mut app);
            was.push((state(&app), unsafe { KillTimer(Some(app.hwnd), TIMER_GLASS).is_ok() }));
            drop_device(&mut app);
        }
        end(app);
        assert_eq!(was, [((true, false, false), true), ((true, true, false), false)].repeat(2));
    }

    /// The graphics card is not through with the first picture of a new device: nothing is painted
    /// until the pause is over, or each move of the mouse would wait for the card again.
    #[test]
    fn an_unfinished_picture_is_tried_again_after_a_pause() {
        let mut app = glass_app();
        app.prefs.style.look = crate::theme::Look::Classic;
        restyle(&mut app);
        paint_now(&mut app);
        drop_device(&mut app);
        crate::gfx::tests::FAKE.set(Some("card"));
        paint_now(&mut app);
        let mut was = vec![state(&app)];
        paint_now(&mut app);
        was.push(state(&app));
        let due = unsafe { KillTimer(Some(app.hwnd), TIMER_DRAW).is_ok() };
        app.gfx.as_mut().unwrap().trouble.try_now();
        paint_now(&mut app);
        was.push(state(&app));
        end(app);
        assert_eq!((was, due), (vec![(false, false, true), (false, false, true), (true, false, false)], true));
    }

    /// An error that is no lost device and stays: at last the window is drawn without the card.
    #[test]
    fn a_card_that_fails_over_and_over_is_left() {
        let mut app = glass_app();
        app.prefs.style.look = crate::theme::Look::Classic;
        restyle(&mut app);
        let mut without = Vec::new();
        for _ in 0..3 {
            crate::gfx::tests::FAKE.set(Some("error"));
            paint_now(&mut app);
            let g = app.gfx.as_mut().unwrap();
            without.push(g.has_device().then(|| g.without_card()));
            g.trouble.try_now();
        }
        paint_now(&mut app);
        let end_state = (state(&app), app.gfx.as_ref().unwrap().without_card());
        end(app);
        assert_eq!(end_state, ((true, false, false), true), "{without:?}");
    }

    /// Windows says a change of its theme with several messages, and the next paint comes after them.
    #[test]
    fn the_frame_changes_with_the_picture_not_before_it() {
        let mut app = glass_app();
        if !wants_backdrop(&app) {
            return end(app);
        }
        paint_now(&mut app);
        let backdrop = |app: &App| unsafe {
            let mut b = DWMSBT_AUTO;
            DwmGetWindowAttribute(app.hwnd, DWMWA_SYSTEMBACKDROP_TYPE, (&mut b as *mut DWM_SYSTEMBACKDROP_TYPE).cast(), 4).unwrap();
            b
        };
        let mut was = vec![backdrop(&app)];
        app.prefs.style.look = crate::theme::Look::Classic;
        for _ in 0..3 {
            restyle(&mut app);
            was.push(backdrop(&app));
        }
        paint_now(&mut app);
        was.push(backdrop(&app));
        end(app);
        assert_eq!((&was[1..4], was[4]), (&[was[0]; 3][..], DWMSBT_MAINWINDOW));
    }
}
