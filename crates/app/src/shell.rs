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
mod host;
mod ids;
mod lockers;
#[cfg(debug_assertions)]
pub(crate) mod menudev;
mod menus;
pub mod ops;
mod places;
pub(crate) mod site;
pub use clip::*;
pub use fileops::*;
pub use ids::*;
pub use lockers::ask_selected;
pub use menus::*;
pub use places::*;

const CLSID_NEW_MENU: GUID = GUID::from_u128(0xD969A300_E7FF_11d0_A93B_00A0C90F2719);
const NEW_FIRST: u32 = 1;
const NEW_LAST: u32 = 0x0FFF;
const SHELL_FIRST: u32 = 0x1000;
const SHELL_LAST: u32 = 0x7FFF;
pub(crate) const OWN: u32 = 0x8000;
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
pub(crate) const C_NAMES: u32 = OWN + 220; // the sixth view
pub(crate) const C_BOXES: u32 = OWN + 221;
pub(crate) const C_SORT0: u32 = OWN + 30; // +0..9, viewmenu::SORTS order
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
pub(crate) const C_WHO_USES: u32 = OWN + 70;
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
/// "Co zabírá místo", and the button of its bar where that has no room.
pub(crate) const C_USAGE: u32 = OWN + 170;
const C_USAGE_BUTTON: u32 = OWN + 169;
/// "Najít duplicity", and "Označit navržené" where its bar has no room for it.
pub(crate) const C_DUPS: u32 = OWN + 190;
const C_DUPS_MARK: u32 = OWN + 191;
const C_DUPS_UNMARK: u32 = OWN + 192;
/// The search's button for what the index does not have, where its bar has no room for it.
const C_ELSEWHERE: u32 = OWN + 193;
pub(crate) const C_FULL: u32 = OWN + 105;
pub(crate) const C_UNDO: u32 = OWN + 106;
pub(crate) const C_REDO: u32 = OWN + 107;
pub(crate) const C_SPLIT: u32 = OWN + 165;
pub(crate) const C_PANE_COPY: u32 = OWN + 166;
pub(crate) const C_PANE_MOVE: u32 = OWN + 167;
const C_OPEN_BESIDE: u32 = OWN + 168;
const C_HIDDEN0: u32 = OWN + 108; // +0..15: parents with no room on the path bar
const HIDDEN_MAX: usize = 16;
pub(crate) const C_PROGRESS: u32 = OWN + 171;
/// Comparing two panes: 195 to 199.
pub(crate) const C_COMPARE: u32 = OWN + 195;
const C_COMPARE_FOLDERS: u32 = OWN + 196;
pub(crate) const C_COMPARE_PICK: u32 = OWN + 197;
pub(crate) const C_COMPARE_CONTENT: u32 = OWN + 198;
const C_SHELVE: u32 = OWN + 200;
const C_UNSHELVE: u32 = OWN + 201;
const C_SHELF_COPY: u32 = OWN + 202;
const C_SHELF_MOVE: u32 = OWN + 203;
const C_SHELF_SHOW: u32 = OWN + 204;
const C_SHELF_EMPTY: u32 = OWN + 205;
/// „Rychlé akce“ (actions.rs): 175 to 189, the rest for cropping and PDFs.
pub(crate) const C_TURN_RIGHT: u32 = OWN + 175;
pub(crate) const C_TURN_LEFT: u32 = OWN + 176;
pub(crate) const C_RESIZE: u32 = OWN + 177;
pub(crate) const C_TO_JPG: u32 = OWN + 178;
pub(crate) const C_TO_PNG: u32 = OWN + 179;
pub(crate) const C_CROP: u32 = OWN + 180;
pub(crate) const C_MERGE: u32 = OWN + 185;
pub(crate) const C_TO_PDF: u32 = OWN + 186;
/// Archives and network locations: 210 to 219.
const C_UNPACK_TO: u32 = OWN + 210;
const C_PACK_7Z: u32 = OWN + 211;
const C_PACK_TAR: u32 = OWN + 212;
const C_ADD_PLACE: u32 = OWN + 213;
// The highest one in use is C_ADD_PLACE; the shelf has 200 to 207. Given out to what is being built
// next: 190 to 194 duplicates, 208 and 209 „Domů“.

/// Recent-folder shortcuts read before: path -> (the .lnk's write time, its target). Reading
/// hundreds of .lnk files is what made Recents slow; Windows rewrites one when it changes.
static LINKS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, (u64, Option<PathBuf>)>>> = std::sync::LazyLock::new(Default::default);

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

pub(crate) fn sep(m: HMENU) {
    unsafe {
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    }
}

pub(crate) fn submenu(m: HMENU, text: &str) -> HMENU {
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
        #[cfg(test)]
        if menudev::written(m) {
            return menudev::MEANWHILE.take().map_or(0, |f| f());
        }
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

/// The same for work in the background.
pub(crate) fn behind(f: impl FnOnce() + Send + 'static) {
    host::behind(f);
}

// ---- public commands ---------------------------------------------------------------------------------------

/// Says so when a program would get another item for one of these (`ops::mistaken`).
pub fn refused(hwnd: HWND, paths: &[PathBuf]) -> bool {
    let why = ops::no_use(paths);
    why.is_some_and(|w| {
        ops::task_dialog(hwnd, &w, "", &[], windows::Win32::UI::Controls::TD_INFORMATION_ICON);
        true
    })
}

/// Opens a file with its program, on a thread of its own: the disk, a cloud download or the
/// program's start may take long. Windows itself says what went wrong. A second call for a file
/// that is still being opened does nothing.
pub fn open_path(hwnd: HWND, path: &Path) {
    if refused(hwnd, &[path.into()]) {
        return;
    }
    // Debug builds: with `FM_FAKE_OPEN` set a test run starts no program on the user's desktop.
    if cfg!(test) || cfg!(debug_assertions) && std::env::var_os("FM_FAKE_OPEN").is_some() {
        return crate::prefs::log(&format!("open: {}", path.display()));
    }
    static OPENING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    {
        let mut v = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        if v.iter().any(|p| p == path) {
            return;
        }
        v.push(path.to_path_buf());
    }
    let (path, owner, op) = (path.to_path_buf(), hwnd.0 as isize, crate::win::Launch::new());
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        // The program started may come to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let w = fsys::wide_os(&path);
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
        let _ = op.call(|| ShellExecuteExW(&mut sei));
        OPENING.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| *p != path);
        CoUninitialize();
    });
}

/// Several files of one type at once, through the default command of their menu: a player gets
/// them as one playlist.
pub fn open_together(hwnd: HWND, paths: Vec<PathBuf>) {
    if refused(hwnd, &paths) {
        return;
    }
    let (owner, op) = (hwnd.0 as isize, crate::win::Launch::new());
    host::run(move |own| unsafe {
        let _op = crate::guard::Run::new(op);
        #[cfg(debug_assertions)]
        host::fake_crash("FM_FAKE_CRASH_COMMAND");
        if cfg!(debug_assertions) && std::env::var_os("FM_FAKE_OPEN").is_some() {
            return crate::prefs::log(&format!("open {} together", paths.len()));
        }
        let Some(cm) = item_cm(own, &paths) else { return };
        let Ok(m) = CreatePopupMenu() else { return };
        if cm.QueryContextMenu(m, 0, SHELL_FIRST, SHELL_LAST, CMF_DEFAULTONLY).is_ok() {
            let id = GetMenuDefaultItem(m, 0, GMDI_USEDISABLED);
            if (SHELL_FIRST..=SHELL_LAST).contains(&id) {
                crate::win::opening(|| invoke_with(&cm, HWND(owner as *mut c_void), id - SHELL_FIRST, paths[0].parent(), None, (false, false)));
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
        app.fail(HUNG);
        return;
    }
    if crate::search::declines_part(app) {
        return;
    }
    note_left_out(app);
    match paths.len() {
        0 if app.tab().sel.count() > 0 => {
            // The Bin's row among what takes up space.
            if let Some(loc) = app.tab().sel.first().and_then(|i| app.tab().usage_of(i)) {
                places::place_properties(app, &loc);
            }
        }
        0 => places::place_properties(app, &app.tab().loc),
        1 => show_properties(app.hwnd, &paths[0]),
        asked => {
            let told = crate::bg::reply(app, move |app, (used, away)| {
                note_missing(app, used, asked, away);
            });
            host::run(move |hwnd| {
                let found = ids(&paths);
                if let Some(d) = found.data_object(hwnd) {
                    let _ = unsafe { SHMultiFileProperties(&d, 0) };
            }
                told.send((found.count(), found.away()));
            });
        }
    }
}

/// Says when some of the selected items are gone (the rest was used), or `away`: cannot be reached.
fn note_missing(app: &mut App, used: usize, asked: usize, away: Option<u32>) {
    let why = away.map(|c| ops::reason(HRESULT::from_win32(c)));
    if used == 0 {
        app.fail(&why.map_or("Vybrané položky tu už nejsou.".into(), |w| format!("Vybrané položky nejde přečíst: {w}.")));
    } else if used < asked {
        app.fail(&format!("Použito {} z {asked}, ostatní {}.", ops::items(used), why.map_or("tu už nejsou".into(), |w| format!("nejde přečíst: {w}"))));
    }
}

/// A phone selected with files does not go along with them.
fn note_left_out(app: &mut App) {
    if let Some(s) = crate::shellns::left_out(app) {
        app.note(&s);
    }
}

/// On the menus' thread: pages of installed programs load with it.
fn show_properties(hwnd: HWND, p: &Path) {
    if refused(hwnd, &[p.into()]) {
        return;
    }
    let (w, owner) = (fsys::wide_os(p), hwnd.0 as isize);
    host::run(move |_| unsafe {
        let _ = SHObjectProperties(Some(HWND(owner as *mut c_void)), SHOP_FILEPATH, PCWSTR(w.as_ptr()), PCWSTR::null());
    });
}

/// „Vytvořit zástupce“ of the selection, beside it.
pub fn make_shortcut(app: &mut App) {
    let paths = app.tab().selected_paths();
    if !paths.is_empty() && !own_verb(app, "link", &paths) {
        app.fail("Tady nelze vytvořit zástupce.");
    }
}

/// The menu's own commands that fm does itself, so that they are undoable and take items from
/// any folder. False: the shell's.
pub(crate) fn own_verb(app: &mut App, verb: &str, paths: &[PathBuf]) -> bool {
    match verb.to_ascii_lowercase().as_str() {
        // The next one asks.
        "link" if app.tab().loc.folder().is_none() && app.tab().loc.refusal().is_none() => return false,
        "link" | "rotate90" | "rotate270" if app.refuses() => {}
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

/// Whoever took a drop moved the items. The effect it returns does not tell: after a move that is
/// complete it says "nothing".
pub(crate) fn moved_away(d: &IDataObject) -> bool {
    effect_of(d, CFSTR_LOGICALPERFORMEDDROPEFFECT) == Some(DROPEFFECT_MOVE)
}

pub fn open_terminal(app: &mut App) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return;
    };
    if refused(app.hwnd, std::slice::from_ref(&dir)) {
        return;
    }
    if !["wt.exe", "powershell.exe"].iter().any(|exe| terminal(exe, &dir).spawn().is_ok()) {
        app.fail("Terminál se nepodařilo spustit.");
    }
}

/// The folder goes to it as the current one: Windows Terminal splits its command line at `;` even
/// inside quotes, and the rest of the folder's name would be a program to start.
fn terminal(exe: &str, dir: &Path) -> std::process::Command {
    let mut c = std::process::Command::new(exe);
    c.current_dir(dir);
    if exe == "wt.exe" {
        c.args(["-d", "."]);
    }
    c
}

/// A tag location lists what carries the tag, so it reloads; elsewhere only the dots change.
/// Tags live in one store for all windows: every window showing a tag place or grouped by tags
/// lists again (background tabs do it when shown).
pub fn can_tag(app: &App) -> bool {
    crate::shellns::selected_files(app).is_some()
}

/// The palette's tag commands, as the item menu's.
pub fn toggle_tag(app: &mut App, i: usize) {
    if crate::search::declines_part(app) {
        return;
    }
    let t = app.tab();
    let paths: Vec<PathBuf> = t.sel.indices().into_iter().map(|k| t.path_of(k)).collect();
    let saved = crate::tags::toggle(&paths, i);
    tagged(app, saved, None);
}

/// The user gave or took tags in this window: seen at once. Once it is known whether they could be `saved`
/// it is said here when not, and otherwise `note`.
pub fn tagged(app: &mut App, saved: std::sync::mpsc::Receiver<bool>, note: Option<String>) {
    tags_changed(app);
    crate::bg::run(app, move || saved.recv() == Ok(true), |app, saved| match note {
        _ if !saved => app.fail("Štítky se teď nepodařilo uložit. Zkuste to za chvíli."),
        Some(t) => app.note(&t),
        None => {}
    });
}

pub fn tags_changed(app: &mut App) {
    show_tags(app, false);
    crate::win::for_each_other_app(app.hwnd, |a| show_tags(a, a.busy()));
}

/// This window shows the tags as they are now. `later`: its rows are not to move under the user.
pub fn show_tags(a: &mut App, later: bool) {
    // Hidden tabs list again when shown.
    let cur = a.cur;
    for (k, t) in a.tabs.iter_mut().enumerate() {
        if k != cur && (matches!(t.loc, Loc::Tag(_)) || t.group == crate::groups::GroupKey::Tags || t.sort == fsys::SortKey::Tags) {
            t.stale = true;
        }
    }
    if matches!(a.tab().loc, Loc::Tag(_)) || a.groups_by_tags() {
        if later { a.tab_mut().stale = true } else { a.reload(None) }
    }
    a.invalidate();
}

/// How long a drag waits for its disk before it is given up. (In tests longer, as `fsys::HUNG_AFTER`.)
pub(crate) const DRAG_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 20 } else { 2 });

/// Drag the selection out (to Explorer, a browser, the desktop…) with the shell's own data object.
pub fn drag_out(app: &mut App, i: usize) {
    if !app.tab().sel.is(i) {
        app.tab_mut().sel.select_only(i);
    }
    let dobj = match crate::shellns::selection(app) {
        Some(crate::shellns::Sel::Ids(ids)) => crate::shellns::ui_object::<IDataObject>(app.hwnd, &ids),
        Some(crate::shellns::Sel::Paths(p)) => {
            note_left_out(app);
            files_to_drag(app, p)
        }
        None => None,
    };
    let shelf = app.tab().loc == Loc::Shelf;
    drag(app, dobj, drag_effects(app), shelf);
}

/// Everything on the shelf goes along with a drag of its bar.
pub fn drag_shelf(app: &mut App) {
    let dobj = files_to_drag(app, crate::shelf::paths());
    drag(app, dobj, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, true);
}

/// What of `p` is there, for a drag. Says what is not.
fn files_to_drag(app: &mut App, p: Vec<PathBuf>) -> Option<IDataObject> {
    let asked = p.len();
    match crate::bg::within(DRAG_WAIT, move || ids(&p).lists()) {
        Some(found) => {
            note_missing(app, found.count(), asked, found.away);
            found.data_object(app.hwnd)
        }
        None => {
            app.fail(HUNG);
            None
        }
    }
}

/// The drag itself, until its end. `shelf`: the files come from the shelf.
fn drag(app: &mut App, dobj: Option<IDataObject>, effects: DROPEFFECT, shelf: bool) {
    let Some(dobj) = dobj else {
        app.pressed = crate::app::Hit::None;
        return;
    };
    unsafe {
        app.drag = crate::app::Drag::Out;
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        crate::droptarget::TOOK.set(false);
        crate::shelf::drag_begins(shelf);
        let done = SHDoDragDrop(Some(app.hwnd), &dobj, None, effects);
        let moved = moved_away(&dobj);
        // Moved by another program (the desktop, Explorer): Ctrl+Z says so instead of taking back
        // something older. A drop onto a window of ours has recorded itself.
        if !crate::droptarget::TOOK.get() && moved {
            crate::undo::barrier("přetažení");
        }
        // (Windows' archives answer „copied or moved“.)
        crate::shelf::drag_ends(&dobj, moved || done.is_ok_and(|e| e.contains(DROPEFFECT_MOVE)));
    }
    app.drag = crate::app::Drag::None;
    app.pressed = crate::app::Hit::None;
    app.invalidate();
}

/// What may become of the selection dragged out. A place that only shows its files loses none, and
/// a folder or drive in it can only be linked to: a drop that copied would take all that is inside.
/// A row without attributes is known by its name alone (a silent server) and may be a folder.
fn drag_effects(app: &App) -> DROPEFFECT {
    let t = app.tab();
    if !t.loc.only_shows() {
        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK
    } else if t.sel.indices().iter().any(|&i| t.entries[i].is_dir || t.entries[i].attrs == 0) {
        DROPEFFECT_LINK
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    }
}

/// Drags a favourite to another place among them. Only as a link: dropped elsewhere it makes a
/// shortcut and never moves the folder.
pub fn drag_favorite(app: &mut App, p: &Path) {
    let p = p.to_path_buf();
    let Some(dobj) = crate::bg::within(DRAG_WAIT, move || ids(&[p]).lists()).and_then(|f| f.data_object(app.hwnd)) else {
        app.pressed = crate::app::Hit::None;
        return;
    };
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
    link_data(lnk, false).filter(|(p, attrs)| if *attrs == 0 { !fsys::hung(p) && p.is_dir() } else { attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 }).map(|(p, _)| p)
}

/// The file system path a shortcut (`.lnk`) points to, read as link_folder reads it.
pub fn link_target(lnk: &Path) -> Option<PathBuf> {
    link_data(lnk, false).map(|(p, _)| p)
}

/// The path of a target that was renamed or moved. Windows knows it by its number; it is not let to
/// search for one of the same name, which may be another. Asks the disk (a worker).
pub fn link_moved(lnk: &Path) -> Option<PathBuf> {
    link_data(lnk, true).map(|(p, _)| p)
}

/// Target and its attributes as stored in the shortcut (0: not stored). `find`: where it is now.
fn link_data(lnk: &Path, find: bool) -> Option<(PathBuf, u32)> {
    if !lnk.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
        return None;
    }
    unsafe {
        let sl = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = wide(&lnk.to_string_lossy());
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let mut data = WIN32_FIND_DATAW::default();
        if find {
            // A second at most (a test does not depend on how busy the machine is).
            let ms: u32 = if cfg!(test) { 60_000 } else { 1000 };
            sl.Resolve(HWND::default(), (SLR_NO_UI.0 | SLR_NOUPDATE.0 | SLR_NOSEARCH.0) as u32 | ms << 16).ok()?;
        }
        sl.GetPath(&mut buf, &mut data, 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (n > 0).then(|| (PathBuf::from(String::from_utf16_lossy(&buf[..n])), data.dwFileAttributes))
    }
}

// ---- Recents -------------------------------------------------------------------------------------------------

/// Where Windows keeps the shortcuts to them. Debug builds: `FM_FAKE_RECENT=DIR`.
fn recent_dir() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(d) = std::env::var_os("FM_FAKE_RECENT") {
        return Some(d.into());
    }
    fsys::known_place(&FOLDERID_Recent)
}

/// Recently opened files from Windows' Recent folder, newest first. Folders are left out (Finder).
/// Reads shortcuts and asks every drive they point to: on a worker.
pub fn recent_items(limit: usize) -> Vec<Entry> {
    let Some(dir) = recent_dir() else {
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
    let mut target = |opened: u64, lnk: PathBuf| -> Option<PathBuf> {
        if let Some(t) = LINKS.lock().unwrap().get(&lnk).filter(|(m, _)| *m == opened).map(|(_, t)| t.clone()) {
            return t;
        }
        if reader.is_none() {
            let sl = unsafe { CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
            let pf = sl.cast::<IPersistFile>().ok()?;
            reader = Some((sl, pf));
        }
        let (sl, pf) = reader.as_ref()?;
        let w = wide(&lnk.to_string_lossy());
        let mut buf = [0u16; 1024];
        let read = unsafe { pf.Load(PCWSTR(w.as_ptr()), STGM_READ).is_ok() && sl.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).is_ok() };
        let n = buf.iter().position(|&c| c == 0).filter(|&n| read && n > 0);
        let t = n.map(|n| PathBuf::from(String::from_utf16_lossy(&buf[..n])));
        LINKS.lock().unwrap().insert(lnk, (opened, t.clone()));
        t
    };
    let mut links = links.into_iter().peekable();
    // In rounds: how many of them are files that still exist shows only when their drives answer.
    while out.len() < limit && links.peek().is_some() {
        let mut round = Vec::new();
        for (opened, lnk) in links.by_ref() {
            if let Some(t) = target(opened, lnk).filter(|t| seen.insert(t.to_string_lossy().to_lowercase())) {
                crate::facts::set_opened(&t, opened);
                round.push(t);
            }
            if round.len() >= limit {
                break;
            }
        }
        out.extend(fsys::entries_of(round).into_iter().filter(|e| !e.is_dir));
    }
    out.truncate(limit);
    out
}

/// Every name in use, also those the lists leave out.
pub fn names(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect()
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

    /// Never in the command line, where a `;` in its name would end it and start the rest.
    #[test]
    fn a_terminal_gets_its_folder_as_the_current_one() {
        let c = terminal("wt.exe", Path::new(r"C:\foto;calc"));
        assert_eq!((c.get_args().collect::<Vec<_>>(), c.get_current_dir()), (vec!["-d".as_ref(), ".".as_ref()], Some(Path::new(r"C:\foto;calc"))));
        assert_eq!(terminal("powershell.exe", Path::new(r"C:\a")).get_args().count(), 0);
    }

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
