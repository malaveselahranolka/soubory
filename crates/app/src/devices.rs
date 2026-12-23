//! What "Tento počítač" has besides drives with a letter: phones and cameras, network locations,
//! and network drives Windows remembers but has not connected. Asking for them can wait on a cable
//! or a server, so a worker looks and everybody shows what it found last.
use crate::app::Loc;
use crate::fsys::{self, Entry};
use crate::shellns::{self, ShellId};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    Foundation::*,
    NetworkManagement::WNet::*,
    System::Ole::{OleInitialize, OleUninitialize},
    UI::{Shell::*, WindowsAndMessaging::PostMessageW},
};
use windows::core::GUID;

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    /// A phone or a camera: no path, only a shell ID.
    Device,
    /// A network location the user added; `loc` is where it leads.
    Place,
    /// A remembered network drive that is not connected; its `\\server\share`.
    Gone(String),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Found {
    pub name: String,
    pub loc: Loc,
    pub kind: Kind,
}

static FOUND: Mutex<Vec<Found>> = Mutex::new(Vec::new());
/// 0 nobody is looking, 1 a worker is, 2 it should look once more.
static LOOKING: AtomicU8 = AtomicU8::new(0);

/// What was found last.
pub fn found() -> Vec<Found> {
    FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The rows they take in "Tento počítač".
pub fn entries() -> impl Iterator<Item = Entry> {
    found().into_iter().map(|f| Entry {
        name: f.name,
        is_dir: true,
        size: 0,
        modified: 0,
        created: 0,
        attrs: 0x10,
        full: f.loc.folder().map(Path::to_path_buf),
        shell: match f.loc {
            Loc::Shell { id, .. } => Some(id),
            _ => None,
        },
        origin: None,
        sized: false,
        label: None,
    })
}

/// The share of a remembered drive that is not connected.
pub fn gone(root: &Path) -> Option<String> {
    found().into_iter().find_map(|f| match f.kind {
        Kind::Gone(share) if f.loc.folder() == Some(root) => Some(share),
        _ => None,
    })
}

/// Windows' icon for what has a path but must not be asked about it on the UI thread.
pub fn icon(p: &Path) -> Option<i32> {
    let f = found().into_iter().find(|f| f.loc.folder() == Some(p))?;
    let mut i = SHSTOCKICONINFO { cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
    let which = if matches!(f.kind, Kind::Gone(_)) { SIID_DRIVENETDISABLED } else { SIID_SERVERSHARE };
    unsafe { SHGetStockIconInfo(which, SHGSI_SYSICONINDEX, &mut i) }.is_ok().then_some(i.iSysImageIndex)
}

/// Looks again off the UI thread; `hub` gets WM_APP_DEVICES when something changed.
pub fn look(hub: HWND) {
    if LOOKING.swap(2, Ordering::SeqCst) != 0 {
        return;
    }
    let hub = hub.0 as isize;
    std::thread::spawn(move || unsafe {
        let ole = OleInitialize(None).is_ok();
        while LOOKING.fetch_sub(1, Ordering::SeqCst) == 2 {
            let now = search();
            let changed = crate::cloud::look() | {
                let mut f = FOUND.lock().unwrap_or_else(|e| e.into_inner());
                let c = *f != now;
                *f = now;
                c
            };
            if changed {
                let _ = PostMessageW(Some(HWND(hub as *mut _)), crate::win::WM_APP_DEVICES, WPARAM(1), LPARAM(0));
            }
        }
        if ole {
            OleUninitialize();
        }
    });
}

fn search() -> Vec<Found> {
    let mut out = Vec::new();
    let mut add = |f: Found| {
        if !out.iter().any(|o: &Found| o.name == f.name && o.loc == f.loc) {
            out.push(f);
        }
    };
    if let Some(pc) = ShellId::known(&FOLDERID_ComputerFolder) {
        let list = shellns::list(HWND::default(), &pc, false).unwrap_or_default();
        for e in list.into_iter().filter(|e| e.is_dir && e.full.is_none()) {
            if let Some(id) = e.shell {
                add(Found { loc: Loc::Shell { id, name: e.name.clone() }, name: e.name, kind: Kind::Device });
            }
        }
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("FM_FAKE_DEVICE").is_some() {
        // A folder with only a shell ID stands in for a phone.
        if let Some(id) = ShellId::known(&FOLDERID_Libraries) {
            add(Found { loc: Loc::Shell { id, name: "Telefon".into() }, name: "Telefon".into(), kind: Kind::Device });
        }
        add(Found { name: r"filmy (\\nas) (X:) – odpojeno".into(), loc: Loc::Folder(r"X:\".into()), kind: Kind::Gone(r"\\nas\filmy".into()) });
    }
    if let Some(d) = fsys::known_folder(&FOLDERID_NetHood) {
        network_places(&d).into_iter().for_each(&mut add);
    }
    let up = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    for (local, remote) in remembered() {
        let letter = local.bytes().next().unwrap_or(0).to_ascii_uppercase();
        if local.len() == 2 && letter.is_ascii_uppercase() && up & (1 << (letter - b'A')) == 0 {
            add(Found { name: format!("{} – odpojeno", fsys::net_label(&remote, &local)), loc: Loc::Folder(PathBuf::from(format!("{local}\\"))), kind: Kind::Gone(remote) });
        }
    }
    out
}

/// Network locations: folders with a shortcut `target.lnk` inside.
fn network_places(dir: &Path) -> Vec<Found> {
    fsys::list_dir(dir, false)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| {
            let p = if e.is_dir { dir.join(&e.name).join("target.lnk") } else { dir.join(&e.name) };
            let to = crate::shell::link_target(&p)?;
            let name = if e.is_dir { e.name } else { p.file_stem()?.to_string_lossy().into_owned() };
            Some(Found { name, loc: Loc::Folder(to), kind: Kind::Place })
        })
        .collect()
}

/// Connections kept for the next sign-in: (drive, `\\server\share`). Read from the user's
/// profile, no server is asked.
fn remembered() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let mut h = HANDLE::default();
        if WNetOpenEnumW(RESOURCE_REMEMBERED, RESOURCETYPE_DISK, WNET_OPEN_ENUM_USAGE(0), None, &mut h) != NO_ERROR {
            return out;
        }
        // The names the structures point to are in the same buffer; u64 keeps it aligned.
        let mut buf = vec![0u64; 2048];
        loop {
            let (mut n, mut size) = (u32::MAX, (buf.len() * 8) as u32);
            if WNetEnumResourceW(h, &mut n, buf.as_mut_ptr().cast(), &mut size) != NO_ERROR {
                break;
            }
            for r in std::slice::from_raw_parts(buf.as_ptr().cast::<NETRESOURCEW>(), n as usize) {
                if !r.lpLocalName.is_null() && !r.lpRemoteName.is_null() {
                    out.push((r.lpLocalName.to_string().unwrap_or_default(), r.lpRemoteName.to_string().unwrap_or_default()));
                }
            }
        }
        let _ = WNetCloseEnum(h);
    }
    out
}

/// GUID_DEVINTERFACE_WPD: phones and cameras.
const WPD: GUID = GUID::from_u128(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);

/// Looks now and whenever a phone comes or goes, or network locations change.
pub fn watch(hub: HWND) {
    look(hub);
    crate::cloud::watch(hub);
    unsafe {
        for id in [&FOLDERID_ComputerFolder, &FOLDERID_NetHood] {
            let Some(id) = ShellId::known(id) else { continue };
            let entry = SHChangeNotifyEntry { pidl: id.as_ptr() as *mut _, fRecursive: false.into() };
            let events = SHCNE_CREATE.0 | SHCNE_DELETE.0 | SHCNE_MKDIR.0 | SHCNE_RMDIR.0 | SHCNE_UPDATEDIR.0 | SHCNE_RENAMEFOLDER.0;
            SHChangeNotifyRegister(hub, SHCNRF_ShellLevel | SHCNRF_InterruptLevel, events as i32, crate::win::WM_APP_DEVICES, 1, &entry);
            // As long as the process, like the registration.
            std::mem::forget(id);
        }
        let mut f = CM_NOTIFY_FILTER { cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32, FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, ..Default::default() };
        f.u.DeviceInterface.ClassGuid = WPD;
        let mut h = HCMNOTIFICATION::default();
        let _ = CM_Register_Notification(&f, Some(hub.0), Some(plugged), &mut h);
    }
}

/// On a thread of Windows' own. The shell learns of the device a little later: WM_APP_DEVICES
/// waits before it looks.
unsafe extern "system" fn plugged(_: HCMNOTIFICATION, hub: *const core::ffi::c_void, _: CM_NOTIFY_ACTION, _: *const CM_NOTIFY_EVENT_DATA, _: u32) -> u32 {
    unsafe {
        let _ = PostMessageW(Some(HWND(hub as *mut _)), crate::win::WM_APP_DEVICES, WPARAM(0), LPARAM(0));
    }
    0
}

/// Folders the user pinned in Explorer's Quick access, in their order. On a worker.
pub fn quick_access() -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
    let mut key = Default::default();
    let (Some(id), Ok(())) = (ShellId::parse("shell:::{3936E9E4-D92C-4EEE-A85A-BC16D5EA0819}"), unsafe { PSGetPropertyKeyFromName(windows::core::w!("System.Home.IsPinned"), &mut key) }) else {
        return Vec::new();
    };
    let pinned = |id: &ShellId| unsafe { SHCreateItemFromIDList::<IShellItem2>(id.as_ptr()).and_then(|i| i.GetBool(&key)).is_ok_and(|b| b.as_bool()) };
    let items = shellns::list(HWND::default(), &id, false).unwrap_or_default();
    items.into_iter().filter(|e| e.is_dir && e.shell.as_ref().is_some_and(pinned)).filter_map(|e| e.full).collect()
}

/// Windows shows Libraries in the navigation pane (Explorer's own switch).
pub fn libraries() -> Option<Loc> {
    use windows::Win32::System::Registry::*;
    let key = windows::core::w!(r"Software\Classes\CLSID\{031E4825-7B94-4dc3-B131-E946B44C8DD5}");
    let (mut on, mut n) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, windows::core::w!("System.IsPinnedToNameSpaceTree"), RRF_RT_REG_DWORD, None, Some((&mut on as *mut u32).cast()), Some(&mut n)) };
    let id = (r == NO_ERROR && on == 1).then(|| ShellId::known(&FOLDERID_Libraries)).flatten()?;
    Some(Loc::Shell { name: id.name(), id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::core::{Interface, PCWSTR};

    #[test]
    fn network_places_lead_to_their_target() {
        let d = std::env::temp_dir().join(format!("fm-hood-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Filmy na NASu")).unwrap();
        std::fs::create_dir_all(d.join("prázdná")).unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = OleInitialize(None);
                let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                let (to, lnk) = (fsys::wide(r"C:\Windows"), fsys::wide(&d.join(r"Filmy na NASu\target.lnk").to_string_lossy()));
                sl.SetPath(PCWSTR(to.as_ptr())).unwrap();
                sl.cast::<IPersistFile>().unwrap().Save(PCWSTR(lnk.as_ptr()), true).unwrap();
                assert_eq!(network_places(&d), [Found { name: "Filmy na NASu".into(), loc: Loc::Folder(r"C:\Windows".into()), kind: Kind::Place }]);
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn quick_access_gives_folders() {
        std::thread::spawn(|| unsafe {
            let _ = OleInitialize(None);
            let v = quick_access();
            assert!(v.iter().all(|p| p.is_absolute()));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn looking_finds_no_drive_twice() {
        std::thread::spawn(|| unsafe {
            let _ = OleInitialize(None);
            assert!(search().iter().all(|f| f.loc.folder().is_none_or(|p| !p.exists() || p.to_string_lossy().starts_with(r"\\"))));
        })
        .join()
        .unwrap();
    }
}
