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
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::*,
};

mod fileops;
mod host;
#[cfg(debug_assertions)]
pub(crate) mod menudev;
mod menus;
mod places;
pub(crate) mod site;
pub use fileops::*;
pub use menus::*;
pub use places::*;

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
const C_LATE: u32 = OWN + 125; // +0..2: rows standing in for a part of the shell's menu
const C_CUT: u32 = OWN + 128;
const C_COPY: u32 = OWN + 129;
const C_RENAME: u32 = OWN + 130;
const C_DELETE: u32 = OWN + 131;
pub(crate) const C_OPEN_WINDOW: u32 = OWN + 132;
pub(crate) const C_REVEAL: u32 = OWN + 133;
const C_FORGET: u32 = OWN + 134;
const C_CLEAR_RECENT: u32 = OWN + 135;
pub(crate) const C_EMPTY_BIN: u32 = OWN + 136;
const C_RESTORE: u32 = OWN + 137;
const C_UNPACK: u32 = OWN + 138;
pub(crate) const C_PACK: u32 = OWN + 139;
const C_BROWSE: u32 = OWN + 140;
const C_DISCONNECT: u32 = OWN + 141;
const C_SHARE: u32 = OWN + 145;
const C_TAB_CLOSE: u32 = OWN + 142;
const C_TAB_OTHERS: u32 = OWN + 143;
const C_TAB_RIGHT: u32 = OWN + 144;

thread_local! {
    /// Recent-folder shortcuts read before: path -> (the .lnk's write time, its target). Reading
    /// hundreds of .lnk files is what made Recents slow; Windows rewrites one when it changes.
    static LINKS: RefCell<std::collections::HashMap<PathBuf, (u64, Option<PathBuf>)>> = RefCell::default();
}

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) };
    }
}

fn pidl(p: &Path) -> Option<Pidl> {
    let w = wide(&p.to_string_lossy());
    let mut out: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut out, 0, None).ok()? };
    Some(Pidl(out))
}

/// Parent IShellFolder plus child ids for items that share the first item's parent.
fn parent_and_children(
    paths: &[PathBuf],
) -> Option<(IShellFolder, Vec<Pidl>, Vec<*const ITEMIDLIST>)> {
    let mut owned = Vec::new();
    let mut children = Vec::new();
    let mut folder: Option<IShellFolder> = None;
    let first_parent = paths.first()?.parent().map(Path::to_path_buf);
    for p in paths {
        if p.parent().map(Path::to_path_buf) != first_parent {
            continue;
        }
        let full = pidl(p)?;
        unsafe {
            let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
            let f: IShellFolder = SHBindToParent(
                full.0,
                Some(&mut child as *mut *mut ITEMIDLIST as *mut *mut ITEMIDLIST),
            )
            .ok()?;
            children.push(child as *const ITEMIDLIST);
            if folder.is_none() {
                folder = Some(f);
            }
        }
        owned.push(full); // child points inside `full`
    }
    Some((folder?, owned, children))
}

fn item_cm(hwnd: HWND, paths: &[PathBuf]) -> Option<IContextMenu> {
    let (folder, _owned, children) = parent_and_children(paths)?;
    unsafe { folder.GetUIObjectOf(hwnd, &children, None).ok() }
}

fn folder_shellfolder(dir: &Path) -> Option<IShellFolder> {
    let p = pidl(dir)?;
    unsafe { SHBindToObject(None, p.0, None).ok() }
}

fn background_cm(hwnd: HWND, dir: &Path) -> Option<IContextMenu> {
    let f = folder_shellfolder(dir)?;
    let cm = unsafe { f.CreateViewObject(hwnd).ok()? };
    site::set(&cm, &f);
    Some(cm)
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
        #[cfg(debug_assertions)]
        menudev::before(m);
        let r = TrackPopupMenuEx(
            m,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | align).0,
            pt.x,
            pt.y,
            app.hwnd,
            None,
        );
        let _ = PostMessageW(Some(app.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        #[cfg(debug_assertions)]
        return menudev::after(r.0 as u32);
        #[cfg(not(debug_assertions))]
        return r.0 as u32;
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

fn verb_of(cm: &IContextMenu, offset: u32) -> String {
    let mut buf = [0u16; 260];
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

fn invoke_with(cm: &IContextMenu, hwnd: HWND, offset: u32, dir: Option<&Path>, pt: Option<POINT>, (ctrl, shift): (bool, bool)) {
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
    if ctrl {
        info.fMask |= CMIC_MASK_CONTROL_DOWN;
    }
    if shift {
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

/// Runs `verb` of `cm` without showing the menu: extensions learn their verbs from being asked
/// for their entries first.
pub(crate) fn invoke_named(cm: &IContextMenu, owner: HWND, verb: &str) -> bool {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return false };
        let _ = cm.QueryContextMenu(m, 0, SHELL_FIRST, SHELL_LAST, CMF_NORMAL);
        let ok = invoke_verb(cm, owner, verb);
        let _ = DestroyMenu(m);
        ok
    }
}

/// Runs `f` on the thread of the shell's menus.
pub(crate) fn on_menu_thread(f: impl FnOnce(HWND) + Send + 'static) {
    host::run(f);
}

// ---- public commands ---------------------------------------------------------------------------------------

/// Opens a file with its program, on a thread of its own: the disk, a cloud download or the
/// program's start may take long. Windows itself says what went wrong. A second call for a file
/// that is still being opened does nothing.
pub fn open_path(hwnd: HWND, path: &Path) {
    static OPENING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    {
        let mut v = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        if v.iter().any(|p| p == path) {
            return;
        }
        v.push(path.to_path_buf());
    }
    let (path, owner, op) = (path.to_path_buf(), hwnd.0 as isize, crate::win::OpGuard::new());
    std::thread::spawn(move || unsafe {
        let _op = op;
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        // The program started may come to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let w = wide(&path.to_string_lossy());
        let dir = path.parent().map(|d| wide(&d.to_string_lossy()));
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            hwnd: HWND(owner as *mut c_void),
            lpFile: PCWSTR(w.as_ptr()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut sei);
        OPENING.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| *p != path);
        CoUninitialize();
    });
}

/// Several files of one type at once, through the default command of their menu: a player gets
/// them as one playlist.
pub fn open_together(hwnd: HWND, paths: Vec<PathBuf>) {
    let owner = hwnd.0 as isize;
    host::run(move |own| unsafe {
        let Some(cm) = item_cm(own, &paths) else { return };
        let Ok(m) = CreatePopupMenu() else { return };
        if cm.QueryContextMenu(m, 0, SHELL_FIRST, SHELL_LAST, CMF_DEFAULTONLY).is_ok() {
            let id = GetMenuDefaultItem(m, 0, GMDI_USEDISABLED);
            if (SHELL_FIRST..=SHELL_LAST).contains(&id) {
                invoke_with(&cm, HWND(owner as *mut c_void), id - SHELL_FIRST, paths[0].parent(), None, (false, false));
            }
        }
        let _ = DestroyMenu(m);
    });
}

pub(crate) const HUNG: &str = "Jednotka neodpovídá. Odpojte ji a zkuste ji připojit znovu.";

pub fn properties(app: &mut App) {
    if crate::shellns::command(app, "properties") {
        return;
    }
    let paths = app.tab().selected_paths();
    if paths.iter().any(|p| fsys::hung(p)) {
        app.note(HUNG);
        return;
    }
    match paths.len() {
        0 => {
            if let Some(d) = app.tab().loc.folder() {
                show_properties(app.hwnd, d);
            }
        }
        1 => show_properties(app.hwnd, &paths[0]),
        _ => host::run(move |hwnd| unsafe {
            if let Some(d) = data_object(hwnd, &paths) {
                let _ = SHMultiFileProperties(&d, 0);
            }
        }),
    }
}

/// On the menus' thread: pages of installed programs load with it.
fn show_properties(hwnd: HWND, p: &Path) {
    let (w, owner) = (wide(&p.to_string_lossy()), hwnd.0 as isize);
    host::run(move |_| unsafe {
        let _ = SHObjectProperties(Some(HWND(owner as *mut c_void)), SHOP_FILEPATH, PCWSTR(w.as_ptr()), PCWSTR::null());
    });
}

/// "copy" or "cut" for the selection.
pub fn verb_on_selection(app: &mut App, verb: &'static str) {
    if crate::shellns::command(app, verb) {
        return;
    }
    let paths = app.tab().selected_paths();
    if paths.is_empty() {
        return;
    }
    if paths.iter().any(|p| fsys::hung(p)) {
        app.note(HUNG);
        return;
    }
    if let Some(cm) = item_cm(app.hwnd, &paths) {
        unsafe {
            if let Ok(m) = CreatePopupMenu() {
                let _ = cm.QueryContextMenu(m, 0, SHELL_FIRST, SHELL_LAST, CMF_NORMAL);
                invoke_verb(&cm, app.hwnd, verb);
                let _ = DestroyMenu(m);
            }
        }
        app.note(match verb {
            "copy" => "Zkopírováno do schránky",
            "cut" => "Vyjmuto — vložte klávesami Ctrl+V",
            _ => "",
        });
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

/// Drag the selection out (to Explorer, a browser, the desktop…) with the shell's own data object.
/// A tag location lists what carries the tag, so it reloads; elsewhere only the dots change.
/// Tags live in one store for all windows: every window showing a tag place or grouped by tags
/// lists again (background tabs do it when shown).
pub fn tags_changed(app: &mut App) {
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

/// The shell's drop target for dropping onto `path` (into a folder or drive, onto an app or a .zip).
pub fn drop_target(hwnd: HWND, path: &Path) -> Option<IDropTarget> {
    let (folder, _owned, children) = parent_and_children(&[path.to_path_buf()])?;
    unsafe { folder.GetUIObjectOf::<IDropTarget>(hwnd, &children, None).ok() }
}

/// The shell's data object for `paths` (what a drag out of the window carries).
pub fn data_object(hwnd: HWND, paths: &[PathBuf]) -> Option<IDataObject> {
    let (folder, _owned, children) = parent_and_children(paths)?;
    unsafe { folder.GetUIObjectOf::<IDataObject>(hwnd, &children, None).ok() }
}

pub fn drag_out(app: &mut App, i: usize) {
    if !app.tab().sel.is(i) {
        app.tab_mut().sel.select_only(i);
    }
    let dobj = match crate::shellns::selection(app) {
        Some(crate::shellns::Sel::Ids(ids)) => crate::shellns::ui_object::<IDataObject>(app.hwnd, &ids),
        Some(crate::shellns::Sel::Paths(p)) if !p.iter().any(|p| fsys::hung(p)) => data_object(app.hwnd, &p),
        _ => None,
    };
    let Some(dobj) = dobj else { return };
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

/// Drags a favourite to another place among them. Only as a link: dropped elsewhere it makes a
/// shortcut and never moves the folder.
pub fn drag_favorite(app: &mut App, p: &Path) {
    let Some(dobj) = data_object(app.hwnd, &[p.to_path_buf()]) else { return };
    unsafe {
        app.drag = crate::app::Drag::Out;
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        let _ = SHDoDragDrop(Some(app.hwnd), &dobj, None, DROPEFFECT_LINK);
    }
    app.drag = crate::app::Drag::None;
    app.pressed = crate::app::Hit::None;
    app.flush_deferred();
    app.invalidate();
}

pub fn timer(_app: &mut App, _id: usize) {}

/// The folder a shortcut points to: Explorer opens it in the same window (a folder verb would
/// start a new one). Not resolved (no search for a moved target), only read.
/// Whether it is a folder the shortcut itself says: a disconnected server is not waited for.
pub fn link_folder(lnk: &Path) -> Option<PathBuf> {
    link_data(lnk).filter(|(p, attrs)| if *attrs == 0 { !fsys::hung(p) && p.is_dir() } else { attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 }).map(|(p, _)| p)
}

/// The file system path a shortcut (`.lnk`) points to, read as link_folder reads it.
pub fn link_target(lnk: &Path) -> Option<PathBuf> {
    link_data(lnk).map(|(p, _)| p)
}

/// Target and its attributes as stored in the shortcut (0: not stored).
fn link_data(lnk: &Path) -> Option<(PathBuf, u32)> {
    if !lnk.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
        return None;
    }
    unsafe {
        let sl = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = wide(&lnk.to_string_lossy());
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let mut data = WIN32_FIND_DATAW::default();
        sl.GetPath(&mut buf, &mut data, 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (n > 0).then(|| (PathBuf::from(String::from_utf16_lossy(&buf[..n])), data.dwFileAttributes))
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
