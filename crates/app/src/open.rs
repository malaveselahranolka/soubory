//! Opening items: folders, shortcuts to folders, archives and disk images inside fm, everything
//! else with its program. What needs the disk to find out is found out off the UI thread.
use crate::app::{App, Loc};
use crate::fsys::wide;
use crate::shellns::ShellId;
use std::path::{Path, PathBuf};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Storage::{FileSystem::*, Vhd::*},
    System::{IO::DeviceIoControl, Ioctl::*},
    UI::Shell::{ASSOCF_NONE, ASSOCSTR_PROGID, AssocQueryStringW},
};
use windows::core::{PCWSTR, PWSTR};

/// Explorer's own limit above which it does not open a selection at once.
const MANY: usize = 15;

/// What opening an item means.
#[derive(Debug, PartialEq)]
enum What {
    /// It opens in fm.
    Place(Loc),
    File(PathBuf),
    /// An item only the shell knows: its default verb.
    Item(ShellId),
}

/// An item as the list has it; `resolve` finds out the rest.
enum Item {
    Known(What),
    /// A shortcut, an archive or a disk image: the disk or the registry says what it is.
    Ask(PathBuf),
}

/// Opens the entries `idx`: one here (or in a new tab), several folders each in its own tab and
/// several files together, so that a player gets one playlist.
pub fn items(app: &mut App, idx: &[usize], new_tab: bool) {
    if idx.len() > MANY && !app.offscreen && !crate::win::confirm(app, &format!("Opravdu otevřít {}?", crate::shell::items_text(idx.len()))) {
        return;
    }
    let items: Vec<Item> = idx.iter().filter_map(|&i| item(app, i)).collect();
    let tabs = new_tab || idx.len() > 1;
    if items.iter().all(|i| matches!(i, Item::Known(_))) {
        act(app, items.into_iter().map(resolve).collect(), tabs);
        return;
    }
    let (id, from) = (app.tab().id, app.tab().loc.clone());
    let mount = items.iter().any(|i| matches!(i, Item::Ask(p) if is_image(p)));
    if mount {
        app.note("Připojuje se obraz disku…");
    }
    crate::bg::run(
        app,
        move || items.into_iter().map(resolve).collect::<Vec<_>>(),
        move |app, what| {
            if mount {
                app.pass_note();
            }
            // The user went on in the meantime: programs still start, places no longer interest.
            // One opens in the pane it was asked for in, though the user may be in the other now.
            let (places, rest): (Vec<What>, Vec<What>) = what.into_iter().partition(|w| matches!(w, What::Place(_)));
            match crate::panes::still(app, id, &from) {
                Some(k) if !tabs => crate::panes::with_pane(app, k, |app| act(app, places, tabs)),
                Some(_) => act(app, places, tabs),
                None => {}
            }
            act(app, rest, tabs);
        },
    );
}

fn item(app: &App, i: usize) -> Option<Item> {
    let t = app.tab();
    let e = t.entries.get(i)?;
    // Deleted items only show their properties, folders too: that is their default verb.
    let bin = matches!(&t.loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id));
    if let Some(id) = e.shell.as_ref().filter(|_| bin) {
        return Some(Item::Known(What::Item(id.clone())));
    }
    if let Some(loc) = crate::shellns::loc_of(app, i) {
        return Some(Item::Known(What::Place(loc)));
    }
    if let (Some(id), None) = (&e.shell, &e.full) {
        return Some(Item::Known(What::Item(id.clone())));
    }
    let p = t.path_of(i);
    Some(if asks(&p) { Item::Ask(p) } else { Item::Known(What::File(p)) })
}

fn resolve(i: Item) -> What {
    match i {
        Item::Known(w) => w,
        Item::Ask(p) => place(&p).map_or(What::File(p), What::Place),
    }
}

/// Files that may open as a place: shortcuts, archives, disk images, libraries.
fn asks(p: &Path) -> bool {
    has_ext(p, &["lnk"]) || is_archive(p) || is_image(p) || has_ext(p, &["library-ms"])
}

/// Where a file leads when it opens in fm (a disk image is connected first). Waits for the disk.
pub fn place(p: &Path) -> Option<Loc> {
    if !asks(p) {
        None
    } else if has_ext(p, &["lnk"]) {
        linked(p).map(Loc::Folder)
    } else if crate::fsys::odd(p) {
        // (`shell::open_path` says why.)
        None
    } else if is_image(p) {
        mount(p).map(Loc::Folder)
    } else {
        as_folder(p)
    }
}

/// The folder a shortcut leads to, also when it was renamed or moved since (Windows does not know that
/// of a folder on a server). A disk that says nothing in time is waited for by the folder itself.
fn linked(p: &Path) -> Option<PathBuf> {
    let (dir, lnk) = (crate::shell::link_folder(p)?, p.to_path_buf());
    let to = dir.clone();
    // (A stick may have another letter now.)
    let now = move || if matches!(crate::droptarget::folder_there(&to), Ok(false) | Err(15)) { crate::shell::link_moved(&lnk).filter(|d| d.is_dir()) } else { None };
    if crate::fsys::hung(&dir) || crate::fsys::is_remote(&dir) { Some(dir) } else { crate::bg::within(crate::shell::DRAG_WAIT, now).flatten().or(Some(dir)) }
}

fn act(app: &mut App, what: Vec<What>, tabs: bool) {
    let mut files = Vec::new();
    for w in what {
        match w {
            What::Place(loc) if tabs => app.new_tab(loc),
            What::Place(loc) => app.go(loc),
            What::Item(id) => crate::shellns::launch(app.hwnd, id),
            What::File(p) => files.push(p),
        }
    }
    for g in together(files) {
        match &g[..] {
            [p] => crate::shell::open_path(app.hwnd, p),
            _ => crate::shell::open_together(app.hwnd, g),
        }
    }
}

/// Files of one folder and one type, which their program gets in one call.
fn together(files: Vec<PathBuf>) -> Vec<Vec<PathBuf>> {
    let mut out: Vec<Vec<PathBuf>> = Vec::new();
    let key = |p: &Path| (p.parent().map(Path::to_path_buf), p.extension().map(|x| x.to_ascii_lowercase()));
    for f in files {
        match out.iter_mut().find(|g| key(&g[0]) == key(&f)) {
            Some(g) => g.push(f),
            None => out.push(vec![f]),
        }
    }
    out
}

fn has_ext(p: &Path, exts: &[&str]) -> bool {
    p.extension().is_some_and(|x| exts.iter().any(|e| x.eq_ignore_ascii_case(e)))
}

/// The program that opens this type, by its ProgID (registry only: the file is not touched).
fn progid(p: &Path) -> String {
    let Some(x) = p.extension() else { return String::new() };
    let w = wide(&format!(".{}", x.to_string_lossy()));
    let mut buf = [0u16; 260];
    let mut n = buf.len() as u32;
    unsafe {
        if AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_PROGID, PCWSTR(w.as_ptr()), None, Some(PWSTR(buf.as_mut_ptr())), &mut n).is_err() {
            return String::new();
        }
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
}

/// An archive Windows shows as a folder, and which no other program (7-Zip…) opens by default.
pub fn is_archive(p: &Path) -> bool {
    archive_type(p) && ["CompressedFolder", "ArchiveFolder", "CABFolder"].contains(&progid(p).as_str())
}

/// By its name alone.
pub fn archive_type(p: &Path) -> bool {
    has_ext(p, &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "cab"])
}

fn is_image(p: &Path) -> bool {
    has_ext(p, &["iso", "img"]) && progid(p) == "Windows.IsoFile"
}

/// The shell's folder inside a file (an archive, a library), if it has one.
pub fn as_folder(p: &Path) -> Option<Loc> {
    let id = ShellId::parse(&p.to_string_lossy())?;
    if !crate::shellns::is_folder(&id) {
        return None;
    }
    // Its bar and path are there from the first frame.
    crate::shellns::learn(&id);
    Some(Loc::Shell { name: p.file_name().map_or_else(|| id.name(), |n| n.to_string_lossy().into_owned()), id })
}

/// "Procházet jako složku": an archive opens in fm whatever program its type belongs to.
pub fn browse(app: &mut App, p: PathBuf) {
    if let Some(why) = crate::shell::ops::no_use(std::slice::from_ref(&p)) {
        return app.fail(&why);
    }
    let (id, from) = (app.tab().id, app.tab().loc.clone());
    crate::bg::run(
        app,
        move || as_folder(&p),
        move |app, loc| match loc {
            Some(l) => {
                if let Some(k) = crate::panes::still(app, id, &from) {
                    crate::panes::with_pane(app, k, |app| app.go(l));
                }
            }
            None => app.fail("Windows tento archiv neumí otevřít jako složku."),
        },
    );
}

const ISO: VIRTUAL_STORAGE_TYPE = VIRTUAL_STORAGE_TYPE { DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO, VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT };

/// Connects a disk image as a drive (or finds the one it already is); its root. Not through the
/// shell's `mount` verb, which opens a window of its own.
pub fn mount(p: &Path) -> Option<PathBuf> {
    let w = wide(&p.to_string_lossy());
    unsafe {
        let mut h = HANDLE::default();
        if OpenVirtualDisk(&ISO, PCWSTR(w.as_ptr()), VIRTUAL_DISK_ACCESS_ATTACH_RO | VIRTUAL_DISK_ACCESS_GET_INFO, OPEN_VIRTUAL_DISK_FLAG_NONE, None, &mut h).is_err() {
            return None;
        }
        // Connected already: Windows would connect it a second time.
        let mut number = cd_number(h);
        if number.is_none() {
            let flags = ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME;
            let _ = AttachVirtualDisk(h, None, flags, 0, None, None);
            number = cd_number(h);
        }
        let _ = CloseHandle(h);
        let number = number?;
        // Its letter comes a moment later.
        for _ in 0..50 {
            if let Some(root) = cd_drive(number) {
                return Some(root);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        None
    }
}

/// The number of the CD drive an open disk image is connected as.
unsafe fn cd_number(h: HANDLE) -> Option<u32> {
    let mut buf = [0u16; 260];
    let mut n = std::mem::size_of_val(&buf) as u32;
    unsafe { GetVirtualDiskPhysicalPath(h, &mut n, PWSTR(buf.as_mut_ptr())) }.ok().ok()?;
    // "\\.\CDROM1"
    crate::fsys::from_wide(&buf).to_uppercase().strip_prefix(r"\\.\CDROM")?.parse().ok()
}

/// Takes a disk image out of CD drive number `number`; its file is free again. False when it is not
/// in that one: it may be connected twice.
pub fn unmount(p: &Path, number: u32) -> bool {
    let w = wide(&p.to_string_lossy());
    unsafe {
        let mut h = HANDLE::default();
        if OpenVirtualDisk(&ISO, PCWSTR(w.as_ptr()), VIRTUAL_DISK_ACCESS_DETACH | VIRTUAL_DISK_ACCESS_GET_INFO, OPEN_VIRTUAL_DISK_FLAG_NONE, None, &mut h).is_err() {
            return false;
        }
        let ok = cd_number(h) == Some(number) && DetachVirtualDisk(h, DETACH_VIRTUAL_DISK_FLAG_NONE, 0).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

/// The root of CD drive number `number`.
fn cd_drive(number: u32) -> Option<PathBuf> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26).filter(|k| mask & (1 << k) != 0).map(|k| (b'A' + k as u8) as char).find_map(|c| unsafe {
        let root = wide(&format!("{c}:\\"));
        if GetDriveTypeW(PCWSTR(root.as_ptr())) != 5 {
            return None; // not DRIVE_CDROM
        }
        let w = wide(&format!(r"\\.\{c}:"));
        let h = CreateFileW(PCWSTR(w.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let mut d = STORAGE_DEVICE_NUMBER::default();
        let mut got = 0;
        let ok = DeviceIoControl(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, 0, Some(&mut d as *mut _ as *mut _), std::mem::size_of_val(&d) as u32, Some(&mut got), None).is_ok();
        let _ = CloseHandle(h);
        (ok && d.DeviceNumber == number).then(|| PathBuf::from(format!("{c}:\\")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_of_one_kind_open_together() {
        let v = |s: &[&str]| s.iter().map(PathBuf::from).collect::<Vec<_>>();
        let g = together(v(&[r"C:\a\1.mp3", r"C:\a\x.txt", r"C:\a\2.MP3", r"C:\b\3.mp3"]));
        assert_eq!(g, [v(&[r"C:\a\1.mp3", r"C:\a\2.MP3"]), v(&[r"C:\a\x.txt"]), v(&[r"C:\b\3.mp3"])]);
    }

    #[test]
    fn a_zip_is_a_folder_of_the_shell() {
        let d = std::env::temp_dir().join(format!("fm-zip-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // An empty archive: the end record alone.
        let z = d.join("a.zip");
        std::fs::write(&z, [&b"PK\x05\x06"[..], &[0; 18]].concat()).unwrap();
        std::fs::write(d.join("b.txt"), "x").unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = windows::Win32::System::Ole::OleInitialize(None);
                let Some(Loc::Shell { id, name }) = as_folder(&d.join("a.zip")) else { panic!("not a folder") };
                assert_eq!(name, "a.zip");
                assert_eq!(crate::shellns::up_of(&id), Loc::Folder(d.clone()));
                assert!(as_folder(&d.join("b.txt")).is_none());
                assert!(as_folder(&d.join("není.zip")).is_none());
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
