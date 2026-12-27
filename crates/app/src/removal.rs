//! Safe removal of a drive. Windows refuses to eject a drive while anybody has a handle open on
//! it, and fm keeps some: the watch on each folder it shows, an open Quick Look, the index. As
//! Explorer does, fm registers a handle on every drive that can be ejected
//! (RegisterDeviceNotification), so Windows asks before it takes the drive, and then lets go of
//! everything. A USB stick is not asked about but locked, which the file system announces as a
//! custom event (GUID_IO_VOLUME_LOCK); without an answer to that the handle registered here would
//! be the one that blocks the eject.
//!
//! "Vysunout" leaves the drive first, asks Windows off the UI thread and says how it went.
use crate::app::App;
use crate::win::{WM_APP_DRIVES, hub};
use crate::{fsys, links};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::Storage::Vhd::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, PCWSTR, PWSTR};

/// Posted to the hub: wparam REGISTERED (Box<Reg>), EJECT (Box<(root, window)>) or
/// EJECTED (Box<Ejected>).
pub const WM_APP_REMOVAL: u32 = WM_APP + 47;
const REGISTERED: usize = 0;
const EJECT: usize = 1;
const EJECTED: usize = 2;
/// Hub timer: a drive let go of is still here (AWAY_FOR).
pub const TIMER_AWAY: usize = 0xB3;
/// A drive let go of that neither left nor was given back is watched again after this.
const AWAY_FOR: Duration = Duration::from_secs(30);

/// The handle that makes Windows ask about a drive, as numbers (it is opened on a worker).
struct Reg {
    root: String,
    /// 0 once closed; the registration stays, or the outcome would not be told.
    handle: isize,
    notify: isize,
}

impl Drop for Reg {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterDeviceNotification(HDEVNOTIFY(self.notify as *mut c_void));
        }
        close(self.handle);
    }
}

struct Ejected {
    root: String,
    label: String,
    hwnd: isize,
    result: Result<(), Refusal>,
}

#[derive(Debug, PartialEq)]
enum Refusal {
    /// In use, by this program or service if Windows named one.
    InUse(Option<String>),
    NoRights,
    Failed,
}

thread_local! {
    static REGS: RefCell<Vec<Reg>> = const { RefCell::new(Vec::new()) };
    /// Drives whose handle is being opened.
    static OPENING: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Drives let go of, since when: nothing here opens them again meanwhile.
    static AWAY: RefCell<Vec<(String, Instant)>> = const { RefCell::new(Vec::new()) };
    /// Drives the index let go of; it takes them back when they are here and not away.
    static INDEX: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn close(handle: isize) {
    if handle != 0 {
        unsafe {
            let _ = CloseHandle(HANDLE(handle as *mut c_void));
        }
    }
}

fn post<T>(what: usize, v: T) {
    let p = Box::into_raw(Box::new(v));
    let hub = HWND(crate::win::HUB_ANY.load(std::sync::atomic::Ordering::SeqCst) as *mut c_void);
    unsafe {
        if PostMessageW(Some(hub), WM_APP_REMOVAL, WPARAM(what), LPARAM(p as isize)).is_err() {
            drop(Box::from_raw(p));
        }
    }
}

/// The folder's drive, its own or the one a link leads to, was let go of just now: no watch on it.
pub fn away(dir: &Path) -> bool {
    AWAY.with(|a| a.borrow().iter().any(|x| links::on(dir, &x.0)))
}

/// Drives that can be ejected are registered, those that left are forgotten. At the start and
/// after every drive event.
pub fn sync() {
    if hub().is_invalid() {
        return;
    }
    let here = |root: &String| !fsys::gone(Path::new(root));
    AWAY.with(|a| a.borrow_mut().retain(|x| here(&x.0)));
    // Closing a handle on a dead drive can wait for it.
    let left: Vec<Reg> = REGS.with(|r| r.borrow_mut().extract_if(.., |r| !here(&r.root)).collect());
    std::thread::spawn(move || drop(left));
    INDEX.with(|i| {
        i.borrow_mut().retain(|root| {
            let back = here(root) && !away(Path::new(root));
            if back && let (Some(svc), Some(c)) = (crate::search::service(), root.chars().next()) {
                std::thread::spawn(move || svc.resume(c));
            }
            !back
        });
    });
    for v in fsys::volumes().into_iter().filter(|v| v.eject && v.total > 0 && !fsys::hung(&v.root)) {
        let Some(root) = fsys::root_key(&v.root) else { continue };
        if away(&v.root) || REGS.with(|r| r.borrow().iter().any(|r| r.root == root)) || OPENING.with(|o| o.borrow().contains(&root)) {
            continue;
        }
        OPENING.with(|o| o.borrow_mut().push(root.clone()));
        let hub = hub().0 as isize;
        std::thread::spawn(move || {
            let (handle, notify) = register(&root, HWND(hub as *mut c_void)).unwrap_or_default();
            post(REGISTERED, Reg { root, handle, notify });
        });
    }
}

fn register(root: &str, hub: HWND) -> Option<(isize, isize)> {
    let w = fsys::wide(root);
    unsafe {
        let h = CreateFileW(PCWSTR(w.as_ptr()), FILE_READ_ATTRIBUTES.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None).ok()?;
        let filter = DEV_BROADCAST_HANDLE { dbch_size: size_of::<DEV_BROADCAST_HANDLE>() as u32, dbch_devicetype: DBT_DEVTYP_HANDLE.0, dbch_handle: h, ..Default::default() };
        match RegisterDeviceNotificationW(HANDLE(hub.0), (&raw const filter).cast(), DEVICE_NOTIFY_WINDOW_HANDLE) {
            Ok(n) => Some((h.0 as isize, n.0 as isize)),
            Err(e) => {
                crate::prefs::log(&format!("removal: {root} is not registered: {e}"));
                close(h.0 as isize);
                None
            }
        }
    }
}

/// What a WM_DEVICECHANGE about a registered drive asks for.
#[derive(Debug, PartialEq)]
enum Word {
    LetGo,
    /// It stays after all.
    Stays,
    Left,
}

fn word(event: u32, custom: GUID) -> Option<Word> {
    match event {
        DBT_DEVICEQUERYREMOVE => Some(Word::LetGo),
        DBT_DEVICEQUERYREMOVEFAILED => Some(Word::Stays),
        DBT_DEVICEREMOVECOMPLETE => Some(Word::Left),
        DBT_CUSTOMEVENT => match custom {
            GUID_IO_VOLUME_LOCK | GUID_IO_VOLUME_DISMOUNT => Some(Word::LetGo),
            GUID_IO_VOLUME_LOCK_FAILED | GUID_IO_VOLUME_DISMOUNT_FAILED | GUID_IO_VOLUME_UNLOCK | GUID_IO_VOLUME_MOUNT => Some(Word::Stays),
            _ => None,
        },
        _ => None,
    }
}

/// WM_DEVICECHANGE in the hub. 1 = agreed.
pub fn device_change(w: WPARAM, l: LPARAM) -> LRESULT {
    if l.0 == 0 || unsafe { (*(l.0 as *const DEV_BROADCAST_HDR)).dbch_devicetype } != DBT_DEVTYP_HANDLE {
        return LRESULT(1);
    }
    let d = unsafe { &*(l.0 as *const DEV_BROADCAST_HANDLE) };
    // Only custom events carry (and are long enough for) the GUID.
    let custom = if w.0 as u32 == DBT_CUSTOMEVENT { d.dbch_eventguid } else { GUID::zeroed() };
    let root = REGS.with(|r| r.borrow().iter().find(|r| r.notify == d.dbch_hdevnotify.0 as isize).map(|r| r.root.clone()));
    if let (Some(root), Some(word)) = (root, word(w.0 as u32, custom)) {
        match word {
            Word::LetGo => {
                // Windows waits for the answer, though not for ever.
                let (tx, rx) = std::sync::mpsc::channel::<()>();
                let work = let_go(&root);
                std::thread::spawn(move || {
                    work();
                    drop(tx);
                });
                let _ = rx.recv_timeout(Duration::from_secs(3));
            }
            Word::Stays => take_back(&root),
            Word::Left => {
                let left: Vec<Reg> = REGS.with(|r| r.borrow_mut().extract_if(.., |r| r.root == root).collect());
                std::thread::spawn(move || drop(left));
                unsafe {
                    let _ = PostMessageW(Some(hub()), WM_APP_DRIVES, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
    LRESULT(1)
}

/// Stops everything of fm's that holds the drive open. What may take a moment is handed back, to
/// be run off the UI thread; then every handle is closed.
fn let_go(root: &str) -> impl FnOnce() + Send + 'static {
    AWAY.with(|a| {
        let mut a = a.borrow_mut();
        a.retain(|x| x.0 != root);
        a.push((root.to_string(), Instant::now()));
    });
    unsafe {
        SetTimer(Some(hub()), TIMER_AWAY, AWAY_FOR.as_millis() as u32 + 100, None);
    }
    crate::quicklook::close_on(root);
    crate::win::for_each_app(|a| a.pane.leave(root));
    crate::search::stop_walks_on(root);
    if std::env::current_dir().is_ok_and(|d| links::on(&d, root))
        && let Some(sys) = std::env::var_os("SystemRoot")
    {
        let _ = std::env::set_current_dir(sys);
    }
    let handle = REGS.with(|r| r.borrow_mut().iter_mut().find(|r| r.root == root).map_or(0, |r| std::mem::take(&mut r.handle)));
    let watches = crate::win::stop_on(root);
    let index = crate::search::service();
    if index.is_some() {
        INDEX.with(|i| {
            let mut i = i.borrow_mut();
            if !i.iter().any(|x| x == root) {
                i.push(root.to_string());
            }
        });
    }
    let letter = root.chars().next().unwrap_or(' ');
    let root = root.to_string();
    move || {
        close(handle);
        crate::preview::released(&root, Duration::from_secs(2));
        for t in watches {
            let _ = t.join();
        }
        if let Some(svc) = index {
            svc.release(letter, Duration::from_secs(3));
        }
    }
}

/// The drive stays: watched and registered again, and what it shows is listed anew.
fn take_back(root: &str) {
    AWAY.with(|a| a.borrow_mut().retain(|x| x.0 != root));
    let old: Vec<Reg> = REGS.with(|r| r.borrow_mut().extract_if(.., |r| r.root == root).collect());
    std::thread::spawn(move || drop(old));
    crate::win::for_each_app(|a| {
        crate::panes::each_shown(a, |a| {
            if a.tab().loc.dir_shown().is_some_and(|d| links::on(d, root)) {
                if a.busy() {
                    a.tab_mut().stale = true;
                    crate::win::watch_current(a);
                } else {
                    a.reload(None);
                    crate::views::refresh_columns(a);
                }
            }
        });
    });
    sync();
}

/// TIMER_AWAY: what was let go of and is still here is taken back.
pub fn tick() {
    unsafe {
        let _ = KillTimer(Some(hub()), TIMER_AWAY);
    }
    let late: Vec<String> = AWAY.with(|a| a.borrow().iter().filter(|x| x.1.elapsed() >= AWAY_FOR).map(|x| x.0.clone()).collect());
    late.iter().for_each(|root| take_back(root));
    if AWAY.with(|a| !a.borrow().is_empty()) {
        unsafe {
            SetTimer(Some(hub()), TIMER_AWAY, AWAY_FOR.as_millis() as u32, None);
        }
    }
}

// ---- "Vysunout" ------------------------------------------------------------------------------------

/// Ejects the drive: every tab leaves it, then Windows is asked. Done by the hub, because every
/// window takes part and the caller holds this one.
pub fn eject(app: &mut App, root: &Path) {
    if let Some(why) = crate::progress::uses(root) {
        return app.fail(&why);
    }
    app.note(&format!("Vysouvá se {}…", fsys::display_name(root)));
    post(EJECT, (root.to_path_buf(), app.hwnd.0 as isize));
}

/// WM_APP_REMOVAL.
pub fn message(w: WPARAM, l: LPARAM) {
    match w.0 {
        REGISTERED => {
            let r = *unsafe { Box::from_raw(l.0 as *mut Reg) };
            OPENING.with(|o| o.borrow_mut().retain(|x| *x != r.root));
            // Let go of meanwhile, or it did not open: nothing is kept.
            if r.handle != 0 && !away(Path::new(&r.root)) {
                REGS.with(|v| v.borrow_mut().push(r));
            } else {
                std::thread::spawn(move || drop(r));
            }
        }
        EJECT => {
            let (path, hwnd) = *unsafe { Box::from_raw(l.0 as *mut (PathBuf, isize)) };
            let Some(root) = fsys::root_key(&path) else { return };
            // Asked twice.
            if away(&path) {
                return;
            }
            let label = fsys::display_name(&path);
            crate::win::leave_drive(&root);
            let work = let_go(&root);
            std::thread::spawn(move || {
                work();
                let result = eject_now(&root);
                if let Err(e) = &result {
                    crate::prefs::log(&format!("eject {root}: {e:?}"));
                }
                post(EJECTED, Ejected { root, label, hwnd, result });
            });
        }
        EJECTED => {
            let e = *unsafe { Box::from_raw(l.0 as *mut Ejected) };
            let hwnd = HWND(e.hwnd as *mut c_void);
            match e.result {
                Ok(()) => {
                    if let Some(app) = unsafe { crate::win::app_of(hwnd).as_mut() } {
                        app.note(&format!("Jednotku {} můžete odebrat.", e.label));
                    }
                    unsafe {
                        let _ = PostMessageW(Some(hub()), WM_APP_DRIVES, WPARAM(0), LPARAM(0));
                    }
                }
                Err(why) => {
                    take_back(&e.root);
                    if let Some(app) = unsafe { crate::win::app_of(hwnd).as_mut() } {
                        app.pass_note();
                        app.invalidate();
                        let _busy = crate::win::Busy::new();
                        crate::win::alert(app, &refused(&e.label, &why));
                    }
                }
            }
        }
        _ => {}
    }
}

fn refused(label: &str, why: &Refusal) -> String {
    match why {
        Refusal::InUse(Some(who)) => format!("Jednotku {label} nelze vysunout, protože ji používá {who}.\n\nUkončete práci s ní a zkuste to znovu."),
        Refusal::InUse(None) => format!("Jednotku {label} nelze vysunout, protože ji používá jiný program.\n\nZavřete soubory, které jsou na ní otevřené, a zkuste to znovu."),
        Refusal::NoRights => format!("Jednotku {label} nelze vysunout, nemáte k tomu oprávnění."),
        Refusal::Failed => format!("Jednotku {label} se nepodařilo vysunout.\n\nZkuste to znovu. Pokud to nepomůže, vypněte počítač a teprve potom ji odpojte."),
    }
}

/// Bytes a disk still has to write and handles other programs are just closing: asked again.
const TRIES: u32 = 4;
const BETWEEN: Duration = Duration::from_millis(600);

/// Off the UI thread; every handle of fm's on the drive is closed.
fn eject_now(root: &str) -> Result<(), Refusal> {
    // Tests never eject anything.
    #[cfg(debug_assertions)]
    if let Some(r) = fake(root) {
        return r;
    }
    let letter = root.chars().next().unwrap_or(' ');
    let w = fsys::wide(root);
    let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
    // A disc comes out by itself; a card comes out of its reader, which stays.
    let device = if kind == 5 { None } else { device_of(letter) };
    let Some(d) = device.filter(|d| kind != 2 || (d.outside && d.alone)) else { return eject_media(letter, kind == 5) };
    let mut result = Ok(());
    for _ in 0..TRIES {
        result = ask(d.node);
        if !matches!(result, Err(Refusal::InUse(_))) {
            break;
        }
        std::thread::sleep(BETWEEN);
    }
    if result == Err(Refusal::Failed) && kind == 2 { eject_media(letter, false) } else { result }
}

/// "Bezpečně odebrat hardware": the whole device goes, with all its drives.
fn ask(node: u32) -> Result<(), Refusal> {
    let (mut veto, mut name) = (0i32, [0u16; 260]);
    let r = unsafe { CM_Request_Device_EjectW(node, &mut veto, name.as_mut_ptr(), name.len() as u32, 0) };
    let name = fsys::from_wide(&name);
    if r != 0 || veto != 0 {
        crate::prefs::log(&format!("eject: device manager said {r:#x}, veto {veto} {name}"));
    }
    verdict(r, veto, &name)
}

/// The device manager's answer (CONFIGRET, PNP_VETO_TYPE and who it was).
fn verdict(r: u32, veto: i32, name: &str) -> Result<(), Refusal> {
    match (r, veto) {
        (0, 0) => Ok(()),
        // Programs and services by name; for an open file Windows gives only the device's own id.
        (_, 3 | 4) => Err(Refusal::InUse(Some(name.rsplit('\\').next().unwrap_or(name).to_string()).filter(|n| !n.is_empty()))),
        (_, 1 | 2 | 5 | 6 | 7) => Err(Refusal::InUse(None)),
        (_, 12) | (0x33, _) => Err(Refusal::NoRights),
        (_, 13) => Ok(()),
        _ => Err(Refusal::Failed),
    }
}

/// The medium alone: a disc, a memory card.
fn eject_media(letter: char, disc: bool) -> Result<(), Refusal> {
    let access = GENERIC_READ.0 | if disc { 0 } else { GENERIC_WRITE.0 };
    let Some(v) = Volume::open(&format!(r"\\.\{letter}:"), access) else {
        return Err(if unsafe { GetLastError() } == ERROR_ACCESS_DENIED { Refusal::NoRights } else { Refusal::Failed });
    };
    let mut locked = false;
    for _ in 0..TRIES {
        locked = v.ask(FSCTL_LOCK_VOLUME, &[], &mut []).is_some();
        if locked {
            break;
        }
        std::thread::sleep(BETWEEN);
    }
    if !locked {
        return Err(Refusal::InUse(None));
    }
    // Everything is written once it is dismounted; whether the reader can push the card out
    // does not matter then.
    let safe = v.ask(FSCTL_DISMOUNT_VOLUME, &[], &mut []).is_some();
    // Or the drive stays, empty, and the image file cannot be moved or deleted.
    if disc && v.unmount() {
        return Ok(());
    }
    v.ask(IOCTL_STORAGE_MEDIA_REMOVAL, &[0], &mut []);
    let out = v.ask(IOCTL_STORAGE_EJECT_MEDIA, &[], &mut []).is_some();
    if out || (safe && !disc) { Ok(()) } else { Err(Refusal::Failed) }
}

#[cfg(debug_assertions)]
fn fake(root: &str) -> Option<Result<(), Refusal>> {
    if !fsys::fake_external(root) {
        return None;
    }
    std::thread::sleep(Duration::from_millis(500));
    Some(match std::env::var("FM_FAKE_EJECT").as_deref() {
        Ok("busy") => Err(Refusal::InUse(None)),
        Ok("failed") => Err(Refusal::Failed),
        _ => Ok(()),
    })
}

// ---- what device a drive is on -----------------------------------------------------------------------

const FSCTL_LOCK_VOLUME: u32 = 0x90018;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x90020;
const IOCTL_STORAGE_MEDIA_REMOVAL: u32 = 0x2D4804;
const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x2D4808;
const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x2D1080;
const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x2D1400;
const GUID_DEVINTERFACE_DISK: GUID = GUID::from_u128(0x53f56307_b6bf_11d0_94f2_00a0c91efb8b);
/// DEVPROPKEY
#[repr(C)]
struct PropertyKey(GUID, u32);
/// DEVPKEY_Device_InstanceId.
const INSTANCE_ID: PropertyKey = PropertyKey(GUID::from_u128(0x78c34fc8_104a_4aca_9ea4_524d52996e57), 256);
const DN_REMOVABLE: u32 = 0x4000;

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    fn CM_Get_Device_Interface_List_SizeW(len: *mut u32, class: *const GUID, device: *const u16, flags: u32) -> u32;
    fn CM_Get_Device_Interface_ListW(class: *const GUID, device: *const u16, buf: *mut u16, len: u32, flags: u32) -> u32;
    fn CM_Get_Device_Interface_PropertyW(interface: *const u16, key: *const PropertyKey, kind: *mut u32, buf: *mut u8, len: *mut u32, flags: u32) -> u32;
    fn CM_Locate_DevNodeW(node: *mut u32, id: *const u16, flags: u32) -> u32;
    fn CM_Get_Parent(parent: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Get_Child(child: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Get_Sibling(sibling: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Get_DevNode_Status(status: *mut u32, problem: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Request_Device_EjectW(node: u32, veto: *mut i32, name: *mut u16, len: u32, flags: u32) -> u32;
}

/// A volume or a disk, opened for questions.
struct Volume(HANDLE);

impl Drop for Volume {
    fn drop(&mut self) {
        close(self.0.0 as isize);
    }
}

impl Volume {
    /// With `access` 0 nothing on the disk is touched.
    fn open(path: &str, access: u32) -> Option<Volume> {
        let w = fsys::wide(path);
        unsafe { CreateFileW(PCWSTR(w.as_ptr()), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) }.ok().map(Volume)
    }

    fn ask(&self, code: u32, input: &[u8], out: &mut [u32]) -> Option<()> {
        let mut n = 0;
        let i = (!input.is_empty()).then_some(input.as_ptr().cast());
        let o = (!out.is_empty()).then_some(out.as_mut_ptr().cast());
        unsafe { DeviceIoControl(self.0, code, i, input.len() as u32, o, size_of_val(out) as u32, Some(&mut n), None) }.ok()
    }

    /// Disconnects the image file (`.iso`) this drive is.
    fn unmount(&self) -> bool {
        let mut o = [0u32; 3];
        // 2: a CD drive.
        self.ask(IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut o).is_some() && o[0] == 2 && self.images().iter().any(|p| crate::open::unmount(p, o[1]))
    }

    /// The image files this drive is made of. More when its own lies on another image.
    fn images(&self) -> Vec<PathBuf> {
        let mut b = [0u64; 1024];
        let info = b.as_mut_ptr().cast::<STORAGE_DEPENDENCY_INFO>();
        unsafe {
            (*info).Version = STORAGE_DEPENDENCY_INFO_VERSION_2;
            if GetStorageDependencyInformation(self.0, GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES, size_of_val(&b) as u32, info, None).is_err() {
                return Vec::new();
            }
            let first = (&raw const (*info).Anonymous).cast::<STORAGE_DEPENDENCY_INFO_TYPE_2>();
            let text = |s: PWSTR| if s.is_null() { None } else { s.to_string().ok() };
            (0..(*info).NumberEntries as usize).map(|i| *first.add(i)).filter_map(|e| Some(PathBuf::from(text(e.HostVolumeName)? + &text(e.DependentVolumeRelativePath)?))).collect()
        }
    }

    /// N of PhysicalDriveN.
    fn disk_number(&self) -> Option<u32> {
        let mut o = [0u32; 3];
        self.ask(IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut o)?;
        // 7: a disk; discs are counted on their own.
        (o[0] == 7).then_some(o[1])
    }

    /// On a cable, not in the case: USB or FireWire (STORAGE_DEVICE_DESCRIPTOR's BusType).
    fn outside(&self) -> bool {
        let mut o = [0u32; 256];
        self.ask(IOCTL_STORAGE_QUERY_PROPERTY, &[0; 12], &mut o).is_some() && matches!(o[7], 4 | 7)
    }
}

/// Is the drive in a USB (or FireWire) device? Asks the driver, reads nothing from the disk.
pub fn external(root: &str) -> bool {
    #[cfg(debug_assertions)]
    if fsys::fake_external(root) {
        return true;
    }
    let system = std::env::var("SystemDrive").unwrap_or_default();
    root.get(..2).is_some_and(|d| !d.eq_ignore_ascii_case(&system) && Volume::open(&format!(r"\\.\{d}"), 0).is_some_and(|v| v.outside()))
}

struct Device {
    /// What "Bezpečně odebrat hardware" would remove.
    node: u32,
    outside: bool,
    /// One disk in the device; a card reader has more.
    alone: bool,
}

fn device_of(letter: char) -> Option<Device> {
    let v = Volume::open(&format!(r"\\.\{letter}:"), 0)?;
    let (number, outside) = (v.disk_number()?, v.outside());
    let disk = disk_node(number)?;
    let near = |f: unsafe extern "system" fn(*mut u32, u32, u32) -> u32, of: u32| {
        let mut n = 0;
        (unsafe { f(&mut n, of, 0) } == 0).then_some(n)
    };
    let parent = near(CM_Get_Parent, disk)?;
    let alone = near(CM_Get_Child, parent).is_none_or(|c| near(CM_Get_Sibling, c).is_none());
    // The first device above the disk that can be taken out.
    let mut up = Some(disk);
    let node = std::iter::from_fn(|| {
        let n = up?;
        up = near(CM_Get_Parent, n);
        Some(n)
    })
    .find(|&n| {
        let (mut status, mut problem) = (0, 0);
        unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, n, 0) == 0 && status & DN_REMOVABLE != 0 }
    });
    Some(Device { node: node.unwrap_or(parent), outside, alone })
}

/// The device node of PhysicalDrive`number`.
fn disk_node(number: u32) -> Option<u32> {
    let mut len = 0;
    let mut list = Vec::new();
    unsafe {
        if CM_Get_Device_Interface_List_SizeW(&mut len, &GUID_DEVINTERFACE_DISK, std::ptr::null(), 0) != 0 {
            return None;
        }
        list.resize(len as usize, 0u16);
        if CM_Get_Device_Interface_ListW(&GUID_DEVINTERFACE_DISK, std::ptr::null(), list.as_mut_ptr(), len, 0) != 0 {
            return None;
        }
    }
    let path = list.split(|&c| c == 0).filter(|p| !p.is_empty()).map(String::from_utf16_lossy).find(|p| Volume::open(p, 0).and_then(|d| d.disk_number()) == Some(number))?;
    let path = fsys::wide(&path);
    let (mut kind, mut buf, mut node) = (0, [0u16; 512], 0);
    let mut bytes = size_of_val(&buf) as u32;
    unsafe {
        (CM_Get_Device_Interface_PropertyW(path.as_ptr(), &INSTANCE_ID, &mut kind, buf.as_mut_ptr().cast(), &mut bytes, 0) == 0 && CM_Locate_DevNodeW(&mut node, buf.as_ptr(), 0) == 0).then_some(node)
    }
}

/// Dev script: what Windows sends about a registered drive ("remove", "failed", "lock", "unlock"),
/// and whether anybody still holds its root open.
#[cfg(debug_assertions)]
pub fn dev(step: &str) -> String {
    let (what, root) = step.split_once(' ').unwrap_or((step, ""));
    let reg = REGS.with(|r| r.borrow().iter().find(|r| r.root == root).map(|r| (r.handle, r.notify)));
    let event = match what {
        "remove" => Some((DBT_DEVICEQUERYREMOVE, GUID::zeroed())),
        "failed" => Some((DBT_DEVICEQUERYREMOVEFAILED, GUID::zeroed())),
        "lock" => Some((DBT_CUSTOMEVENT, GUID_IO_VOLUME_LOCK)),
        "unlock" => Some((DBT_CUSTOMEVENT, GUID_IO_VOLUME_UNLOCK)),
        _ => None,
    };
    let t = Instant::now();
    if let (Some((event, guid)), Some((h, n))) = (event, reg) {
        let d = DEV_BROADCAST_HANDLE { dbch_devicetype: DBT_DEVTYP_HANDLE.0, dbch_handle: HANDLE(h as *mut c_void), dbch_hdevnotify: HDEVNOTIFY(n as *mut c_void), dbch_eventguid: guid, ..Default::default() };
        unsafe { SendMessageW(hub(), WM_DEVICECHANGE, Some(WPARAM(event as usize)), Some(LPARAM(&raw const d as isize))) };
    }
    let took = t.elapsed();
    let w = fsys::wide(root);
    let alone = unsafe { CreateFileW(PCWSTR(w.as_ptr()), GENERIC_READ.0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) }.map(|h| close(h.0 as isize)).is_ok();
    format!("removal {step}: registered={} away={} nobody has the root open={alone} took={took:?}\n", REGS.with(|r| r.borrow().iter().any(|r| r.root == root && r.handle != 0)), away(Path::new(root)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_and_a_removal_are_let_go_of_and_their_failure_taken_back() {
        let none = GUID::zeroed();
        assert_eq!(word(DBT_DEVICEQUERYREMOVE, none), Some(Word::LetGo));
        assert_eq!(word(DBT_DEVICEQUERYREMOVEFAILED, none), Some(Word::Stays));
        assert_eq!(word(DBT_DEVICEREMOVECOMPLETE, none), Some(Word::Left));
        for g in [GUID_IO_VOLUME_LOCK, GUID_IO_VOLUME_DISMOUNT] {
            assert_eq!(word(DBT_CUSTOMEVENT, g), Some(Word::LetGo));
        }
        for g in [GUID_IO_VOLUME_LOCK_FAILED, GUID_IO_VOLUME_DISMOUNT_FAILED, GUID_IO_VOLUME_UNLOCK, GUID_IO_VOLUME_MOUNT] {
            assert_eq!(word(DBT_CUSTOMEVENT, g), Some(Word::Stays));
        }
        assert_eq!(word(DBT_CUSTOMEVENT, none), None, "a new label asks for nothing");
        assert_eq!(word(DBT_DEVICEARRIVAL, none), None);
    }

    /// Or the preview would open what it was just closed for, and the folder would be watched again.
    #[test]
    fn a_link_to_the_drive_is_away_with_it() {
        let (d, link) = crate::links::tests::elsewhere("removal");
        let all = [&link, &link.join("a.pdf"), Path::new(r"N:\a"), &d.0].map(Path::to_path_buf);
        AWAY.with(|a| a.borrow_mut().push((r"N:\".into(), Instant::now())));
        assert_eq!(all.each_ref().map(|p| away(p)), [true, true, true, false]);
        AWAY.with(|a| a.borrow_mut().clear());
        assert!(!all.iter().any(|p| away(p)));
    }

    #[test]
    fn the_answer_says_who_blocks_it() {
        assert_eq!(verdict(0, 0, ""), Ok(()));
        assert_eq!(verdict(0x17, 3, r"C:\Program Files\Hra\hra.exe"), Err(Refusal::InUse(Some("hra.exe".into()))));
        // An open file: Windows names only the volume.
        assert_eq!(verdict(0x17, 6, r"STORAGE\Volume\{fb8cf67e}#0000"), Err(Refusal::InUse(None)));
        assert_eq!(verdict(0x33, 0, ""), Err(Refusal::NoRights));
        assert_eq!(verdict(0x17, 8, ""), Err(Refusal::Failed));
        assert!(refused("KLÍČENKA (E:)", &Refusal::InUse(Some("hra.exe".into()))).starts_with("Jednotku KLÍČENKA (E:) nelze vysunout, protože ji používá hra.exe."));
    }

    #[test]
    #[ignore = "connects a drive"]
    fn an_ejected_image_is_let_go_of() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = crate::links::tests::Dir::new("eject-image");
        let iso = d.0.join("obraz.iso");
        // An empty disc: Windows looks for no more than its two descriptors.
        let mut b = vec![0; 1 << 20];
        for (sector, kind) in [(16, 1), (17, 0xFF)] {
            b[sector * 2048..][..7].copy_from_slice(&[kind, b'C', b'D', b'0', b'0', b'1', 1]);
        }
        std::fs::write(&iso, b).unwrap();
        let free = || std::fs::OpenOptions::new().write(true).share_mode(0).open(&iso).is_ok();
        let root = crate::open::mount(&iso).unwrap();
        assert!(!free() && !crate::open::unmount(&iso, 99), "only from the drive that is asked for");
        eject_media(root.to_string_lossy().chars().next().unwrap(), true).unwrap();
        // Windows takes a moment to clear it away.
        assert!((0..50).any(|_| (free() && fsys::gone(&root)) || { std::thread::sleep(Duration::from_millis(100)); false }));
    }

    /// Only questions; nothing is asked to go.
    #[test]
    fn the_system_disk_is_found_and_never_offered() {
        let sys = std::env::var("SystemDrive").unwrap_or("C:".into());
        assert!(!external(&format!("{sys}\\")));
        // A system drive over several disks has none.
        if let Some(d) = device_of(sys.chars().next().unwrap()) {
            assert!(d.node != 0);
        }
        let free = ('D'..='Z').rev().find(|l| fsys::gone(Path::new(&format!("{l}:\\")))).unwrap();
        assert!(device_of(free).is_none());
        assert!(eject_media(free, false).is_err());
    }
}
