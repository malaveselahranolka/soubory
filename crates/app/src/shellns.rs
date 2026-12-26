//! Shell namespace locations that are not plain folders: the Recycle Bin, Network, phones and
//! other devices, any virtual folder. Items keep their absolute ID lists, and the folder's own
//! shell objects supply context menus (Restore, Empty Recycle Bin…), icons and verbs, as in
//! Explorer. Listing runs on a worker thread because network and device folders can be slow.
use crate::app::{App, Loc};
use crate::fsys::Entry;
use std::{ffi::c_void, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
        System::{
            Com::*,
            DataExchange::GetClipboardSequenceNumber,
            Ole::*,
            SystemServices::*,
            Variant::{PSTF_UTC, VARIANT, VariantToFileTime, VariantToString, VariantToUInt64},
        },
        UI::{
            Shell::{Common::*, *},
            WindowsAndMessaging::*,
        },
    },
    core::*,
};

/// An absolute shell ID list, owned (comparable, sendable between threads).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ShellId(pub Arc<[u8]>);

impl std::fmt::Debug for ShellId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ShellId({} bytes)", self.0.len())
    }
}

impl ShellId {
    /// Copies an ID list (ITEMIDLIST is byte-packed, so any alignment is fine).
    pub fn from_raw(p: *const ITEMIDLIST) -> ShellId {
        unsafe {
            let n = ILGetSize(Some(p)) as usize;
            ShellId(std::slice::from_raw_parts(p as *const u8, n).into())
        }
    }
    pub fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0.as_ptr() as *const ITEMIDLIST
    }
    pub fn known(id: &GUID) -> Option<ShellId> {
        unsafe {
            let p = SHGetKnownFolderIDList(id, 0, None).ok()?;
            let s = ShellId::from_raw(p);
            CoTaskMemFree(Some(p as *const c_void));
            Some(s)
        }
    }
    /// What the shell's parser finds under a name (a path, `::{CLSID}`, `shell:Name`).
    pub fn parse(s: &str) -> Option<ShellId> {
        let w = crate::fsys::wide(s);
        let mut p: *mut ITEMIDLIST = std::ptr::null_mut();
        unsafe {
            SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut p, 0, None).ok()?;
            if p.is_null() {
                return None;
            }
            let id = ShellId::from_raw(p);
            ILFree(Some(p));
            Some(id)
        }
    }
    /// The last item's own ID (relative to its parent folder).
    fn last(&self) -> *const ITEMIDLIST {
        unsafe { ILFindLastID(self.as_ptr()) }
    }
    fn parent(&self) -> Option<ShellId> {
        let mut v = self.0.to_vec();
        unsafe {
            let p = v.as_mut_ptr() as *mut ITEMIDLIST;
            if !ILRemoveLastID(Some(p)).as_bool() {
                return None;
            }
            let n = ILGetSize(Some(p)) as usize;
            v.truncate(n);
        }
        Some(ShellId(v.into()))
    }
    pub fn name(&self) -> String {
        unsafe {
            SHGetNameFromIDList(self.as_ptr(), SIGDN_NORMALDISPLAY)
                .ok()
                .map(|p| {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const c_void));
                    s
                })
                .unwrap_or_default()
        }
    }
}

/// The file-system path an ID list stands for, if any.
pub fn fs_path(id: &ShellId) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    unsafe { SHGetPathFromIDListEx(id.as_ptr(), &mut buf, GPFIDL_DEFAULT).as_bool() }.then(|| {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    })
}

// So many times this thread asked, which may take as long as a phone or a server likes.
#[cfg(test)]
thread_local!(pub(crate) static ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

fn attributes(id: &ShellId, ask: SFGAO_FLAGS) -> SFGAO_FLAGS {
    #[cfg(test)]
    ASKED.set(ASKED.get() + 1);
    unsafe { SHCreateItemFromIDList::<IShellItem>(id.as_ptr()).and_then(|i| i.GetAttributes(ask)).unwrap_or_default() }
}

/// It can be entered: a folder, also an archive or a library.
pub fn is_folder(id: &ShellId) -> bool {
    attributes(id, SFGAO_FOLDER).contains(SFGAO_FOLDER)
}

/// The folder on a disk an ID stands for; None for an archive, whose insides have no path.
fn disk_folder(id: &ShellId) -> Option<PathBuf> {
    let a = attributes(id, SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_STREAM);
    (a.contains(SFGAO_FOLDER | SFGAO_FILESYSTEM) && !a.contains(SFGAO_STREAM)).then(|| fs_path(id)).flatten()
}

/// The place an ID list stands for.
pub fn loc(id: ShellId) -> Loc {
    if ShellId::known(&FOLDERID_ComputerFolder).as_ref() == Some(&id) {
        return Loc::Computer;
    }
    match disk_folder(&id) {
        Some(p) => Loc::Folder(p),
        None => Loc::Shell { name: id.name(), id },
    }
}

/// The place above a shell place.
pub fn up_of(id: &ShellId) -> Loc {
    id.parent().map_or(Loc::Computer, loc)
}

/// What is known of a shell place: finding out asks the shell for every name.
#[derive(Clone)]
struct Place {
    id: ShellId,
    /// Everything above it and itself.
    path: Vec<(Loc, String)>,
    /// The archive it is or lies in.
    archive: Option<PathBuf>,
}

static PLACES: std::sync::Mutex<Vec<Place>> = std::sync::Mutex::new(Vec::new());

fn known_place(id: &ShellId) -> Option<Place> {
    PLACES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|p| p.id == *id).cloned()
}

/// Finds out about `id` and remembers it. On a worker: a server may be asked.
pub fn learn(id: &ShellId) {
    let mut archive = None;
    let mut at = Some(id.clone());
    while let Some(i) = at.filter(|i| i.0.len() > 2) {
        let a = attributes(&i, SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_STREAM);
        if a.contains(SFGAO_FILESYSTEM) {
            archive = fs_path(&i).filter(|p| a.contains(SFGAO_FOLDER | SFGAO_STREAM) && crate::open::archive_type(p));
            break;
        }
        at = i.parent();
    }
    let place = Place { id: id.clone(), path: chain(id), archive };
    let mut v = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|p| p.id != *id);
    v.push(place);
    // A few back and forth.
    if v.len() > 50 {
        v.remove(0);
    }
}

/// Path bar of a shell place: a phone under Tento počítač, a ZIP under its folder. Only the place
/// itself until its listing has brought the rest.
pub fn crumbs(id: &ShellId, name: &str) -> Vec<(Loc, String)> {
    known_place(id).map_or_else(|| vec![(Loc::Shell { id: id.clone(), name: name.into() }, name.into())], |p| p.path)
}

/// The archive a place is in; a folder inside one is as known as the folder above it.
pub fn archive_of(id: &ShellId) -> Option<PathBuf> {
    let mut at = Some(id.clone());
    while let Some(i) = at.filter(|i| i.0.len() > 2) {
        if let Some(p) = known_place(&i) {
            return p.archive;
        }
        at = i.parent();
    }
    None
}

/// `id` in the archive `zip`, which is the place `root` now.
pub fn moved(id: &ShellId, zip: &std::path::Path, root: &ShellId) -> Option<ShellId> {
    let mut at = id.clone();
    while !fs_path(&at).is_some_and(|p| crate::shell::ops::same(&p, zip)) {
        at = at.parent()?;
    }
    // (Two zero bytes end a list.)
    Some(ShellId([&root.0[..root.0.len() - 2], &id.0[at.0.len() - 2..]].concat().into()))
}

/// Everything above `id` and itself, from the root. What hangs on the desktop (Koš, Síť) starts
/// its path there. On a worker: a server may be asked.
fn chain(id: &ShellId) -> Vec<(Loc, String)> {
    let mut out = Vec::new();
    let mut at = Some(id.clone());
    while let Some(i) = at.filter(|i| i.0.len() > 2) {
        let up = i.parent();
        match loc(i) {
            Loc::Computer => {
                out.push((Loc::Computer, "Tento počítač".to_string()));
                break;
            }
            Loc::Folder(p) => {
                out.extend(crate::fsys::crumbs(&p).into_iter().rev().map(|(p, n)| (Loc::Folder(p), n)));
                out.push((Loc::Computer, "Tento počítač".to_string()));
                break;
            }
            l => {
                let n = l.title();
                out.push((l, n));
            }
        }
        at = up;
    }
    out.reverse();
    out
}

/// The desktop-absolute parsing name (`::{CLSID}`, `\server`), which Explorer accepts.
pub fn parsing_name(id: &ShellId) -> Option<String> {
    unsafe {
        let p = SHGetNameFromIDList(id.as_ptr(), SIGDN_DESKTOPABSOLUTEPARSING).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

/// The Bin and the Network by their names in Windows, as asked last.
static OWN: Mutex<[Option<Loc>; 2]> = Mutex::new([None, None]);

/// The shell is asked once: the sidebar is built again all the time.
fn own(k: usize, place: &windows::core::GUID) -> Option<Loc> {
    if let Some(l) = &OWN.lock().unwrap()[k] {
        return Some(l.clone());
    }
    let id = ShellId::known(place)?;
    let name = id.name();
    let named = !name.is_empty();
    let l = Loc::Shell { name, id };
    if named {
        OWN.lock().unwrap()[k] = Some(l.clone());
    }
    Some(l)
}

/// Asked again when next needed: the user may have renamed the Bin.
pub fn recheck_names() {
    *OWN.lock().unwrap() = [None, None];
}

pub fn recycle_bin() -> Option<Loc> {
    own(0, &FOLDERID_RecycleBinFolder)
}

pub fn network() -> Option<Loc> {
    own(1, &FOLDERID_NetworkFolder)
}

pub fn is_network(id: &ShellId) -> bool {
    ShellId::known(&FOLDERID_NetworkFolder).as_ref() == Some(id)
}

pub fn is_recycle_bin(id: &ShellId) -> bool {
    ShellId::known(&FOLDERID_RecycleBinFolder).as_ref() == Some(id)
}

pub(crate) fn folder(id: &ShellId) -> Option<IShellFolder> {
    unsafe {
        let desktop = SHGetDesktopFolder().ok()?;
        if id.0.len() <= 2 {
            // The empty ID list (just its terminator) is the desktop itself.
            return Some(desktop);
        }
        desktop.BindToObject(id.as_ptr(), None).ok()
    }
}

unsafe fn display(f: &IShellFolder, child: *const ITEMIDLIST, flags: SHGDNF) -> Option<String> {
    unsafe {
        let mut sr = STRRET::default();
        f.GetDisplayNameOf(child, flags, &mut sr).ok()?;
        let mut out = PWSTR::null();
        StrRetToStrW(&mut sr, Some(child), &mut out).ok()?;
        let s = out.to_string().ok();
        CoTaskMemFree(Some(out.0 as *const c_void));
        s
    }
}

const STORAGE: GUID = GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac);
const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: STORAGE, pid: 12 };
const PKEY_DATE_MODIFIED: PROPERTYKEY = PROPERTYKEY { fmtid: STORAGE, pid: 14 };
const PKEY_DATE_CREATED: PROPERTYKEY = PROPERTYKEY { fmtid: STORAGE, pid: 15 };
/// Bin columns (Explorer's "Original Location" / "Date Deleted").
const DELETED_FROM: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871), pid: 2 };
const DATE_DELETED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871), pid: 3 };

unsafe fn detail(f2: &IShellFolder2, child: *const ITEMIDLIST, key: &PROPERTYKEY) -> Option<VARIANT> {
    unsafe { f2.GetDetailsEx(child, key).ok() }
}

fn as_filetime(v: &VARIANT) -> Option<u64> {
    let ft = unsafe { VariantToFileTime(v, PSTF_UTC).ok()? };
    Some(((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64)
}

fn as_u64(v: &VARIANT) -> Option<u64> {
    unsafe { VariantToUInt64(v).ok() }
}

fn as_string(v: &VARIANT) -> Option<String> {
    let mut buf = [0u16; 1024];
    unsafe { VariantToString(v, &mut buf).ok()? };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
}

/// The archive file `id` is or lies in, by the names alone.
fn in_archive(id: &ShellId) -> Option<PathBuf> {
    let mut at = Some(id.clone());
    while let Some(i) = at.filter(|i| i.0.len() > 2) {
        if let Some(p) = fs_path(&i).filter(|p| crate::open::archive_type(p) && p.is_file()) {
            return Some(p);
        }
        at = i.parent();
    }
    None
}

/// Why Windows opens no archive `p`: it tells a damaged one only as an "unspecified error".
fn no_archive(p: &Path) -> String {
    let crypts = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("7z") || x.eq_ignore_ascii_case("rar"));
    match std::fs::File::open(p) {
        Err(e) => format!("Archiv nelze otevřít: {}.", crate::app::io_reason(&e)),
        Ok(_) if crypts => "Archiv nelze otevřít. Může být poškozený nebo zašifrovaný.".into(),
        Ok(_) => "Archiv nelze otevřít. Může být poškozený.".into(),
    }
}

/// Lists a shell folder (call on an STA thread).
pub fn list(owner: HWND, id: &ShellId, hidden: bool) -> std::result::Result<Vec<Entry>, String> {
    let f = folder(id).ok_or_else(|| "Umístění nelze otevřít.".to_string())?;
    let f2: Option<IShellFolder2> = f.cast().ok();
    let bin = is_recycle_bin(id);
    let zip = in_archive(id);
    // With a window Windows shows a box of its own over a damaged archive, and then calls it cancelled.
    let owner = if zip.is_some() { HWND::default() } else { owner };
    let mut flags = SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0;
    if hidden {
        flags |= SHCONTF_INCLUDEHIDDEN.0;
        if crate::fsys::SHOW_PROTECTED.load(std::sync::atomic::Ordering::Relaxed) {
            flags |= SHCONTF_INCLUDESUPERHIDDEN.0;
        }
    }
    let mut out = Vec::new();
    unsafe {
        let mut en: Option<IEnumIDList> = None;
        let hr = f.EnumObjects(owner, flags as u32, &mut en);
        if hr.is_err() {
            return Err(zip.map_or_else(|| format!("Obsah nelze načíst ({}).", hr.message().trim_end_matches(['.', ' '])), |p| no_archive(&p)));
        }
        let Some(en) = en else { return Ok(out) }; // S_FALSE: nothing to list
        loop {
            let mut ids = [std::ptr::null_mut::<ITEMIDLIST>(); 1];
            let mut got = 0u32;
            if en.Next(&mut ids, Some(&mut got)).0 != 0 || got == 0 {
                break;
            }
            let child = ids[0] as *const ITEMIDLIST;
            let mut a = (SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_HIDDEN | SFGAO_STREAM).0;
            let _ = f.GetAttributesOf(&[child], &mut a);
            let name = display(&f, child, SHGDN_INFOLDER).unwrap_or_default();
            let parsing = display(&f, child, SHGDN_FORPARSING);
            let abs = ILCombine(Some(id.as_ptr()), Some(child));
            let shell = (!abs.is_null()).then(|| ShellId::from_raw(abs));
            if !abs.is_null() {
                ILFree(Some(abs));
            }
            let is_dir = a & SFGAO_FOLDER.0 != 0 && a & SFGAO_STREAM.0 == 0;
            let real = a & SFGAO_FILESYSTEM.0 != 0;
            let mut e = Entry {
                name,
                is_dir,
                size: 0,
                modified: 0,
                created: 0,
                attrs: if is_dir { 0x10 } else { 0 } | if a & SFGAO_HIDDEN.0 != 0 { 2 } else { 0 },
                full: parsing.filter(|_| real).map(|p| crate::fsys::named(Path::new(&p))),
                shell,
                origin: None,
                sized: false,
                label: None,
            };
            if let Some(f2) = &f2 {
                if let Some(v) = detail(f2, child, &PKEY_SIZE) {
                    e.size = as_u64(&v).unwrap_or(0);
                }
                if let Some(v) = detail(f2, child, &PKEY_DATE_CREATED) {
                    e.created = as_filetime(&v).unwrap_or(0);
                }
                let when = if bin { DATE_DELETED } else { PKEY_DATE_MODIFIED };
                if let Some(v) = detail(f2, child, &when) {
                    e.modified = as_filetime(&v).unwrap_or(0);
                }
                if bin {
                    e.origin = detail(f2, child, &DELETED_FROM).and_then(|v| as_string(&v));
                }
            }
            CoTaskMemFree(Some(child as *const c_void));
            out.push(e);
        }
    }
    Ok(out)
}

struct Listed {
    id: ShellId,
    /// Which listing this is ([`crate::app::Tab::shell_req`]).
    req: u64,
    result: std::result::Result<Vec<Entry>, String>,
}

/// The selected items as their commands need them: by path, or by shell ID where a path does not
/// exist or is not the item (a phone's photo, a file in a ZIP, a deleted file's $R… name).
pub enum Sel {
    Paths(Vec<PathBuf>),
    Ids(Vec<ShellId>),
}

pub fn selection(app: &App) -> Option<Sel> {
    let t = app.tab();
    if matches!(t.loc, Loc::Usage { .. }) {
        return Some(t.selected_paths()).filter(|p| !p.is_empty()).map(Sel::Paths);
    }
    let idx = t.sel.indices();
    if idx.is_empty() {
        return None;
    }
    // A phone has only an ID, and the shell takes several only from one folder (ui_object). That is
    // so with the drives of this computer beside it: they get theirs too. With anything else, and
    // with a drive that would keep the window waiting for it, the phone stays out (left_out).
    let by_id = |&i: &usize| t.entries[i].shell.is_some() || t.entries[i].full.as_deref().is_some_and(near);
    if !matches!(t.loc, Loc::Shell { .. }) && (idx.iter().all(|&i| t.entries[i].shell.is_none()) || !idx.iter().all(by_id)) {
        return Some(Sel::Paths(t.selected_paths()));
    }
    let id = |i: usize| t.entries[i].shell.clone().or_else(|| t.entries[i].full.as_ref().and_then(|p| ShellId::parse(&p.to_string_lossy())));
    let ids: Vec<ShellId> = idx.into_iter().filter_map(id).collect();
    (!ids.is_empty()).then_some(Sel::Ids(ids))
}

/// A drive that may be asked about on the UI thread.
pub fn near(p: &Path) -> bool {
    crate::fsys::is_letter(p) && !crate::fsys::busy(p) && crate::devices::gone(p).is_none()
}

/// What is selected and does not go along with the paths of the rest.
pub fn left_out(app: &App) -> Option<String> {
    let Sel::Paths(_) = selection(app)? else { return None };
    let t = app.tab();
    let names: Vec<&str> = t.sel.indices().into_iter().map(|i| &t.entries[i]).filter(|e| e.id_only()).map(|e| e.name.as_str()).collect();
    (!names.is_empty()).then(|| format!("Bez cesty na disku, vynecháno: {}.", names.join(", ")))
}

/// The selection as plain files and folders on a disk; None elsewhere (a phone, an archive, the
/// Bin with its `$R…` names) and for drives. To change them ask `App::refuses` as well.
pub fn selected_files(app: &App) -> Option<Vec<PathBuf>> {
    let t = app.tab();
    if t.sel.indices().iter().any(|&i| t.is_drive(&t.entries[i])) {
        return None;
    }
    match selection(app)? {
        Sel::Paths(p) => Some(p),
        Sel::Ids(_) => None,
    }
}

/// The shell's own object for items with one parent: their context menu, what a drag carries,
/// where a drop on one goes.
pub fn ui_object<T: Interface>(owner: HWND, ids: &[ShellId]) -> Option<T> {
    let f = folder(&ids.first()?.parent()?)?;
    let children: Vec<*const ITEMIDLIST> = ids.iter().map(ShellId::last).collect();
    unsafe { f.GetUIObjectOf(owner, &children, None).ok() }
}

/// Where a drop onto a place goes: its icon takes it, or (a library, a device) the open folder.
pub fn drop_target(owner: HWND, id: &ShellId) -> Option<IDropTarget> {
    ui_object(owner, std::slice::from_ref(id)).or_else(|| unsafe { folder(id)?.CreateViewObject(owner).ok() })
}

/// What Ctrl+V in a shell place does: the data object dropped into it, moved when it was cut.
pub unsafe fn put(target: &IDropTarget, data: &IDataObject, moving: bool) -> Result<()> {
    unsafe {
        let want = if moving { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
        // Ctrl or Shift held: the target would otherwise choose by drive.
        let keys = MK_LBUTTON | if moving { MK_SHIFT } else { MK_CONTROL };
        let pt = POINTL::default();
        let mut e = want | DROPEFFECT_COPY;
        target.DragEnter(data, keys, pt, &mut e)?;
        if e == DROPEFFECT_NONE {
            let _ = target.DragLeave();
            return Err(E_ACCESSDENIED.into());
        }
        let mut e = want | DROPEFFECT_COPY;
        target.Drop(data, keys, pt, &mut e)
    }
}

/// Puts items on the clipboard. On a thread that lives as long as they are there: a phone's
/// files are read through it when they are pasted, which would hold up the windows.
fn copy(app: &App, ids: Vec<ShellId>, cut: bool) {
    let (owner, me, began) = (app.hwnd.0 as isize, crate::shell::copy_begins(app), unsafe { GetClipboardSequenceNumber() });
    let done = crate::bg::reply(app, move |app, ok: bool| {
        crate::shell::copy_ends(me);
        match (ok, cut) {
            (true, false) => app.note("Zkopírováno do schránky"),
            (true, true) => app.note("Vyjmuto – vložte klávesami Ctrl+V"),
            _ => app.fail("Tyto položky nelze zkopírovat."),
        }
    });
    std::thread::spawn(move || unsafe {
        let _ = OleInitialize(None);
        let data = ui_object::<IDataObject>(HWND(owner as *mut c_void), &ids);
        // A phone takes its time; what was copied meanwhile, here or elsewhere, stays.
        if !crate::shell::copy_is_last(me, began) {
            return;
        }
        let ok = data.as_ref().is_some_and(|d| {
            if cut {
                crate::shell::set_effect(d, CFSTR_PREFERREDDROPEFFECT, DROPEFFECT_MOVE);
            }
            OleSetClipboard(d).is_ok()
        });
        done.send(ok);
        let Some(d) = data.filter(|_| ok) else { return };
        SetTimer(None, 0, 2000, None);
        let mine = GetClipboardSequenceNumber();
        let mut msg = MSG::default();
        while GetClipboardSequenceNumber() == mine && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        drop(d);
        OleUninitialize();
    });
}

/// Lists the place again once a command on its items is done; not every one reports changes.
pub fn relist(app: &App) -> crate::bg::Reply<Option<String>> {
    let from = app.tab().loc.clone();
    crate::bg::reply(app, move |app, select: Option<String>| {
        crate::panes::showing(app, &from, |app| app.reload(select.as_deref()));
    })
}

/// "copy", "cut", "delete", "properties" for a selection that has no paths. False when it has:
/// those are the caller's.
pub fn command(app: &mut App, verb: &'static str) -> bool {
    let Some(Sel::Ids(ids)) = selection(app) else { return false };
    if let "copy" | "cut" = verb {
        copy(app, ids, verb == "cut");
        return true;
    }
    invoke(app, ids, verb);
    true
}

/// Runs a verb of the items' own menu.
pub fn invoke(app: &App, ids: Vec<ShellId>, verb: &'static str) {
    crate::shell::left_to_windows(verb);
    let (owner, done) = (app.hwnd.0 as isize, matches!(verb, "delete" | "undelete").then(|| relist(app)));
    crate::shell::on_menu_thread(move |_| {
        let owner = HWND(owner as *mut c_void);
        // Files of the Bin or of a library: the preview has the selected one open.
        let files: Vec<PathBuf> = if let "delete" | "undelete" = verb { ids.iter().filter_map(fs_path).collect() } else { Vec::new() };
        let _away = crate::preview::let_go(files.iter().map(|p| &**p));
        if let Some(cm) = ui_object::<IContextMenu>(owner, &ids) {
            let deleted = if verb == "undelete" { files.clone() } else { Vec::new() };
            crate::undo::out_of_bin(&deleted, None, || crate::shell::invoke_named(&cm, owner, verb));
        }
        if let Some(d) = done {
            d.send(None);
        }
    });
}

/// "Kopírovat cestu" for items without a path: the names Explorer's address bar takes.
pub fn paths_text(app: &App) -> Option<String> {
    let Sel::Ids(ids) = selection(app)? else { return None };
    let v: Vec<String> = ids.iter().filter_map(parsing_name).map(|p| format!("\"{p}\"")).collect();
    (!v.is_empty()).then(|| v.join("\r\n"))
}

/// "Nová složka" in a shell place. False when the place is not one.
pub fn new_folder(app: &mut App) -> bool {
    let Loc::Shell { id, .. } = app.tab().loc.clone() else { return false };
    let owner = app.hwnd.0 as isize;
    let from = app.tab().loc.clone();
    crate::bg::run(
        app,
        move || unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).ok()?;
            op.SetOwnerWindow(HWND(owner as *mut c_void)).ok()?;
            // Its errors end in the message below, not in a dialog of Windows (an archive).
            op.SetOperationFlags(FOF_RENAMEONCOLLISION | FOF_NOERRORUI).ok()?;
            let dirs = || Some(list(HWND::default(), &id, true).ok()?.into_iter().filter(|e| e.is_dir).map(|e| e.name).collect::<Vec<_>>());
            let before = dirs()?;
            let at: IShellItem = SHCreateItemFromIDList(id.as_ptr()).ok()?;
            op.NewItem(&at, 0x10, w!("Nová složka"), PCWSTR::null(), None).ok()?;
            op.PerformOperations().ok()?;
            // An archive accepts the request and makes nothing.
            dirs()?.into_iter().find(|n| !before.contains(n))
        },
        move |app, made| {
            let Some(made) = made else {
                app.fail("Tady nelze vytvořit složku.");
                return;
            };
            crate::undo::barrier("vytvoření složky");
            crate::panes::showing(app, &from, |app| app.reload(Some(&made)));
        },
    );
    true
}

/// The name to edit for entry `i` where fm does not rename the file itself: a drive's label, an
/// item of a phone. None when it cannot be renamed, or is a plain file.
pub fn edit_name(app: &App, i: usize) -> Option<String> {
    let id = rename_id(app, i)?;
    if !attributes(&id, SFGAO_CANRENAME).contains(SFGAO_CANRENAME) {
        return None;
    }
    unsafe { display(&folder(&id.parent()?)?, id.last(), SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FOREDITING.0)) }
}

/// Why the item stays as it is called: Windows only reads archives, and has names of its own for others.
pub fn no_rename(app: &mut App) {
    let zip = matches!(&app.tab().loc, Loc::Shell { id, .. } if archive_of(id).is_some());
    app.fail(match app.tab().sel.count() {
        _ if zip => "V archivu nelze přejmenovávat. Nejdřív ho rozbalte.",
        0 | 1 => "Tuto položku nelze přejmenovat.",
        _ => "Tady lze přejmenovat jen jednu položku najednou.",
    });
}

/// What Windows lets one do with the first selected item of a shell place: cut, copy, rename, delete.
/// All of it when a phone or a server does not say so in time: the commands themselves tell.
pub fn allows(app: &App) -> [bool; 4] {
    let Some(Sel::Ids(mut ids)) = selection(app) else { return [false; 4] };
    let (id, all) = (ids.swap_remove(0), [SFGAO_CANMOVE, SFGAO_CANCOPY, SFGAO_CANRENAME, SFGAO_CANDELETE]);
    crate::bg::within(crate::shell::DRAG_WAIT, move || attributes(&id, all[0] | all[1] | all[2] | all[3])).map_or([true; 4], |a| all.map(|k| a.contains(k)))
}

fn rename_id(app: &App, i: usize) -> Option<ShellId> {
    let t = app.tab();
    let e = t.entries.get(i)?;
    match (&t.loc, &e.shell, &e.full) {
        (Loc::Shell { .. } | Loc::Computer, Some(id), _) => Some(id.clone()),
        (Loc::Computer, None, Some(root)) if !crate::fsys::hung(root) => ShellId::parse(&root.to_string_lossy()),
        _ => None,
    }
}

/// Commits a rename begun with [`edit_name`]. False for a plain file.
pub fn rename(app: &mut App, i: usize, name: &str) -> bool {
    let Some(id) = rename_id(app, i) else { return false };
    let name = name.trim_end().to_string();
    let drive = matches!(app.tab().loc, Loc::Computer) && app.tab().entries[i].full.is_some();
    if (name.is_empty() && !drive) || edit_name(app, i).as_deref() == Some(name.as_str()) {
        return true;
    }
    let (owner, from) = (app.hwnd.0 as isize, app.tab().loc.clone());
    crate::bg::run(
        app,
        move || unsafe {
            let w = crate::fsys::wide(&name);
            let _away = crate::preview::let_go(fs_path(&id).as_deref());
            let f = id.parent().and_then(|p| folder(&p)).ok_or_else(|| Error::from(E_FAIL))?;
            f.SetNameOf(Some(HWND(owner as *mut c_void)), id.last(), PCWSTR(w.as_ptr()), SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FOREDITING.0), None).map(|_| name)
        },
        move |app, r| match r {
            Ok(_) if drive => crate::win::check_drives(),
            Ok(name) => {
                crate::undo::barrier("přejmenování");
                crate::panes::showing(app, &from, |app| app.reload(Some(&name)));
            }
            // The user said no to Windows' own question.
            Err(e) if e.code().0 as u32 == 0x8007_04C7 || e.code() == E_ABORT => {}
            Err(e) => app.fail(&format!("Přejmenování se nepodařilo ({}).", e.message())),
        },
    );
    true
}

/// The folders in a shell place. On a worker.
pub fn subfolders(id: &ShellId, hidden: bool) -> Vec<(String, Loc)> {
    let dirs = list(HWND::default(), id, hidden).unwrap_or_default().into_iter().filter(|e| e.is_dir);
    dirs.filter_map(|e| match (e.full, e.shell) {
        (Some(p), _) => Some((e.name, Loc::Folder(p))),
        (None, Some(id)) => Some((e.name.clone(), Loc::Shell { id, name: e.name })),
        _ => None,
    })
    .collect()
}

/// The context menu of a place's empty space.
pub fn background(owner: HWND, id: &ShellId) -> Option<IContextMenu> {
    let f = folder(id)?;
    let cm = unsafe { f.CreateViewObject(owner).ok()? };
    crate::shell::site::set(&cm, &f);
    Some(cm)
}

/// Starts listing the tab's shell location; results arrive as WM_APP_SHELLLIST.
pub fn start_list(app: &mut App) {
    let Loc::Shell { id, .. } = app.tab().loc.clone() else { return };
    let hidden = app.prefs.show_hidden;
    let hwnd = app.hwnd.0 as usize;
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let req = LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    app.tab_mut().shell_req = req;
    if app.offscreen {
        let r = list(HWND::default(), &id, hidden);
        learn(&id);
        finish(app, Listed { id, req, result: r });
        return;
    }
    // No window yet: open_window lists again once it exists.
    if app.hwnd.is_invalid() {
        return;
    }
    app.tab_mut().loading = true;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = list(HWND(hwnd as *mut c_void), &id, hidden);
        learn(&id);
        #[cfg(debug_assertions)]
        fake_slow();
        let b = Box::into_raw(Box::new(Listed { id, req, result }));
        if PostMessageW(Some(HWND(hwnd as *mut c_void)), crate::win::WM_APP_SHELLLIST, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
        CoUninitialize();
    });
}

/// Debug builds: FM_FAKE_SLOW_PLACE=3000, the first shell place listed takes so many ms.
#[cfg(debug_assertions)]
fn fake_slow() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if let Some(ms) = std::env::var("FM_FAKE_SLOW_PLACE").ok().and_then(|v| v.parse().ok()) {
        let mut first = false;
        ONCE.call_once(|| first = true);
        if first {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

pub fn message(app: &mut App, l: LPARAM) {
    let listed = unsafe { Box::from_raw(l.0 as *mut Listed) };
    finish(app, *listed);
    app.invalidate();
}

fn finish(app: &mut App, listed: Listed) {
    // Hidden tabs showing this place list again when shown (the reply goes to the pane that asked).
    let shown: Vec<usize> = crate::panes::shown(app).collect();
    let its = |t: &crate::app::Tab| matches!(&t.loc, Loc::Shell { id, .. } if *id == listed.id);
    for (k, t) in app.tabs.iter_mut().enumerate() {
        t.stale |= !shown.contains(&k) && its(t);
    }
    // An older listing may take longer than the one after it: what it read is gone by now.
    if let Some(k) = shown.into_iter().find(|&k| app.tabs[k].shell_req == listed.req && its(&app.tabs[k])) {
        crate::panes::with_pane(app, k, |app| take(app, listed));
    }
}

fn take(app: &mut App, listed: Listed) {
    // Not under a press or band (their rows would change): flush_deferred lists again.
    if app.busy() {
        app.tab_mut().stale = true;
        return;
    }
    let folders_first = app.prefs.folders_first;
    let t = app.tab_mut();
    t.loading = false;
    // Where the user came up from (App::up), by name.
    let select = t.pending_select.take();
    // By shell ID: display names repeat (several deleted "report.docx" in the Bin).
    let keep: std::collections::HashSet<ShellId> = t.sel.indices().iter().filter_map(|&i| t.entries.get(i).and_then(|e| e.shell.clone())).collect();
    let was = t.sel.focus;
    let focus = was.and_then(|i| t.entries.get(i)).and_then(|e| e.shell.clone());
    match listed.result {
        Ok(mut v) => {
            crate::listsort::Order::of(t, folders_first).sort(&mut v, std::path::Path::new(""));
            t.entries = v;
            crate::search::narrow(t);
            if let Some(name) = &select {
                crate::sieve::also(t, name);
            }
            crate::sieve::narrow(t);
            t.error = None;
        }
        Err(e) => {
            t.entries.clear();
            crate::sieve::narrow(t);
            t.error = Some(e);
        }
    }
    crate::groups::apply(t, folders_first);
    t.icon_idx = vec![i32::MIN; t.entries.len()];
    t.sel = crate::sel::Selection::new(t.entries.len());
    let again: Vec<usize> = t.entries.iter().enumerate().filter(|(_, e)| e.shell.as_ref().is_some_and(|s| keep.contains(s))).map(|(i, _)| i).collect();
    if !again.is_empty() {
        t.sel.set_many(again, &[]);
    }
    if let Some(i) = focus.and_then(|f| t.entries.iter().position(|e| e.shell.as_ref() == Some(&f))) {
        t.sel.focus = Some(i);
        t.sel.anchor = Some(i);
    }
    if let Some(i) = select.and_then(|n| t.entries.iter().position(|e| e.name == n)) {
        t.sel.select_only(i);
        t.reveal_on_load = true;
    }
    // The bar of the Bin or an archive.
    app.relayout();
    app.come_back();
    app.stay_near(was);
    // Only after a regroup or view change, not on every watcher refresh.
    if std::mem::take(&mut app.tab_mut().reveal_on_load) {
        app.reveal_focus();
    }
    app.deselect_folded();
    crate::trace::look(app);
}

/// The place entry `i` of the shown list is; None for what is not a folder.
pub fn loc_of(app: &App, i: usize) -> Option<Loc> {
    let t = app.tab();
    if let Some(loc) = t.usage_of(i) {
        return Some(loc);
    }
    let e = t.entries.get(i).filter(|e| e.is_dir)?;
    match (&e.shell, &e.full) {
        // An item of the disk seen through the shell (a network share, a library's folder).
        (Some(_), Some(p)) => Some(Loc::Folder(p.clone())),
        (Some(id), None) => Some(Loc::Shell { id: id.clone(), name: e.name.clone() }),
        (None, _) => Some(Loc::Folder(t.path_of(i))),
    }
}

/// Runs an item's default verb, on a thread of its own.
pub fn launch(hwnd: HWND, id: ShellId) {
    let (owner, op) = (hwnd.0 as isize, crate::win::OpGuard::new());
    std::thread::spawn(move || unsafe {
        let _op = op;
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC,
            hwnd: HWND(owner as *mut c_void),
            lpIDList: id.as_ptr() as *mut c_void,
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut sei);
        CoUninitialize();
    });
}

/// Live refresh: the shell tells us when the location changes (items deleted to the bin, a
/// device appears). Returns the registration to pass to `unwatch`.
pub fn watch(hwnd: HWND, id: &ShellId) -> u32 {
    let entry = SHChangeNotifyEntry { pidl: id.as_ptr() as *mut ITEMIDLIST, fRecursive: false.into() };
    unsafe {
        SHChangeNotifyRegister(
            hwnd,
            SHCNRF_ShellLevel | SHCNRF_InterruptLevel,
            SHCNE_ALLEVENTS.0 as i32,
            crate::win::WM_APP_FS,
            1,
            &entry,
        )
    }
}

pub fn unwatch(reg: u32) {
    if reg != 0 {
        unsafe {
            let _ = SHChangeNotifyDeregister(reg);
        }
    }
}

/// Icon index for an item that has no plain path.
pub fn icon_index(id: &ShellId) -> i32 {
    let mut sfi = SHFILEINFOW::default();
    unsafe {
        let ok = SHGetFileInfoW(
            PCWSTR(id.as_ptr() as *const u16),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_PIDL | SHGFI_SYSICONINDEX,
        );
        if ok == 0 { -1 } else { sfi.iIcon }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sidebar_asks_the_shell_for_its_places_once() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        for place in [recycle_bin, network] {
            // (Another test may have them asked again just between the two.)
            let once = || {
                let [a, b] = [place(), place()].map(|l| if let Some(Loc::Shell { id, .. }) = l { id } else { panic!() });
                std::ptr::eq(a.as_ptr(), b.as_ptr())
            };
            assert!((0..100).any(|_| once()));
        }
    }

    /// The user may have renamed the Bin since: after F5 or a change of a drive it is asked again.
    #[test]
    fn a_place_of_windows_can_get_another_name() {
        let _ = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
        let id = |l: Option<Loc>| if let Some(Loc::Shell { id, .. }) = l { id } else { panic!() };
        let was = id(recycle_bin());
        crate::fsys::recheck_names();
        assert!(!std::ptr::eq(was.as_ptr(), id(recycle_bin()).as_ptr()));
    }

    /// Both panes show the same shell place, each with a listing of its own under way.
    #[test]
    fn a_place_goes_to_the_pane_that_asked() {
        let (mut app, d) = crate::panes::tests::real("place");
        let id = ShellId::parse(&d.join("b").to_string_lossy()).unwrap();
        for (k, req) in [(0, 900_001), (1, 900_002)] {
            app.tabs[k].loc = Loc::Shell { id: id.clone(), name: "b".into() };
            app.tabs[k].shell_req = req;
        }
        app.relayout();
        let entries = |n| crate::fsys::list_dir(&d.join("b"), false).unwrap().into_iter().take(n).collect::<Vec<_>>();
        let rows = |app: &App| [0, 1].map(|k| app.tabs[k].entries.len());
        finish(&mut app, Listed { id: id.clone(), req: 900_002, result: Ok(entries(2)) });
        assert_eq!((rows(&app), app.cur), ([3, 2], 0));
        finish(&mut app, Listed { id: id.clone(), req: 900_001, result: Ok(entries(1)) });
        assert_eq!(rows(&app), [1, 2]);
        // An older one is nobody's.
        finish(&mut app, Listed { id, req: 900_000, result: Ok(Vec::new()) });
        assert_eq!(rows(&app), [1, 2]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Renamed on a phone while a filter is on.
    #[test]
    fn a_renamed_item_stays_in_sight_under_a_filter() {
        let id = ShellId::parse(r"C:\Windows").unwrap();
        let mut app = App::new(Loc::Folder(r"Q:\a".into()));
        app.offscreen = true;
        let t = app.tab_mut();
        (t.loc, t.view) = (Loc::Shell { id: id.clone(), name: "Telefon".into() }, crate::app::View::List);
        let comes = |app: &mut App, names: [&str; 2]| {
            app.tab_mut().shell_req = 910_001;
            finish(app, Listed { id: id.clone(), req: 910_001, result: Ok(names.map(crate::app::tests::test_entry).to_vec()) });
        };
        comes(&mut app, ["auto.jpg", "vlak.jpg"]);
        crate::sieve::set(&mut app, crate::fsys::SortKey::Name, vec!["A–H".into()]);
        assert_eq!(app.tab().entries.len(), 1);
        app.tab_mut().pending_select = Some("vylet.jpg".into());
        comes(&mut app, ["vylet.jpg", "vlak.jpg"]);
        assert_eq!((app.tab().entries.len(), app.tab().focused_name().as_deref()), (1, Some("vylet.jpg")));
    }

    /// Out of an archive and into it, the way Ctrl+C and Ctrl+V go (without the clipboard).
    #[test]
    fn files_go_out_of_a_zip_and_into_it() {
        let d = std::env::temp_dir().join(format!("fm-zipin-{}", std::process::id()));
        std::fs::create_dir_all(d.join("ven")).unwrap();
        let (z, f) = (d.join("a.zip"), d.join("ahoj.txt"));
        std::fs::write(&z, [&b"PK\x05\x06"[..], &[0; 18]].concat()).unwrap();
        std::fs::write(&f, "ahoj").unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = OleInitialize(None);
                let none = HWND::default();
                let zip = ShellId::parse(&z.to_string_lossy()).unwrap();
                let file = ShellId::parse(&f.to_string_lossy()).unwrap();
                let to = drop_target(none, &zip).unwrap();
                assert!(crate::archive::hand_over(Some(&z), || put(&to, &ui_object(none, &[file]).unwrap(), false).is_ok()), "packed");
                let inside = list(none, &zip, false).unwrap().remove(0);
                assert_eq!((inside.name.as_str(), inside.full.clone()), ("ahoj.txt", None));
                // Nothing taken: said so, and at once.
                assert!(!crate::archive::hand_over(Some(&z), || false));
                let to = crate::shell::folder_target(none, &d.join("ven")).unwrap();
                // (Alone: a test in win/launch.rs plays Windows' threads.)
                let _turn = crate::archive::turn();
                assert!(crate::archive::hand_over(None, || put(&to, &ui_object(none, &[inside.shell.unwrap()]).unwrap(), false).is_ok()));
                assert_eq!(std::fs::read(d.join(r"ven\ahoj.txt")).unwrap(), b"ahoj", "unpacked by the time it says so");
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A phone has only an ID and what is selected with it a path. The shell takes IDs together
    /// only from one folder, and to make them of paths may wait for a disk or a server.
    #[test]
    fn a_phone_goes_along_with_drives_only() {
        let far = crate::fsys::free_drive(7);
        crate::fsys::hangs(&far, true);
        let c = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap()));
        let (folder, file, share) = (PathBuf::from(r"C:\Windows"), PathBuf::from(r"C:\Windows\System32\notepad.exe"), PathBuf::from(r"\\localhost\filmy"));
        let row = |p: &PathBuf| Entry { is_dir: *p != file, attrs: 0x10, ..crate::fsys::bare_entry(p) };
        // An ID right under "Tento počítač", as a phone's is.
        let phone = Entry { name: "Telefon".into(), full: None, shell: ShellId::parse(&c.to_string_lossy()), ..row(&c) };
        for loc in [Loc::Home, Loc::Computer] {
            let mut app = crate::home::tests::page(&[], &[]);
            app.tab_mut().loc = loc.clone();
            app.tab_mut().entries = std::iter::once(phone.clone()).chain([&c, &folder, &file, &share, &far].map(row)).collect();
            let mut picked = |rows: &[usize]| {
                app.tab_mut().sel = crate::sel::Selection::new(6);
                app.tab_mut().sel.set_many(rows.iter().copied(), &[]);
                assert_eq!((selected_files(&app).is_some(), rows), (loc == Loc::Home && !rows.contains(&0) && !rows.contains(&1), rows));
                match selection(&app).unwrap() {
                    Sel::Paths(p) => {
                        assert_eq!(left_out(&app).as_deref(), rows.contains(&0).then_some("Bez cesty na disku, vynecháno: Telefon."));
                        Ok(p)
                    }
                    Sel::Ids(ids) => {
                        assert!(ids.iter().all(|i| i.parent() == ids[0].parent()), "{rows:?}");
                        assert_eq!(left_out(&app), None, "{rows:?}");
                        Err(ids.len())
                    }
                }
            };
            assert_eq!(picked(&[0]), Err(1), "{loc:?}");
            // (Another test may just be asking C: for its space.)
            assert!((0..2000).any(|_| picked(&[0, 1]) == Err(2) || { std::thread::sleep(std::time::Duration::from_millis(10)); false }), "{loc:?}");
            assert_eq!(picked(&[2, 3]), Ok(vec![folder.clone(), file.clone()]));
            // With anything else the phone stays out of it.
            assert_eq!(picked(&[0, 2, 3]), Ok(vec![folder.clone(), file.clone()]));
            assert_eq!(picked(&[0, 1, 2]), Ok(vec![c.clone(), folder.clone()]));
            assert_eq!(picked(&[0, 4]), Ok(vec![share.clone()]), "a share is no drive of this computer");
            assert_eq!(picked(&[0, 1, 5]), Ok(vec![c.clone(), far.clone()]), "it does not answer");
        }
        crate::fsys::hangs(&far, false);
    }

    /// F2 in an archive says why nothing happens, for one item and for more; the ⋯ menu offers it for none.
    #[test]
    fn renaming_in_an_archive_says_why_not() {
        let _ = unsafe { OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-zipren-{}", std::process::id()));
        std::fs::create_dir_all(d.join("in")).unwrap();
        let zip = d.join("a.zip");
        std::fs::write(d.join("in/x.txt"), "x").unwrap();
        std::fs::write(d.join("in/y.txt"), "y").unwrap();
        let ok = crate::helper::quiet(r"C:\Windows\System32\tar.exe").args(["-a", "-cf", "a.zip", "-C", "in", "x.txt", "y.txt"]).current_dir(&d).status().unwrap();
        assert!(ok.success());
        let id = ShellId::parse(&zip.to_string_lossy()).unwrap();
        learn(&id);
        let mut app = App::new(Loc::Shell { name: "a.zip".into(), id: id.clone() });
        app.offscreen = true;
        app.fill(list(HWND::default(), &id, false).unwrap());
        assert_eq!(app.tab().entries.len(), 2);
        for rows in [&[0][..], &[0, 1]] {
            app.tab_mut().sel.clear();
            app.tab_mut().sel.set_many(rows.iter().copied(), &[]);
            crate::win::begin_rename(&mut app);
            assert_eq!(app.status_note.take().unwrap().text, "V archivu nelze přejmenovávat. Nejdřív ho rozbalte.", "{rows:?}");
            crate::shell::menudev::log();
            ASKED.set(0);
            crate::shell::more_menu(&mut app);
            let log = crate::shell::menudev::log();
            assert_eq!(ASKED.get(), 0, "a phone or an archive on a server may let the window wait");
            assert!(log.contains("Trvale odstranit… | Delete") && !log.contains("do koše"), "it goes nowhere it could come back from: {log}");
            assert!(log.lines().any(|l| l.starts_with("Přejmenovat") && l.contains("šedá")) && log.lines().any(|l| l.starts_with("Kopírovat |") && !l.contains("šedá")), "{log}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A damaged archive says so in fm's words: no box of Windows', no "unspecified error". What is only
    /// locked or gone is told apart.
    #[test]
    fn a_damaged_archive_says_so() {
        use std::os::windows::fs::OpenOptionsExt;
        let _ = unsafe { OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-zipbad-{}", std::process::id()));
        std::fs::create_dir_all(d.join("in")).unwrap();
        std::fs::write(d.join("in/x.txt"), "x".repeat(5000)).unwrap();
        for (a, says) in [("a.zip", "Archiv nelze otevřít. Může být poškozený."), ("a.7z", "Archiv nelze otevřít. Může být poškozený nebo zašifrovaný."), ("a.tar.gz", "Archiv nelze otevřít. Může být poškozený.")] {
            assert!(crate::helper::quiet(r"C:\Windows\System32\tar.exe").args(["-a", "-cf", a, "-C", "in", "x.txt"]).current_dir(&d).status().unwrap().success());
            let p = d.join(a);
            let read = || list(HWND::default(), &ShellId::parse(&p.to_string_lossy()).unwrap(), false).map(|v| v.len());
            assert_eq!(read(), Ok(1), "{a}");
            let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
            assert!(read().is_err_and(|e| e.starts_with("Archiv nelze otevřít: ") && !e.contains("..")), "{a}");
            drop(lock);
            let v = std::fs::read(&p).unwrap();
            std::fs::write(&p, &v[..v.len() / 2]).unwrap();
            assert_eq!(read().unwrap_err(), says);
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Windows makes no folder in an archive: fm says so, without a dialog of Windows' own.
    #[test]
    fn a_place_that_takes_no_new_folder_is_told_apart() {
        let _ = unsafe { OleInitialize(None) };
        let d = std::env::temp_dir().join(format!("fm-zipdir-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.zip"), [&b"PK\x05\x06"[..], &[0; 18]].concat()).unwrap();
        for (at, says) in [("a.zip", Some("Tady nelze vytvořit složku.")), ("", None)] {
            let id = ShellId::parse(d.join(at).to_string_lossy().trim_end_matches('\\')).unwrap();
            let mut app = App::new(Loc::Shell { name: "x".into(), id });
            app.offscreen = true;
            assert!(new_folder(&mut app));
            assert_eq!(app.status_note.take().map(|n| n.text).as_deref(), says);
        }
        assert!(d.join("Nová složka").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
