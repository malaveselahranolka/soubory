//! Marks over icons, as Explorer draws them: the arrow of shortcuts and links (known from the
//! listing, nothing is read), and what TortoiseGit, a cloud drive or sharing says about a file.
//! The latter comes from other programs' DLLs, so it is asked for on a thread of its own, only
//! for what is on screen.
use crate::app::App;
use crate::fsys::{self, Entry};
use crate::geom::Rect;
use crate::gfx::Canvas;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::UI::Controls::IImageList;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

/// Set in `Entry::attrs` for a symbolic link or a junction: Windows has no attribute that tells
/// them from OneDrive's folders, which are reparse points too. Windows itself never gets it.
pub const LINK: u32 = 0x8000_0000;

pub fn attrs(fd: &WIN32_FIND_DATAW) -> u32 {
    // Bit 29 of a reparse tag: the item stands for another one.
    let link = fd.dwFileAttributes & 0x400 != 0 && fd.dwReserved0 & 0x2000_0000 != 0;
    fd.dwFileAttributes | if link { LINK } else { 0 }
}

pub fn is_link(e: &Entry) -> bool {
    e.attrs & LINK != 0 || (!e.is_dir && ["lnk", "url", "pif"].iter().any(|x| e.ext().eq_ignore_ascii_case(x)))
}

thread_local! {
    /// The overlay per path (0 for none) and the round it was asked in.
    static KNOWN: RefCell<HashMap<PathBuf, (u32, i32)>> = RefCell::default();
    /// Drawn, and not known in this round.
    static WANTED: RefCell<Vec<PathBuf>> = RefCell::default();
    static ROUND: Cell<u32> = const { Cell::new(1) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// Marks may have changed (the folder was read again, the user comes back from another program):
/// what is on screen is asked for again, the old mark stays until then.
pub fn stale() {
    crate::cloudstate::stale();
    ROUND.with(|r| r.set(r.get() + 1));
}

/// Over the icon drawn in `r`.
pub fn draw(app: &mut App, c: &mut Canvas, path: &Path, e: &Entry, r: Rect, opacity: f32) {
    crate::cloudstate::over_icon(app, c, path, e, r);
    let known = KNOWN.with(|k| k.borrow().get(path).copied());
    // An online-only file is left out: a handler may look into it, and that downloads it.
    if known.is_none_or(|k| k.0 != ROUND.with(Cell::get)) && !e.is_placeholder() && e.shell.is_none() && path.parent().is_some() {
        WANTED.with(|w| w.borrow_mut().push(path.to_path_buf()));
    }
    let Some(o) = known.map(|k| k.1).filter(|&o| o > 0).or_else(|| is_link(e).then(link_overlay).flatten()) else { return };
    if let Some(i) = image(o) {
        app.icons.draw(c, i, r, opacity);
    }
}

/// The overlay image's place in the system image list.
fn image(overlay: i32) -> Option<i32> {
    unsafe { SHGetImageList::<IImageList>(SHIL_LARGE as i32).ok()?.GetOverlayImage(overlay).ok() }.filter(|&i| i >= 0)
}

fn link_overlay() -> Option<i32> {
    static LINK_OVERLAY: OnceLock<i32> = OnceLock::new();
    let o = *LINK_OVERLAY.get_or_init(|| unsafe { SHGetIconOverlayIndexW(PCWSTR::null(), IDO_SHGIOI_LINK as i32) });
    (o > 0).then_some(o)
}

/// Asks for the marks of what was just painted.
pub fn ask(app: &mut App) {
    crate::cloudstate::ask(app);
    let list = WANTED.with(|w| std::mem::take(&mut *w.borrow_mut()));
    if app.offscreen || BUSY.with(Cell::get) || !handlers() {
        return;
    }
    let list: Vec<PathBuf> = list.into_iter().filter(|p| !fsys::hung(p) && !crate::links::remote(p)).collect();
    if list.is_empty() {
        return;
    }
    let round = ROUND.with(Cell::get);
    BUSY.with(|b| b.set(true));
    let free = Free;
    let work = move || {
        // What a program would look into behind a link to a server has no mark.
        let (barred, list): (Vec<_>, Vec<_>) = list.into_iter().partition(|p| crate::links::barred(p).is_some());
        let mut got = through_thread(list);
        got.extend(barred.into_iter().map(|p| (p, 0)));
        got
    };
    crate::bg::run(app, work, move |app, got| {
        drop(free);
        KNOWN.with(|k| {
            let mut k = k.borrow_mut();
            if k.len() > 20_000 {
                k.clear();
            }
            k.extend(got.into_iter().map(|(p, o)| (p, (round, o))));
        });
        // Also asks for what was scrolled to meanwhile.
        app.invalidate();
    });
}

/// Another question may be asked: this one came back, or its window has closed.
struct Free;
impl Drop for Free {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
    }
}

/// Whether any program besides Windows itself marks files.
fn handlers() -> bool {
    static ANY: OnceLock<bool> = OnceLock::new();
    *ANY.get_or_init(|| {
        let key = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellIconOverlayIdentifiers";
        subkeys(key).iter().any(|n| !["EnhancedStorageShell", "Offline Files", "SharingPrivate"].iter().any(|w| n.trim().eq_ignore_ascii_case(w)))
    })
}

pub fn subkeys(key: &str) -> Vec<String> {
    use windows::Win32::System::Registry::*;
    let w = fsys::wide(key);
    let mut out = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(w.as_ptr()), None, KEY_READ, &mut h).is_err() {
            return out;
        }
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut n = name.len() as u32;
            if RegEnumKeyExW(h, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..n as usize]));
        }
        let _ = RegCloseKey(h);
    }
    out
}

type Asked = (Vec<PathBuf>, mpsc::Sender<Vec<(PathBuf, i32)>>);

/// The handlers live in the thread that asked first, so that thread must never end.
fn through_thread(list: Vec<PathBuf>) -> Vec<(PathBuf, i32)> {
    static THREAD: OnceLock<std::sync::Mutex<mpsc::Sender<Asked>>> = OnceLock::new();
    let tx = THREAD.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Asked>();
        std::thread::spawn(move || unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            for (list, back) in rx {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                let _ = back.send(list.into_iter().map(|p| (overlay_of(&p), p)).map(|(o, p)| (p, o)).collect());
            }
        });
        std::sync::Mutex::new(tx)
    });
    let (back, got) = mpsc::channel();
    let _ = tx.lock().map(|t| t.send((list, back)));
    got.recv().unwrap_or_default()
}

/// Overlay index of a file, 0 for none. Windows gives it only together with an icon.
fn overlay_of(p: &Path) -> i32 {
    let w = fsys::wide(&p.to_string_lossy());
    let mut info = SHFILEINFOW::default();
    unsafe {
        let r = SHGetFileInfoW(PCWSTR(w.as_ptr()), Default::default(), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_SMALLICON | SHGFI_OVERLAYINDEX);
        if !info.hIcon.is_invalid() {
            let _ = DestroyIcon(info.hIcon);
        }
        if r == 0 { 0 } else { (info.iIcon as u32 >> 24) as i32 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The way TortoiseGit's marks come in too: Windows reports the arrow of a shortcut as an
    /// overlay, a plain file has none, and a file that is gone does not stop the rest.
    #[test]
    fn overlays_come_from_the_shell() {
        let d = std::env::temp_dir().join(format!("fm-overlay-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.url"), "[InternetShortcut]\r\nURL=https://example.com/\r\n").unwrap();
        std::fs::write(d.join("a.txt"), "x").unwrap();
        let got = through_thread(["a.txt", "gone.txt", "a.url"].map(|n| d.join(n)).to_vec());
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(got.iter().map(|x| x.1 > 0).collect::<Vec<_>>(), [false, false, true], "{got:?}");
        assert_eq!(Some(got[2].1), link_overlay());
    }
}
