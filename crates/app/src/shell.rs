//! Shell integration: open, context menus (Explorer's own, with every extension), verbs,
//! IFileOperation delete, rename, new folder, properties, drag out, Recents.
use crate::app::{App, Loc, View};
use crate::fsys::{self, Entry, wide};
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::c_void,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{
            Com::*,
            DataExchange::*,
            Memory::*,
            Ole::*,
        },
        UI::{
            Input::KeyboardAndMouse::GetKeyState,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::*,
};

mod clip;
mod fileops;
mod ids;
mod lockers;
mod menus;
pub mod ops;
pub use clip::*;
pub use fileops::*;
pub use ids::*;
pub use menus::*;

const CLSID_NEW_MENU: GUID = GUID::from_u128(0xD969A300_E7FF_11d0_A93B_00A0C90F2719);
const NEW_FIRST: u32 = 1;
const NEW_LAST: u32 = 0x0FFF;
const SHELL_FIRST: u32 = 0x1000;
const SHELL_LAST: u32 = 0x7FFF;
const OWN: u32 = 0x8000;
const CMIC_MASK_UNICODE: u32 = 0x4000;
const CMIC_MASK_ASYNCOK: u32 = 0x0010_0000;

// Our own menu command ids (OWN + n).
pub(crate) const C_QUICKLOOK: u32 = OWN + 1;
pub(crate) const C_NEW_TAB: u32 = OWN + 2;
pub(crate) const C_COPY_PATH: u32 = OWN + 3;
pub(crate) const C_FAVORITE: u32 = OWN + 4;
pub(crate) const C_NEW_FOLDER: u32 = OWN + 5;
pub(crate) const C_PASTE: u32 = OWN + 6;
pub(crate) const C_TERMINAL: u32 = OWN + 7;
pub(crate) const C_PROPS: u32 = OWN + 8;
pub(crate) const C_HIDDEN: u32 = OWN + 9;
pub(crate) const C_FOLDERS_FIRST: u32 = OWN + 10;
pub(crate) const C_PREVIEW: u32 = OWN + 11;
pub(crate) const C_SIDEBAR: u32 = OWN + 12;
pub(crate) const C_GOTO: u32 = OWN + 13;
pub(crate) const C_NEW_WINDOW: u32 = OWN + 14;
pub(crate) const C_EXPLORER: u32 = OWN + 15;
pub(crate) const C_VIEW0: u32 = OWN + 20; // +0..4: icons, list, columns, gallery, tiles
pub(crate) const C_SORT0: u32 = OWN + 30; // +0..4
pub(crate) const C_TAG0: u32 = OWN + 40; // +0..6
pub(crate) const C_TAG_CLEAR: u32 = OWN + 47;
pub(crate) const C_OPEN: u32 = OWN + 50;
pub(crate) const C_REMOVE_FAV: u32 = OWN + 51;
pub(crate) const C_EJECT: u32 = OWN + 52;
pub(crate) const C_DUPLICATE: u32 = OWN + 53;
pub(crate) const C_NEW_FOLDER_WITH: u32 = OWN + 54;
pub(crate) const C_SELECT_ALL: u32 = OWN + 55;
pub(crate) const C_REFRESH: u32 = OWN + 56;
pub(crate) const C_MAP_DRIVE: u32 = OWN + 57;
pub(crate) const C_UNMAP_DRIVE: u32 = OWN + 58;
pub(crate) const C_SAVE_SEARCH: u32 = OWN + 59;
pub(crate) const C_REMOVE_SEARCH: u32 = OWN + 60;
pub(crate) const C_GROUP0: u32 = OWN + 61; // +0..6, groups::KEYS order
pub(crate) const C_SETTINGS: u32 = OWN + 68;
pub(crate) const C_WHO_USES: u32 = OWN + 70;

thread_local! {
    /// Context menus that are being tracked; their owner-draw/init messages are forwarded.
    static ACTIVE: RefCell<Vec<IContextMenu>> = const { RefCell::new(Vec::new()) };
    /// Recent-folder shortcuts read before: path -> (the .lnk's write time, its target). Reading
    /// hundreds of .lnk files is what made Recents slow; Windows rewrites one when it changes.
    static LINKS: RefCell<std::collections::HashMap<PathBuf, (u64, Option<PathBuf>)>> = RefCell::default();
}

/// Forwards menu messages (icons, lazy "Send to"/"New" submenus) to the shell while a menu is open.
pub fn menu_message(_hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(
        msg,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        return None;
    }
    ACTIVE.with(|a| {
        for cm in a.borrow().iter() {
            unsafe {
                if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                    let mut r = LRESULT(0);
                    if cm3
                        .HandleMenuMsg2(msg, wparam, lparam, Some(&mut r))
                        .is_ok()
                        && msg != WM_INITMENUPOPUP
                    {
                        return Some(r);
                    }
                } else if let Ok(cm2) = cm.cast::<IContextMenu2>() {
                    let _ = cm2.HandleMenuMsg(msg, wparam, lparam);
                }
            }
        }
        if msg == WM_INITMENUPOPUP {
            Some(LRESULT(0))
        } else {
            None
        }
    })
}

fn folder_shellfolder(dir: &Path) -> Option<IShellFolder> {
    let p = pidl(dir)?;
    unsafe { SHBindToObject(None, p.0, None).ok() }
}

/// The folder's own drop target.
pub fn folder_target(hwnd: HWND, dir: &Path) -> Option<IDropTarget> {
    unsafe { folder_shellfolder(dir)?.CreateViewObject(hwnd).ok() }
}

fn background_cm(hwnd: HWND, dir: &Path) -> Option<IContextMenu> {
    let f = folder_shellfolder(dir)?;
    unsafe { f.CreateViewObject(hwnd).ok() }
}

fn new_menu(dir: &Path) -> Option<IContextMenu> {
    unsafe {
        let p = pidl(dir)?;
        let cm: IContextMenu =
            CoCreateInstance(&CLSID_NEW_MENU, None, CLSCTX_INPROC_SERVER).ok()?;
        cm.cast::<IShellExtInit>()
            .ok()?
            .Initialize(Some(p.0), None, None)
            .ok()?;
        Some(cm)
    }
}

pub(crate) fn append(m: HMENU, id: u32, text: &str, checked: bool, enabled: bool) {
    let w = wide(text);
    let mut flags = MF_STRING;
    if checked {
        flags |= MF_CHECKED;
    }
    if !enabled {
        flags |= MF_GRAYED;
    }
    unsafe {
        let _ = AppendMenuW(m, flags, id as usize, PCWSTR(w.as_ptr()));
    }
}

fn sep(m: HMENU) {
    unsafe {
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    }
}

fn submenu(m: HMENU, text: &str) -> HMENU {
    unsafe {
        let s = CreatePopupMenu().unwrap_or_default();
        let w = wide(text);
        let _ = AppendMenuW(m, MF_POPUP, s.0 as usize, PCWSTR(w.as_ptr()));
        s
    }
}

pub(crate) fn track(app: &App, m: HMENU, pt: POINT) -> u32 {
    track_aligned(app, m, pt, TPM_TOPALIGN)
}

/// `track` with the menu's vertical alignment to `pt` (TPM_BOTTOMALIGN: above it).
fn track_aligned(app: &App, m: HMENU, pt: POINT, align: TRACK_POPUP_MENU_FLAGS) -> u32 {
    unsafe {
        let _ = SetForegroundWindow(app.hwnd);
        let r = TrackPopupMenuEx(
            m,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | align).0,
            pt.x,
            pt.y,
            app.hwnd,
            None,
        );
        let _ = PostMessageW(Some(app.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        r.0 as u32
    }
}

/// A menu of plain choices (label, checked) at `pt`: the picked one's index.
pub fn pick_menu(app: &App, items: &[(String, bool)], pt: POINT) -> Option<usize> {
    unsafe {
        let m = CreatePopupMenu().ok()?;
        for (i, (label, on)) in items.iter().enumerate() {
            append(m, i as u32 + 1, &label.replace('&', "&&"), *on, true);
        }
        let k = track(app, m, pt);
        let _ = DestroyMenu(m);
        (k as usize).checked_sub(1)
    }
}

pub(crate) fn verb_of(cm: &IContextMenu, offset: u32) -> String {
    let mut buf = [0u16; 128];
    unsafe {
        if cm
            .GetCommandString(
                offset as usize,
                GCS_VERBW,
                None,
                PSTR(buf.as_mut_ptr() as *mut u8),
                buf.len() as u32,
            )
            .is_ok()
        {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
            return String::from_utf16_lossy(&buf[..n]);
        }
    }
    String::new()
}

pub(crate) fn invoke(cm: &IContextMenu, hwnd: HWND, offset: u32, dir: Option<&Path>, pt: Option<POINT>) {
    let dir_w = dir.map(|d| wide(&d.to_string_lossy()));
    let dir_a: Option<Vec<u8>> = dir.map(|d| d.to_string_lossy().bytes().chain([0]).collect());
    let mut info = CMINVOKECOMMANDINFOEX {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE | CMIC_MASK_ASYNCOK,
        hwnd,
        lpVerb: PCSTR(offset as usize as *const u8),
        lpVerbW: PCWSTR(offset as usize as *const u16),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let (Some(w), Some(a)) = (&dir_w, &dir_a) {
        info.lpDirectoryW = PCWSTR(w.as_ptr());
        info.lpDirectory = PCSTR(a.as_ptr());
    }
    if let Some(p) = pt {
        info.fMask |= CMIC_MASK_PTINVOKE;
        info.ptInvoke = p;
    }
    if unsafe { GetKeyState(0x11) } < 0 {
        info.fMask |= CMIC_MASK_CONTROL_DOWN;
    }
    if unsafe { GetKeyState(0x10) } < 0 {
        info.fMask |= CMIC_MASK_SHIFT_DOWN;
    }
    unsafe {
        let _ =
            cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO);
    }
}

pub fn invoke_verb(cm: &IContextMenu, hwnd: HWND, verb: &str) -> bool {
    let a: Vec<u8> = verb.bytes().chain([0]).collect();
    let w = wide(verb);
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE,
        hwnd,
        lpVerb: PCSTR(a.as_ptr()),
        lpVerbW: PCWSTR(w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO)
            .is_ok()
    }
}

pub(crate) fn with_active<R>(cms: &[&IContextMenu], f: impl FnOnce() -> R) -> R {
    ACTIVE.with(|a| a.borrow_mut().extend(cms.iter().map(|c| (*c).clone())));
    let r = f();
    ACTIVE.with(|a| a.borrow_mut().clear());
    r
}

// ---- public commands ---------------------------------------------------------------------------------------

pub fn open_path(hwnd: HWND, path: &Path) {
    let w = wide(&path.to_string_lossy());
    let dir = path.parent().map(|d| wide(&d.to_string_lossy()));
    unsafe {
        ShellExecuteW(
            Some(hwnd),
            PCWSTR::null(),
            PCWSTR(w.as_ptr()),
            PCWSTR::null(),
            dir.as_ref()
                .map(|d| PCWSTR(d.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            SW_SHOWNORMAL,
        );
    }
}

pub fn properties(app: &mut App) {
    let paths = app.tab().selected_paths();
    match paths.len() {
        0 => {
            if let Some(d) = app.tab().loc.folder() {
                show_properties(app.hwnd, d);
            }
        }
        1 => show_properties(app.hwnd, &paths[0]),
        n => {
            let found = ids(&paths);
            if let Some(d) = found.data_object(app.hwnd) {
                let _ = unsafe { SHMultiFileProperties(&d, 0) };
            }
            note_missing(app, &found, n);
        }
    }
}

/// Says when some of the selected items are gone (the rest was used). False when all are.
fn note_missing(app: &mut App, found: &Ids, asked: usize) -> bool {
    if found.count() == 0 {
        app.note("Vybrané položky tu už nejsou.");
    } else if !found.missing.is_empty() {
        app.note(&format!("Použito {} z {asked}, ostatní tu už nejsou.", ops::items(found.count())));
    }
    found.count() > 0
}

fn show_properties(hwnd: HWND, p: &Path) {
    let w = wide(&p.to_string_lossy());
    unsafe {
        let _ = SHObjectProperties(
            Some(hwnd),
            SHOP_FILEPATH,
            PCWSTR(w.as_ptr()),
            PCWSTR::null(),
        );
    }
}

/// Copy ("copy") or cut ("cut") the selection, wherever its items live.
pub fn verb_on_selection(app: &mut App, verb: &str) {
    let paths = app.tab().selected_paths();
    if paths.is_empty() || app.offscreen {
        return;
    }
    let found = ids(&paths);
    let cut = verb == "cut";
    let ok = put(app.hwnd, &found, cut);
    if ok {
        app.note(if cut { "Vyjmuto — vložte klávesami Ctrl+V" } else { "Zkopírováno do schránky" });
    } else if found.count() > 0 {
        app.note("Schránku teď používá jiný program. Zkuste to znovu.");
    }
    if !ok || !found.missing.is_empty() {
        note_missing(app, &found, paths.len());
    }
}

/// The menu's own commands that fm does itself, so that they are undoable and take items from
/// any folder. False: the shell's.
fn own_verb(app: &mut App, verb: &str, paths: &[PathBuf]) -> bool {
    match verb.to_ascii_lowercase().as_str() {
        v @ ("copy" | "cut") => verb_on_selection(app, v),
        "link" => {
            let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else { return false };
            make_links(app.hwnd, paths.to_vec(), dir.clone(), Box::new(select_made(dir, std::time::Instant::now())));
        }
        "paste" => paste_into(app, paths.first().cloned()),
        "properties" => properties(app),
        _ => return false,
    }
    true
}

/// A menu command that the shell or an extension carries out may have changed files (Send to,
/// an archiver's Extract, the bin's Restore): Ctrl+Z must say so instead of reaching past it.
pub(crate) fn left_to_windows(verb: &str) {
    const ONLY_SHOWS: [&str; 13] = ["open", "explore", "edit", "print", "runas", "find", "properties", "play", "preview", "pin", "unpin", "windows.", "copyaspath"];
    let v = verb.to_ascii_lowercase();
    if !ONLY_SHOWS.iter().any(|o| v.starts_with(o)) {
        crate::undo::barrier("příkaz z nabídky");
    }
}

/// Puts one of the shell's drop effect formats (preferred, performed…) into a data object.
pub(crate) fn set_effect(d: &IDataObject, format: PCWSTR, effect: DROPEFFECT) -> bool {
    set_data(d, format, &effect.0)
}

/// Puts a plain value into a data object under a registered format.
pub(crate) fn set_data<T: Copy>(d: &IDataObject, format: PCWSTR, value: &T) -> bool {
    unsafe {
        let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<T>()) else { return false };
        let p = GlobalLock(h) as *mut T;
        if p.is_null() {
            return false;
        }
        p.write_unaligned(*value);
        let _ = GlobalUnlock(h);
        let f = effect_format(format);
        let m = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: h }, ..Default::default() };
        if d.SetData(&f, &m, true).is_err() {
            let _ = GlobalFree(Some(h));
            return false;
        }
        true
    }
}

pub(crate) fn effect_format(format: PCWSTR) -> FORMATETC {
    FORMATETC {
        cfFormat: unsafe { RegisterClipboardFormatW(format) } as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// The value of one of the shell's drop effect formats in a data object.
pub(crate) fn effect_of(d: &IDataObject, format: PCWSTR) -> Option<DROPEFFECT> {
    unsafe {
        let mut m = d.GetData(&effect_format(format)).ok()?;
        let p = GlobalLock(m.u.hGlobal) as *const u32;
        let v = (!p.is_null()).then(|| DROPEFFECT(*p));
        let _ = GlobalUnlock(m.u.hGlobal);
        ReleaseStgMedium(&mut m);
        v
    }
}

pub fn open_terminal(app: &mut App) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return;
    };
    let ok = std::process::Command::new("wt.exe")
        .args(["-d", &dir.to_string_lossy()])
        .spawn()
        .is_ok();
    if !ok {
        let _ = std::process::Command::new("powershell.exe")
            .current_dir(&dir)
            .spawn();
    }
}

/// A tag location lists what carries the tag, so it reloads; elsewhere only the dots change.
/// Tags live in one store for all windows: every window showing a tag place or grouped by tags
/// lists again (background tabs do it when shown).
pub fn tags_changed(app: &mut App) {
    if crate::tags::failed() {
        app.note("Štítky se teď nepodařilo uložit. Zkuste to za chvíli.");
    }
    fn refresh(a: &mut App) {
        // Hidden tabs list again when shown.
        let cur = a.cur;
        for (k, t) in a.tabs.iter_mut().enumerate() {
            if k != cur && (matches!(t.loc, Loc::Tag(_)) || t.group == crate::groups::GroupKey::Tags) {
                t.stale = true;
            }
        }
        if matches!(a.tab().loc, Loc::Tag(_)) || a.groups_by_tags() {
            a.reload(None);
        }
        a.invalidate();
    }
    refresh(app);
    crate::win::for_each_other_app(app.hwnd, refresh);
}

/// Drag the selection out (to Explorer, a browser, the desktop…) with the shell's own data object.
pub fn drag_out(app: &mut App, i: usize) {
    if !app.tab().sel.is(i) {
        app.tab_mut().sel.select_only(i);
    }
    let paths = app.tab().selected_paths();
    let found = ids(&paths);
    if !found.missing.is_empty() {
        note_missing(app, &found, paths.len());
    }
    let Some(dobj) = found.data_object(app.hwnd) else {
        app.pressed = crate::app::Hit::None;
        return;
    };
    unsafe {
        app.drag = crate::app::Drag::Out;
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        let _ = SHDoDragDrop(
            Some(app.hwnd),
            &dobj,
            None,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        );
    }
    app.drag = crate::app::Drag::None;
    app.pressed = crate::app::Hit::None;
    app.invalidate();
}

pub fn timer(_app: &mut App, _id: usize) {}

/// The folder a shortcut points to: Explorer opens it in the same window (a folder verb would
/// start a new one). Not resolved (no search for a moved target), only read.
pub fn link_folder(lnk: &Path) -> Option<PathBuf> {
    link_target(lnk).filter(|p| p.is_dir())
}

/// The file system path a shortcut (`.lnk`) points to, read as link_folder reads it.
pub fn link_target(lnk: &Path) -> Option<PathBuf> {
    if !lnk.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
        return None;
    }
    unsafe {
        let sl = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = wide(&lnk.to_string_lossy());
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        sl.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
}

// ---- Recents -------------------------------------------------------------------------------------------------

/// Recently opened files from Windows' Recent folder, newest first. Folders are left out (Finder).
pub fn recent_items(limit: usize) -> Vec<Entry> {
    let Some(dir) = fsys::known_folder(&FOLDERID_Recent) else {
        return Vec::new();
    };
    let mut links: Vec<(u64, PathBuf)> = fsys::list_dir(&dir, true)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.name.to_lowercase().ends_with(".lnk"))
        .map(|e| (e.modified, dir.join(&e.name)))
        .collect();
    links.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut reader: Option<(IShellLinkW, IPersistFile)> = None;
    unsafe {
        for (opened, lnk) in links {
            if out.len() >= limit {
                break;
            }
            let cached = LINKS.with(|c| c.borrow().get(&lnk).filter(|(m, _)| *m == opened).map(|(_, t)| t.clone()));
            let target = match cached {
                Some(t) => t,
                None => {
                    if reader.is_none() {
                        let Ok(sl) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else {
                            return out;
                        };
                        let Ok(pf) = sl.cast::<IPersistFile>() else {
                            return out;
                        };
                        reader = Some((sl, pf));
                    }
                    let (sl, pf) = reader.as_ref().unwrap();
                    let w = wide(&lnk.to_string_lossy());
                    let mut buf = [0u16; 1024];
                    let t = (pf.Load(PCWSTR(w.as_ptr()), STGM_READ).is_ok()
                        && sl.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).is_ok())
                    .then(|| buf.iter().position(|&c| c == 0).unwrap_or(0))
                    .filter(|&n| n > 0)
                    .map(|n| PathBuf::from(String::from_utf16_lossy(&buf[..n])));
                    LINKS.with(|c| c.borrow_mut().insert(lnk.clone(), (opened, t.clone())));
                    t
                }
            };
            let Some(target) = target else {
                continue;
            };
            if !seen.insert(target.to_string_lossy().to_lowercase()) || fsys::hung(&target) {
                continue;
            }
            let tw = wide(&target.to_string_lossy());
            let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
            if GetFileAttributesExW(
                PCWSTR(tw.as_ptr()),
                GetFileExInfoStandard,
                (&mut data as *mut WIN32_FILE_ATTRIBUTE_DATA).cast(),
            )
            .is_err()
            {
                continue;
            }
            if data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                continue;
            }
            let _ = opened;
            out.push(Entry {
                name: target
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                is_dir: false,
                size: ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64,
                modified: ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                    | data.ftLastWriteTime.dwLowDateTime as u64,
                created: ((data.ftCreationTime.dwHighDateTime as u64) << 32)
                    | data.ftCreationTime.dwLowDateTime as u64,
                attrs: data.dwFileAttributes,
                full: Some(target),
                shell: None,
                origin: None,
                sized: false,
            });
        }
    }
    out
}

pub fn names(dir: &Path) -> HashSet<String> {
    fsys::list_dir(dir, true)
        .map(|v| v.into_iter().map(|e| e.name.to_lowercase()).collect())
        .unwrap_or_default()
}

pub fn created_since(dir: &Path, before: &HashSet<String>) -> Option<String> {
    fsys::list_dir(dir, true)
        .ok()?
        .into_iter()
        .filter(|e| !before.contains(&e.name.to_lowercase()))
        .max_by_key(|e| e.created)
        .map(|e| e.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subfolders_lists_only_visible_folders() {
        let d = std::env::temp_dir().join(format!("fm-subfolders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["Beta", "alfa", "Skrytá"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        std::fs::write(d.join("soubor.txt"), "x").unwrap();
        let w = wide(&d.join("Skrytá").to_string_lossy());
        unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap() };
        let names = |hidden| {
            let mut v: Vec<String> = subfolders(&d, hidden).into_iter().map(|(n, _)| n).collect();
            v.sort();
            v
        };
        assert_eq!(names(false), ["Beta", "alfa"]);
        assert_eq!(names(true), ["Beta", "Skrytá", "alfa"]);
        assert!(subfolders(&d.join("chybí"), true).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
