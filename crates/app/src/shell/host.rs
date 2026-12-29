//! The shell's menus on a thread of their own. Every installed extension runs there: one that is
//! slow or hangs costs its own entries, never a window. The thread makes the IContextMenu, fills
//! a menu of its own with it, answers the submenus that fill when they open and runs the chosen
//! command; the UI thread only moves the finished items into its menu. A thread that stays busy
//! (a hung extension, a command's dialog) is left to its work and the next menu gets a new one.
use super::*;
use crate::shellns::ShellId;
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{System::LibraryLoader::GetModuleHandleW, UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT}};

/// What a shell menu is asked for.
#[derive(Clone)]
pub(crate) enum Src {
    /// Items by path.
    Paths(Vec<PathBuf>),
    /// Items of a shell place, all with one parent.
    Ids(Vec<ShellId>),
    /// A folder's background.
    Folder(PathBuf),
    FolderId(ShellId),
    /// The New submenu for a folder.
    New(PathBuf),
}

impl From<crate::shellns::Sel> for Src {
    fn from(s: crate::shellns::Sel) -> Src {
        match s {
            crate::shellns::Sel::Paths(p) => Src::Paths(p),
            crate::shellns::Sel::Ids(i) => Src::Ids(i),
        }
    }
}

pub(crate) struct Part {
    pub src: Src,
    pub first: u32,
    pub last: u32,
    pub flags: u32,
}

/// One part's finished items: a menu for the UI thread to take apart, and the canonical verbs.
pub(crate) struct Filled {
    menu: isize,
    pub verbs: Vec<(u32, String)>,
}

type Job = Box<dyn FnOnce() + Send>;

struct Host {
    hwnd: isize,
    jobs: Mutex<std::collections::VecDeque<Job>>,
    /// Since when the job under way runs.
    busy: Mutex<Option<Instant>>,
    /// It runs a command, which may show a dialog for as long as the user likes.
    invoking: AtomicBool,
}

static HOST: Mutex<Option<Arc<Host>>> = Mutex::new(None);
/// A job that builds a menu for longer than this holds up the next menu no more.
const STUCK: Duration = Duration::from_millis(700);
const WM_RUN: u32 = WM_APP + 1;
/// lparam: an `Arc<Fwd>`.
const WM_MENU: u32 = WM_APP + 2;
const TIMER_LEAVE: usize = 1;

thread_local! {
    static ME: RefCell<Option<Arc<Host>>> = const { RefCell::new(None) };
    /// Menus alive on this thread: session -> its context menus with their first and last id.
    static LIVE: RefCell<HashMap<u32, Vec<(IContextMenu, u32, u32)>>> = RefCell::default();
}

fn start() -> Option<Arc<Host>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("shell menus".into())
        .spawn(move || unsafe {
            let _ = OleInitialize(None);
            crate::guard::expendable();
            static CLASS: Once = Once::new();
            let class = w!("fm.ShellMenus");
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CLASS.call_once(|| {
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(host_proc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() });
            });
            let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst.into()), None) else { return };
            let me = Arc::new(Host { hwnd: hwnd.0 as isize, jobs: Default::default(), busy: Mutex::new(None), invoking: AtomicBool::new(false) });
            ME.with(|m| *m.borrow_mut() = Some(me.clone()));
            if tx.send(me).is_err() {
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // Not CoUninitialize: an extension's own thread may still use the apartment.
        })
        .ok()?;
    rx.recv().ok()
}

/// The host in use, or a new one when that one is held up.
fn current() -> Option<Arc<Host>> {
    let mut h = HOST.lock().unwrap_or_else(|e| e.into_inner());
    let stuck = |h: &Host| h.busy.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| h.invoking.load(Ordering::SeqCst) || t.elapsed() > STUCK);
    if h.as_ref().is_none_or(|h| stuck(h)) {
        *h = start();
    }
    h.clone()
}

impl Host {
    fn post(&self, job: Job) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).push_back(job);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut c_void)), WM_RUN, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_RUN => {
                let Some(me) = ME.with(|m| m.borrow().clone()) else { return LRESULT(0) };
                let Some(job) = me.jobs.lock().unwrap_or_else(|e| e.into_inner()).pop_front() else { return LRESULT(0) };
                *me.busy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
                    crate::prefs::log(&format!("panic in a shell menu: {}", crate::win::panic_text(&e)));
                }
                me.invoking.store(false, Ordering::SeqCst);
                *me.busy.lock().unwrap_or_else(|e| e.into_inner()) = None;
                crate::guard::pin_modules();
                // Replaced while it was busy: it goes once nothing of its menus is left on screen.
                if !HOST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|h| Arc::ptr_eq(h, &me)) {
                    SetTimer(Some(hwnd), TIMER_LEAVE, 5000, None);
                }
                LRESULT(0)
            }
            WM_TIMER if w.0 == TIMER_LEAVE => {
                unsafe extern "system" fn shown(h: HWND, l: LPARAM) -> BOOL {
                    unsafe {
                        if IsWindowVisible(h).as_bool() {
                            *(l.0 as *mut bool) = true;
                        }
                    }
                    true.into()
                }
                let mut any = LIVE.with(|v| !v.borrow().is_empty());
                let _ = EnumThreadWindows(windows::Win32::System::Threading::GetCurrentThreadId(), Some(shown), LPARAM(&mut any as *mut bool as isize));
                if !any {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_MENU => {
                let f = Arc::from_raw(l.0 as *const Fwd);
                f.handle();
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

/// A menu message for the extensions. Shared, not lent: the UI thread stops waiting after a while.
struct Fwd {
    session: u32,
    msg: u32,
    wparam: usize,
    data: Mutex<FwdData>,
    /// The answer to WM_MENUCHAR.
    result: std::sync::atomic::AtomicIsize,
}

enum FwdData {
    Plain(isize),
    Measure(MEASUREITEMSTRUCT),
    Draw(DRAWITEMSTRUCT),
}
unsafe impl Send for FwdData {}

impl Fwd {
    unsafe fn handle(&self) {
        let cms: Vec<_> = LIVE.with(|v| v.borrow().get(&self.session).cloned()).unwrap_or_default();
        let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let (id, l) = match &mut *d {
            FwdData::Plain(l) => (None, *l),
            FwdData::Measure(m) => (Some(m.itemID), m as *mut _ as isize),
            FwdData::Draw(m) => (Some(m.itemID), m as *mut _ as isize),
        };
        for (cm, first, last) in cms {
            if id.is_some_and(|i| i < first || i > last) {
                continue;
            }
            unsafe {
                if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                    let mut out = LRESULT(0);
                    let _ = cm3.HandleMenuMsg2(self.msg, WPARAM(self.wparam), LPARAM(l), Some(&mut out));
                    if out.0 != 0 {
                        self.result.store(out.0, Ordering::SeqCst);
                    }
                } else if let Ok(cm2) = cm.cast::<IContextMenu2>() {
                    let _ = cm2.HandleMenuMsg(self.msg, WPARAM(self.wparam), LPARAM(l));
                }
            }
        }
    }
}

/// A shell menu being built or shown. The UI thread's end; dropping it lets the shell's objects go.
pub(crate) struct Menu {
    host: Arc<Host>,
    id: u32,
    slot: Arc<(Mutex<Option<Vec<Filled>>>, Condvar)>,
    /// The menu its items went into: some extensions (the shell's own New) look a command up in
    /// it, so it lives until the command has run.
    pub shown: isize,
    /// A command runs: the session ends after it.
    invoked: std::cell::Cell<bool>,
}

/// Starts building. `late` is sent once the items are there (they may have been taken before).
pub(crate) fn build(parts: Vec<Part>, late: crate::bg::Reply<()>) -> Option<Menu> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let host = current()?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let slot: Arc<(Mutex<Option<Vec<Filled>>>, Condvar)> = Default::default();
    host.post({
        let slot = slot.clone();
        Box::new(move || {
            #[cfg(debug_assertions)]
            fake_slow("FM_FAKE_SLOW_MENU");
            let mut live = Vec::new();
            let filled = parts.iter().map(|p| fill(p, &mut live)).collect();
            LIVE.with(|v| v.borrow_mut().insert(id, live));
            *slot.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(filled);
            slot.1.notify_all();
            late.send(());
        })
    });
    Some(Menu { host, id, slot, shown: 0, invoked: false.into() })
}

/// Debug builds: an extension that takes `name` milliseconds.
#[cfg(debug_assertions)]
fn fake_slow(name: &str) {
    if let Some(ms) = std::env::var(name).ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fake_crash("FM_FAKE_CRASH_MENU");
}

/// Debug builds: an extension that crashes: a jump into the header of the library `name` says.
#[cfg(debug_assertions)]
pub(super) fn fake_crash(name: &str) {
    if let Some(dll) = std::env::var_os(name) {
        unsafe {
            let m = windows::Win32::System::LibraryLoader::LoadLibraryW(PCWSTR(wide(&dll.to_string_lossy()).as_ptr())).unwrap();
            std::mem::transmute::<*mut c_void, extern "system" fn()>(m.0)();
        }
    }
}

fn context_menu(src: &Src) -> Option<IContextMenu> {
    let hwnd = ME.with(|m| m.borrow().as_ref().map_or(0, |h| h.hwnd));
    let hwnd = HWND(hwnd as *mut c_void);
    match src {
        // Items that vanished since the list was read do not cost the others their menu.
        Src::Paths(p) => item_cm(hwnd, p),
        Src::Ids(ids) => crate::shellns::ui_object(hwnd, ids),
        Src::Folder(d) => background_cm(hwnd, d),
        Src::FolderId(id) => crate::shellns::background(hwnd, id),
        Src::New(d) => new_menu(d),
    }
}

fn fill(p: &Part, live: &mut Vec<(IContextMenu, u32, u32)>) -> Filled {
    let none = Filled { menu: 0, verbs: Vec::new() };
    let Some(cm) = context_menu(&p.src) else { return none };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return none };
        if cm.QueryContextMenu(m, 0, p.first, p.last, p.flags).is_err() {
            let _ = DestroyMenu(m);
            return none;
        }
        let mut verbs = Vec::new();
        for k in 0..GetMenuItemCount(Some(m)).max(0) {
            // GetMenuItemID gives u32::MAX for a submenu; a menu with one may still have a verb.
            let mut info = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_ID | MIIM_FTYPE, ..Default::default() };
            if GetMenuItemInfoW(m, k as u32, true, &mut info).is_ok() && info.fType.0 & MFT_SEPARATOR.0 == 0 && (p.first..=p.last).contains(&info.wID) {
                let v = verb_of(&cm, info.wID - p.first);
                if !v.is_empty() {
                    verbs.push((info.wID, v));
                }
            }
        }
        live.push((cm, p.first, p.last));
        Filled { menu: m.0 as isize, verbs }
    }
}

impl Menu {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The finished parts, waiting up to `ms` for them. Sent messages are served meanwhile: an
    /// extension may ask something of the window.
    pub fn take(&self, ms: u64) -> Option<Vec<Filled>> {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            let g = self.slot.0.lock().unwrap_or_else(|e| e.into_inner());
            let left = end.saturating_duration_since(Instant::now());
            let (mut g, _) = self.slot.1.wait_timeout_while(g, left.min(Duration::from_millis(15)), |s| s.is_none()).unwrap_or_else(|e| e.into_inner());
            if g.is_some() || left.is_zero() {
                return g.take();
            }
            drop(g);
            unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE | PEEK_MESSAGE_REMOVE_TYPE(QS_SENDMESSAGE.0 << 16));
            }
        }
    }

    /// Hands a menu message to the extensions and waits a moment for them.
    /// None: they do not answer.
    pub fn message(&self, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        unsafe {
            let data = match msg {
                WM_MEASUREITEM => FwdData::Measure(*(l.0 as *const MEASUREITEMSTRUCT)),
                WM_DRAWITEM => FwdData::Draw(*(l.0 as *const DRAWITEMSTRUCT)),
                _ => FwdData::Plain(l.0),
            };
            let f = Arc::new(Fwd { session: self.id, msg, wparam: w.0, data: Mutex::new(data), result: Default::default() });
            let mut out = 0usize;
            let r = SendMessageTimeoutW(
                HWND(self.host.hwnd as *mut c_void),
                WM_MENU,
                WPARAM(0),
                LPARAM(Arc::into_raw(f.clone()) as isize),
                SMTO_NORMAL | SMTO_ABORTIFHUNG,
                2000,
                Some(&mut out),
            );
            if r.0 == 0 {
                return None;
            }
            if let FwdData::Measure(m) = &*f.data.lock().unwrap_or_else(|e| e.into_inner()) {
                *(l.0 as *mut MEASUREITEMSTRUCT) = *m;
            }
            Some(LRESULT(f.result.load(Ordering::SeqCst)))
        }
    }

    /// Runs command `id` on the menu's thread, then `after` there. `owner` gets its dialogs.
    pub fn invoke(&self, id: u32, owner: HWND, dir: Option<PathBuf>, pt: Option<POINT>, after: impl FnOnce() + Send + 'static) {
        self.invoke_between(id, owner, dir, pt, || {}, after);
    }

    /// The same with something to do on that thread first.
    pub fn invoke_between(&self, id: u32, owner: HWND, dir: Option<PathBuf>, pt: Option<POINT>, before: impl FnOnce() + Send + 'static, after: impl FnOnce() + Send + 'static) {
        self.invoked.set(true);
        let (session, owner, host, shown) = (self.id, owner.0 as isize, self.host.clone(), self.shown);
        // Ctrl and Shift as they are now, not when the thread gets to it.
        let keys = unsafe { (GetKeyState(0x11) < 0, GetKeyState(0x10) < 0) };
        let op = crate::win::OpGuard::new();
        // What the command starts may come to the front.
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        self.host.post(Box::new(move || {
            let _op = crate::guard::Run::new(op);
            host.invoking.store(true, Ordering::SeqCst);
            #[cfg(debug_assertions)]
            fake_crash("FM_FAKE_CRASH_COMMAND");
            before();
            let cm = LIVE.with(|v| v.borrow_mut().remove(&session)).unwrap_or_default();
            if let Some((cm, first, _)) = cm.iter().find(|c| id >= c.1 && id <= c.2) {
                invoke_with(cm, HWND(owner as *mut c_void), id - first, dir.as_deref(), pt, keys);
            }
            drop(cm);
            destroy(shown);
            after();
        }));
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        if !self.invoked.get() {
            destroy(self.shown);
        }
        // After a menu still being built, whose items nobody shows any more. (A command that runs
        // took the shell's objects itself.)
        let (id, slot) = (self.id, self.slot.clone());
        self.host.post(Box::new(move || {
            let gone = LIVE.with(|v| v.borrow_mut().remove(&id));
            drop(gone);
            for f in slot.0.lock().unwrap_or_else(|e| e.into_inner()).take().into_iter().flatten() {
                destroy(f.menu);
            }
        }));
    }
}

fn destroy(menu: isize) {
    if menu != 0 {
        unsafe {
            let _ = DestroyMenu(HMENU(menu as *mut c_void));
        }
    }
}

/// Runs `f` on the menu thread: verbs asked for by a key or a button, without a menu.
pub(crate) fn run(f: impl FnOnce(HWND) + Send + 'static) {
    let Some(host) = current() else { return };
    let op = crate::win::OpGuard::new();
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    host.clone().post(Box::new(move || {
        let _op = crate::guard::Run::new(op);
        host.invoking.store(true, Ordering::SeqCst);
        f(HWND(host.hwnd as *mut c_void));
    }));
}

/// The same for work in the background, on a host of its own: should it hang in an extension, no menu
/// and no command of the user's waits behind it, nor does the end of fm.
pub(crate) fn behind(f: impl FnOnce() + Send + 'static) {
    if let Some(host) = start() {
        host.post(Box::new(|| {
            #[cfg(debug_assertions)]
            fake_crash("FM_FAKE_CRASH_COMMAND");
            f()
        }));
    }
}

impl Filled {
    pub fn verb(&self, id: u32) -> &str {
        self.verbs.iter().find(|v| v.0 == id).map_or("", |v| &v.1)
    }

    /// Moves the items `keep` lets through into `m` at `pos`; how many came. Submenus keep their
    /// handles, by which the extension that fills them knows them.
    pub fn move_into(&mut self, m: HMENU, mut pos: u32, keep: impl Fn(&str, &str, bool) -> bool) -> u32 {
        let from = HMENU(std::mem::take(&mut self.menu) as *mut c_void);
        let start = pos;
        if from.is_invalid() {
            return 0;
        }
        unsafe {
            while GetMenuItemCount(Some(from)) > 0 {
                let mut buf = [0u16; 512];
                let mut info = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_STATE | MIIM_FTYPE | MIIM_BITMAP | MIIM_DATA | MIIM_CHECKMARKS,
                    dwTypeData: PWSTR(buf.as_mut_ptr()),
                    cch: buf.len() as u32,
                    ..Default::default()
                };
                if GetMenuItemInfoW(from, 0, true, &mut info).is_err() {
                    let _ = DeleteMenu(from, 0, MF_BYPOSITION);
                    continue;
                }
                let sep = info.fType.0 & MFT_SEPARATOR.0 != 0;
                let text = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]).replace('&', "");
                let keep = sep || keep(self.verb(info.wID), text.split('\t').next().unwrap_or(""), !info.hSubMenu.is_invalid());
                if keep {
                    // The shell's bold default is fm's own "Otevřít".
                    info.fState = MENU_ITEM_STATE(info.fState.0 & !MFS_DEFAULT.0);
                    if InsertMenuItemW(m, pos, true, &info).is_ok() {
                        pos += 1;
                    }
                    // Without its submenu, which now belongs to `m`.
                    let _ = RemoveMenu(from, 0, MF_BYPOSITION);
                } else {
                    let _ = DeleteMenu(from, 0, MF_BYPOSITION);
                }
            }
            let _ = DestroyMenu(from);
        }
        pos - start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vanished_item_does_not_cost_the_menu() {
        let d = std::env::temp_dir().join(format!("fm-menu-{}", std::process::id()));
        std::fs::create_dir_all(d.join("jinde")).unwrap();
        std::fs::write(d.join(r"jinde\b.txt"), "x").unwrap();
        std::fs::write(d.join("a.txt"), "x").unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = OleInitialize(None);
                assert!(context_menu(&Src::Paths(vec![d.join("a.txt"), d.join("pryč.txt")])).is_some());
                assert!(context_menu(&Src::Paths(vec![d.join("pryč.txt")])).is_none());
                // Items found in several folders have a menu too, with verbs fm knows them by.
                let f = fill(&Part { src: Src::Paths(vec![d.join("a.txt"), d.join(r"jinde\b.txt")]), first: SHELL_FIRST, last: SHELL_LAST, flags: CMF_NORMAL }, &mut Vec::new());
                assert!(f.menu != 0 && f.verbs.iter().any(|v| v.1.eq_ignore_ascii_case("delete")), "{:?}", f.verbs);
                destroy(f.menu);
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
