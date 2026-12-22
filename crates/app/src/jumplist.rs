//! The taskbar button's menu (jump list): "Nové okno", the favourite folders and the folders
//! Windows itself remembers as recent, so its privacy setting and "clear history" hold here too.
//! Only the resident fm writes it; pickers and test runs never touch the user's list.
use crate::fsys::wide;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::PROPERTYKEY,
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, WIN32_FIND_DATAW},
        System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, STGM_READ, StructuredStorage::PROPVARIANT},
        UI::Shell::{
            Common::{IObjectArray, IObjectCollection},
            DestinationList, EnumerableObjectCollection, FOLDERID_Recent, ICustomDestinationList, IShellLinkW,
            PropertiesSystem::IPropertyStore,
            SLGP_RAWPATH, SetCurrentProcessExplicitAppUserModelID, ShellLink,
        },
    },
    core::{GUID, HSTRING, Interface, PCWSTR, Result, w},
};

/// The same as in installer\Soubory.iss: it joins the Start menu shortcut, the pinned button and
/// the running windows.
pub const APP_ID: PCWSTR = w!("Soubory.FileManager");

const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };

/// Before the first window of an fm the user started.
pub fn identify() {
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(APP_ID);
    }
}

/// Writes the list anew, off the UI thread (it reads shortcuts and talks to the shell).
pub fn refresh(favorites: Vec<PathBuf>) {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if !crate::win::is_resident() {
        return;
    }
    std::thread::spawn(move || {
        let _turn = ONE_AT_A_TIME.lock();
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            if let Err(e) = write(&favorites) {
                crate::prefs::log(&format!("jump list: {}", e.message()));
            }
            if com {
                CoUninitialize();
            }
        }
    });
}

fn write(favorites: &[PathBuf]) -> Result<()> {
    unsafe {
        let list: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        list.SetAppID(APP_ID)?;
        let mut slots = 0;
        let removed: IObjectArray = list.BeginList(&mut slots)?;
        let removed = remember(&crate::prefs::data_dir().join("jumplist-removed.txt"), (0..removed.GetCount()?).filter_map(|i| removed.GetAt::<IShellLinkW>(i).ok()).map(|l| arguments(&l)));
        let (favorites, recent) = pick(favorites, &recent_folders(), &removed, slots as usize);
        let exe = std::env::current_exe().unwrap_or_default();
        for (name, folders) in [("Oblíbené složky", favorites), ("Nedávné složky", recent)] {
            // A path too long for a shortcut is left out, not the whole list.
            let links: Vec<_> = folders.iter().filter(|f| f.as_os_str().len() < 1000).filter_map(|f| link(&exe, &quoted(f), &title(f), true).ok()).collect();
            // Refused when the user has turned recent items off in Windows: the task stays.
            if !links.is_empty() {
                let _ = list.AppendCategory(&HSTRING::from(name), &array(&links)?);
            }
        }
        list.AddUserTasks(&array(&[link(&exe, "", "Nové okno", false)?])?)?;
        list.CommitList()
    }
}

fn array(links: &[IShellLinkW]) -> Result<IObjectArray> {
    unsafe {
        let c: IObjectCollection = CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        for l in links {
            c.AddObject(l)?;
        }
        c.cast()
    }
}

/// `fm <args>` under a title; a folder gets Windows' folder icon without asking about the folder
/// (it may be on a drive that is gone).
fn link(exe: &Path, args: &str, title: &str, folder: bool) -> Result<IShellLinkW> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let exe = HSTRING::from(exe);
        l.SetPath(&exe)?;
        l.SetArguments(&HSTRING::from(args))?;
        if folder {
            l.SetIconLocation(w!(r"%SystemRoot%\System32\imageres.dll"), -3)?;
        } else {
            l.SetIconLocation(&exe, 0)?;
        }
        let store: IPropertyStore = l.cast()?;
        store.SetValue(&PKEY_TITLE, &PROPVARIANT::from(title))?;
        store.Commit()?;
        Ok(l)
    }
}

fn arguments(l: &IShellLinkW) -> String {
    let mut buf = [0u16; 1024];
    unsafe {
        let _ = l.GetArguments(&mut buf);
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]).to_lowercase()
}

fn quoted(p: &Path) -> String {
    format!("\"{}\"", p.display())
}

fn title(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Folders the user has taken off the list. Windows names each only once, until the next list is
/// written, so they are kept in a file: they must not come back by themselves.
fn remember(file: &Path, new: impl Iterator<Item = String>) -> HashSet<String> {
    let old = std::fs::read_to_string(file).unwrap_or_default();
    let mut all: HashSet<String> = old.lines().map(str::to_string).collect();
    let fresh: Vec<String> = new.filter(|a| all.insert(a.clone())).collect();
    if !fresh.is_empty() {
        let _ = std::fs::write(file, old + &fresh.join("\n") + "\n");
    }
    all
}

/// What goes in: no folder twice, none the user has removed from the list, not more than fit.
fn pick(favorites: &[PathBuf], recent: &[PathBuf], removed: &HashSet<String>, slots: usize) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut seen = removed.clone();
    let mut new = |v: &[PathBuf], n: usize| -> Vec<PathBuf> { v.iter().filter(|p| seen.insert(quoted(p).to_lowercase())).take(n).cloned().collect() };
    let favorites = new(favorites, slots);
    let recent = new(recent, slots.saturating_sub(favorites.len()).max(3));
    (favorites, recent)
}

/// Folders among Windows' recent items, newest first. Only the shortcuts are read, never what
/// they point to.
fn recent_folders() -> Vec<PathBuf> {
    let Some(dir) = crate::fsys::known_folder(&FOLDERID_Recent) else { return Vec::new() };
    let mut links = crate::fsys::list_dir(&dir, true).unwrap_or_default();
    links.retain(|e| e.name.to_lowercase().ends_with(".lnk"));
    links.sort_by_key(|e| std::cmp::Reverse(e.modified));
    links.iter().take(150).filter_map(|e| folder_of(&dir.join(&e.name))).take(12).collect()
}

fn folder_of(lnk: &Path) -> Option<PathBuf> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = wide(&lnk.to_string_lossy());
        l.cast::<IPersistFile>().ok()?.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let (mut buf, mut fd) = ([0u16; 1024], WIN32_FIND_DATAW::default());
        l.GetPath(&mut buf, &mut fd, SLGP_RAWPATH.0 as u32).ok()?;
        let n = buf.iter().position(|&c| c == 0).filter(|&n| n > 0)?;
        (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_listed_once_and_never_after_its_removal() {
        let p = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        let removed = HashSet::from([quoted(Path::new(r"c:\pryč"))]);
        let (f, r) = pick(&p(&[r"C:\Práce", r"C:\Pryč"]), &p(&[r"C:\práce", r"D:\", r"C:\a", r"C:\b", r"C:\c", r"C:\d"]), &removed, 4);
        assert_eq!(f, p(&[r"C:\Práce"]));
        assert_eq!(r, p(&[r"D:\", r"C:\a", r"C:\b"]));
        assert_eq!((title(Path::new(r"D:\")), title(Path::new(r"C:\Práce"))), (r"D:\".into(), "Práce".into()));
    }

    #[test]
    fn recent_shortcuts_to_folders_are_told_from_files_and_removals_stay() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let dir = std::env::temp_dir().join(format!("fm-jump-{}", std::process::id()));
        let (folder, file) = (dir.join("Složka"), dir.join("soubor.txt"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&file, "x").unwrap();
        for target in [&folder, &file] {
            let lnk = dir.join("a.lnk");
            unsafe {
                let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                l.SetPath(&HSTRING::from(target.as_path())).unwrap();
                l.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(lnk.as_path()), true).unwrap();
            }
            let got = folder_of(&lnk);
            assert_eq!(got.is_some(), target == &folder);
            assert!(got.is_none_or(|p| p.ends_with("Složka")));
        }
        let list = dir.join("removed.txt");
        remember(&list, ["\"c:\\a\"".to_string()].into_iter());
        assert!(remember(&list, std::iter::empty()).contains("\"c:\\a\""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Links only; the user's list is not opened.
    #[test]
    fn links_open_the_folder_in_fm() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        for dir in [r"C:\Složka s mezerou", r"D:\"] {
            let l = link(Path::new(r"C:\fm.exe"), &quoted(Path::new(dir)), "Složka", true).unwrap();
            assert_eq!(arguments(&l), format!("\"{}\"", dir.to_lowercase()));
            let shown = unsafe { l.cast::<IPropertyStore>().unwrap().GetValue(&PKEY_TITLE).unwrap() };
            assert_eq!(shown.to_string(), "Složka");
        }
        assert_eq!(unsafe { array(&[link(Path::new(r"C:\fm.exe"), "", "Nové okno", false).unwrap()]).unwrap().GetCount().unwrap() }, 1);
        assert!(folder_of(Path::new(r"C:\neni.lnk")).is_none());
    }
}
