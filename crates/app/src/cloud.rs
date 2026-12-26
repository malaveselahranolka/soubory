//! What other programs put into the navigation pane beside the drives: the folders of sync clients
//! (OneDrive for work, Dropbox, iCloud, Nextcloud…), which register there under the same keys, and
//! Linux. Read on a worker (devices.rs); everybody shows what it found last.
use crate::app::Loc;
use crate::fsys::wide;
use crate::shellns::ShellId;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Registry::*,
    UI::WindowsAndMessaging::PostMessageW,
};
use windows::core::PCWSTR;

type Folder = (String, PathBuf);

/// The sync folders, and the Linux place when WSL has a distribution.
static FOUND: Mutex<(Vec<Folder>, Option<Loc>)> = Mutex::new((Vec::new(), None));

const PANE: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop";
const WSL: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
const LINUX: &str = "{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}";

fn found() -> (Vec<Folder>, Option<Loc>) {
    FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn linux() -> Option<Loc> {
    found().1
}

/// The cloud rows of the sidebar: `own` (OneDrive as its variables say, when `onedrive` is on
/// show) and the registered folders that are not among them.
pub fn folders(own: &[PathBuf], onedrive: bool) -> Vec<Folder> {
    merge(own, onedrive, found().0)
}

fn merge(own: &[PathBuf], onedrive: bool, found: Vec<Folder>) -> Vec<Folder> {
    let key = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let mut out: Vec<Folder> = own.iter().filter(|_| onedrive).map(|p| (crate::fsys::display_name(p), p.clone())).collect();
    for f in found {
        let listed = own.iter().chain(out.iter().map(|o| &o.1)).any(|p| key(p) == key(&f.1));
        if !listed && (onedrive || !f.0.starts_with("OneDrive")) {
            out.push(f);
        }
    }
    out
}

/// Looks again; true when something changed. On a worker.
pub fn look() -> bool {
    let mut dirs = registered(&crate::defaultfm::children(&format!(r"{PANE}\NameSpace")), value);
    if let (true, Ok(p)) = (cfg!(debug_assertions), std::env::var("FM_FAKE_CLOUD")) {
        dirs.push(("Dropbox".into(), p.into()));
    }
    crate::cloudstate::learn(&dirs.iter().map(|d| d.1.clone()).collect::<Vec<_>>());
    let distribution = crate::defaultfm::children(WSL).iter().any(|k| value(&format!(r"{WSL}\{k}"), "DistributionName").is_some());
    // "0": taken out of Explorer's pane.
    let linux = (distribution && value(&format!(r"Software\Classes\CLSID\{LINUX}"), PINNED).as_deref() != Some("0"))
        .then(|| ShellId::parse(&format!("::{LINUX}")))
        .flatten()
        .map(|id| Loc::Shell { name: "Linux".into(), id });
    let now = (dirs, linux);
    let mut f = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    let changed = *f != now;
    *f = now;
    changed
}

const PINNED: &str = "System.IsPinnedToNameSpaceTree";

/// The folders among the pane's `items`, as `value(key, name)` describes them.
fn registered(items: &[String], value: impl Fn(&str, &str) -> Option<String>) -> Vec<Folder> {
    let folder = |id: &String| {
        let class = format!(r"Software\Classes\CLSID\{id}");
        value(&class, PINNED).filter(|v| v == "1")?;
        let dir = PathBuf::from(value(&format!(r"{class}\Instance\InitPropertyBag"), "TargetFolderPath")?);
        let name = value(&class, "").filter(|n| !n.is_empty()).or_else(|| Some(dir.file_name()?.to_string_lossy().into_owned()))?;
        dir.is_absolute().then_some((name, dir))
    };
    items.iter().filter_map(folder).collect()
}

/// A text (its variables expanded) or a number of the user's registry.
fn value(path: &str, name: &str) -> Option<String> {
    let (p, n) = (wide(path), wide(name));
    let mut buf = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let mut kind = REG_VALUE_TYPE::default();
    unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ | RRF_RT_REG_DWORD, Some(&mut kind), Some(buf.as_mut_ptr().cast()), Some(&mut size)) }.ok().ok()?;
    Some(if kind == REG_DWORD { (buf[0] as u32 | (buf[1] as u32) << 16).to_string() } else { crate::fsys::from_wide(&buf) })
}

/// A sync client installed or signed in to later gets its row without a restart: fm runs for weeks.
pub fn watch(hub: HWND) {
    let hub = hub.0 as isize;
    std::thread::spawn(move || unsafe {
        let (path, mut key) = (wide(PANE), HKEY::default());
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, KEY_NOTIFY, &mut key).is_err() {
            return;
        }
        while RegNotifyChangeKeyValue(key, true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, None, false).is_ok() {
            // Looked at in a moment: the client is still writing.
            let _ = PostMessageW(Some(HWND(hub as *mut _)), crate::win::WM_APP_DEVICES, WPARAM(0), LPARAM(0));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_folders_become_rows_once() {
        let reg = |k: &str, n: &str| {
            let (id, bag) = k.strip_prefix(r"Software\Classes\CLSID\")?.split_once('\\').map_or((k.rsplit('\\').next()?, false), |(i, _)| (i, true));
            let v = match (id, bag, n) {
                ("{off}", false, PINNED) => "0",
                ("{bare}", ..) => return None,
                (_, false, PINNED) => "1",
                ("{box}", false, "") => "Dropbox",
                ("{box}", true, "TargetFolderPath") => r"D:\Dropbox",
                ("{one}", false, "") => "OneDrive",
                ("{one}", true, "TargetFolderPath") => r"c:\users\a\onedrive\",
                ("{work}", false, "") => "OneDrive – Firma",
                ("{work}", true, "TargetFolderPath") => r"C:\Users\a\OneDrive - Firma",
                ("{noname}", true, "TargetFolderPath") => r"C:\Users\a\Nextcloud",
                ("{off}", true, "TargetFolderPath") => r"C:\Users\a\Vypnuto",
                _ => return None,
            };
            Some(v.to_string())
        };
        let ids = ["{one}", "{box}", "{bare}", "{off}", "{work}", "{noname}"].map(String::from);
        let found = registered(&ids, reg);
        let names = |v: &[Folder]| v.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
        assert_eq!(names(&found), ["OneDrive", "Dropbox", "OneDrive – Firma", "Nextcloud"]);
        let own = [PathBuf::from(r"C:\Users\a\OneDrive")];
        let rows = merge(&own, true, found.clone());
        assert_eq!(names(&rows), ["OneDrive", "Dropbox", "OneDrive – Firma", "Nextcloud"], "OneDrive once");
        assert_eq!(rows[0].1, own[0]);
        // OneDrive hidden in Nastavení: all of it, and nothing else.
        assert_eq!(names(&merge(&own, false, found)), ["Dropbox", "Nextcloud"]);
        assert_eq!(merge(&own, true, Vec::new()).len(), 1);
        assert!(merge(&[], true, Vec::new()).is_empty());
    }

    #[test]
    fn values_are_read_as_text() {
        let keys = crate::defaultfm::children("Environment");
        assert!(keys.iter().all(|k| !k.is_empty()));
        assert!(value(r"Volatile Environment", "USERPROFILE").is_some_and(|v| Path::new(&v).is_dir()));
        assert!(value(r"Control Panel\Desktop", "není").is_none());
        // With variables in it, as sync clients keep their folder.
        assert!(value("Environment", "TEMP").is_none_or(|v| Path::new(&v).is_dir()));
    }
}
