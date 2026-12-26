//! Shell ID lists for files, and what the shell builds from them: data objects, menus, drop
//! targets. Made without asking the disk per item, so thousands of items cost milliseconds.
use super::*;
use crate::shellns::ShellId;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_core::implement;

pub(super) struct Pidl(pub(super) *mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) };
    }
}

/// What a listing already knows about an item: the shell takes it instead of asking the disk.
#[implement(IFileSystemBindData)]
struct Known(Cell<WIN32_FIND_DATAW>);

#[allow(non_snake_case)]
impl IFileSystemBindData_Impl for Known_Impl {
    fn SetFindData(&self, p: *const WIN32_FIND_DATAW) -> Result<()> {
        unsafe { self.0.set(*p) };
        Ok(())
    }
    fn GetFindData(&self, p: *mut WIN32_FIND_DATAW) -> Result<()> {
        unsafe { *p = self.0.get() };
        Ok(())
    }
}

/// Without the `\\?\` in front, unless it is all that says what it is (`\\?\Volume{…}\`).
pub fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let cut = |n: usize, head: &str| [OsStr::new(head), &OsString::from_wide(&p.as_os_str().encode_wide().skip(n).collect::<Vec<_>>())].into_iter().collect::<OsString>().into();
    match (s.starts_with(r"\\?\UNC\"), s.starts_with(r"\\?\")) {
        (true, _) => cut(8, r"\\"),
        (_, true) if s.as_bytes().get(5) == Some(&b':') => cut(4, ""),
        _ => p.to_path_buf(),
    }
}

/// The shell hands out short names (`SLOKA-~1`) for paths over MAX_PATH; this is the real one.
/// The item itself may be gone by now, then at least its folder is written out.
pub fn long_form(p: &Path) -> PathBuf {
    if !p.to_string_lossy().contains('~') {
        return p.to_path_buf();
    }
    let mut w = fsys::wide_os(p);
    if !p.to_string_lossy().starts_with(r"\\") {
        w.splice(..0, r"\\?\".encode_utf16());
    }
    let mut buf = vec![0u16; 32_768];
    let n = unsafe { GetLongPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
    if n > 0 && n < buf.len() {
        return fsys::named(Path::new(&OsString::from_wide(&buf[..n])));
    }
    match (p.parent(), p.file_name()) {
        (Some(d), Some(n)) => long_form(d).join(n),
        _ => p.to_path_buf(),
    }
}

/// The ID list of one path. One that the shell's parser refuses (over MAX_PATH where long paths are not
/// turned on, a folder called "con") is built from its parent. None for an [`fsys::odd`] one: the shell
/// writes it down as it is and then takes its twin.
pub(super) fn pidl(p: &Path) -> Option<Pidl> {
    if fsys::odd(p) {
        return None;
    }
    let p = plain(p);
    let w = fsys::wide_os(&p);
    let mut out: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe {
        if SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut out, 0, None).is_ok() {
            return Some(Pidl(out));
        }
        let data = find_data(&p)?;
        let parent = pidl(p.parent()?)?;
        let child = child_id(&bind(&parent)?, p.file_name()?, data)?;
        let abs = ILCombine(Some(parent.0), Some(child.0));
        (!abs.is_null()).then_some(Pidl(abs))
    }
}

fn bind(dir: &Pidl) -> Option<IShellFolder> {
    unsafe { SHBindToObject(None, dir.0, None).ok() }
}

fn child_id(folder: &IShellFolder, name: &OsStr, data: WIN32_FIND_DATAW) -> Option<Pidl> {
    unsafe {
        let bc = CreateBindCtx(0).ok()?;
        let known: IFileSystemBindData = Known(Cell::new(data)).into();
        bc.RegisterObjectParam(STR_FILE_SYS_BIND_DATA, &known).ok()?;
        let w = fsys::wide_os(name);
        let mut id: *mut ITEMIDLIST = std::ptr::null_mut();
        folder.ParseDisplayName(HWND::default(), &bc, PCWSTR(w.as_ptr()), None, &mut id, std::ptr::null_mut()).ok()?;
        Some(Pidl(id))
    }
}

pub(super) fn find_data(p: &Path) -> Option<WIN32_FIND_DATAW> {
    let mut a = WIN32_FILE_ATTRIBUTE_DATA::default();
    let w = fsys::wide_path(p);
    unsafe { GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, (&mut a as *mut WIN32_FILE_ATTRIBUTE_DATA).cast()).ok()? };
    Some(WIN32_FIND_DATAW {
        dwFileAttributes: a.dwFileAttributes,
        ftCreationTime: a.ftCreationTime,
        ftLastAccessTime: a.ftLastAccessTime,
        ftLastWriteTime: a.ftLastWriteTime,
        nFileSizeHigh: a.nFileSizeHigh,
        nFileSizeLow: a.nFileSizeLow,
        ..Default::default()
    })
}

struct Folder {
    id: Pidl,
    folder: IShellFolder,
    children: Vec<Pidl>,
}

/// ID lists of items from any folders, and the ones that are not there any more.
pub(super) struct Ids {
    folders: Vec<Folder>,
    pub missing: Vec<PathBuf>,
}

/// More items than this from one folder: list the folder once instead of asking for each.
const LIST_FROM: usize = 16;

pub(super) fn ids(paths: &[PathBuf]) -> Ids {
    let mut out = Ids { folders: Vec::new(), missing: Vec::new() };
    let mut order: Vec<PathBuf> = Vec::new();
    let mut by: HashMap<PathBuf, Vec<&PathBuf>> = HashMap::new();
    for p in paths {
        let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
        by.entry(dir.clone()).or_insert_with(|| {
            order.push(dir);
            Vec::new()
        }).push(p);
    }
    for dir in order {
        let (odd, items): (Vec<&PathBuf>, Vec<&PathBuf>) = by[&dir].iter().partition(|p| fsys::odd(p));
        out.missing.extend(odd.into_iter().cloned());
        if items.is_empty() {
            continue;
        }
        if fsys::hung(items[0]) {
            out.missing.extend(items.iter().map(|p| p.to_path_buf()));
            continue;
        }
        // Drive roots and shares are children of This PC or Network, not of a folder. And OneDrive's
        // own folder cannot be opened while its client is off, but the shell still finds what is
        // in it (Dokumenty, Plocha, Obrázky).
        let parent = if dir.as_os_str().is_empty() { None } else { pidl(&dir).and_then(|id| bind(&id).map(|f| (id, f))) };
        let Some((id, folder)) = parent else {
            for p in items.iter() {
                match pidl(p).and_then(|full| split_last(&full)) {
                    Some(f) => out.folders.push(f),
                    None => out.missing.push(p.to_path_buf()),
                }
            }
            continue;
        };
        let listed: Option<HashMap<String, WIN32_FIND_DATAW>> = (items.len() > LIST_FROM)
            .then(|| fsys::list_dir(&dir, true).ok())
            .flatten()
            .map(|v| v.into_iter().map(|e| (ops::key(Path::new(e.full.as_ref().and_then(|p| p.file_name()).unwrap_or(OsStr::new(&e.name)))), entry_data(&e))).collect());
        let mut children = Vec::with_capacity(items.len());
        for p in items.iter() {
            let name = p.file_name().unwrap_or_default();
            let data = match &listed {
                Some(m) => m.get(&ops::key(Path::new(name))).copied(),
                None => find_data(p),
            };
            match data.and_then(|d| child_id(&folder, name, d)) {
                Some(c) => children.push(c),
                None => out.missing.push(p.to_path_buf()),
            }
        }
        if !children.is_empty() {
            out.folders.push(Folder { id, folder, children });
        }
    }
    out
}

fn entry_data(e: &Entry) -> WIN32_FIND_DATAW {
    let time = |t: u64| FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    WIN32_FIND_DATAW {
        dwFileAttributes: e.attrs & !crate::overlay::LINK,
        ftCreationTime: time(e.created),
        ftLastWriteTime: time(e.modified),
        nFileSizeHigh: (e.size >> 32) as u32,
        nFileSizeLow: e.size as u32,
        ..Default::default()
    }
}

fn split_last(full: &Pidl) -> Option<Folder> {
    unsafe {
        let child = Pidl(ILClone(ILFindLastID(full.0)));
        let id = Pidl(ILClone(full.0));
        let _ = ILRemoveLastID(Some(id.0));
        let folder = bind(&id)?;
        Some(Folder { id, folder, children: vec![child] })
    }
}

impl Ids {
    pub fn count(&self) -> usize {
        self.folders.iter().map(|f| f.children.len()).sum()
    }

    fn absolute(&self) -> Vec<Pidl> {
        self.folders
            .iter()
            .flat_map(|f| f.children.iter().map(|c| Pidl(unsafe { ILCombine(Some(f.id.0), Some(c.0)) })))
            .collect()
    }

    /// The items' COM object (menu, data object, drop target) when they share a folder.
    fn of_one_folder<T: Interface>(&self, hwnd: HWND) -> Option<T> {
        let [f] = &self.folders[..] else { return None };
        let c: Vec<*const ITEMIDLIST> = f.children.iter().map(|p| p.0 as *const _).collect();
        unsafe { f.folder.GetUIObjectOf(hwnd, &c, None).ok() }
    }

    pub fn data_object(&self, hwnd: HWND) -> Option<IDataObject> {
        self.lists().data_object(hwnd)
    }

    pub fn lists(&self) -> Lists {
        Lists { ids: self.absolute().iter().map(|p| ShellId::from_raw(p.0)).collect(), one: self.folders.len() < 2, away: self.away() }
    }

    /// Why one of those that were not found cannot be reached (an error of Windows, or of [`ops::mistaken`]):
    /// it may be there.
    pub fn away(&self) -> Option<u32> {
        let mut ways = fsys::Ways::default();
        self.missing.iter().find_map(|p| ops::mistaken(p).map(|h| h.0 as u32).or_else(|| ways.blocked(p)))
    }

    pub fn menu(&self, hwnd: HWND, dirs: usize) -> Option<IContextMenu> {
        if self.folders.len() < 2 {
            return self.of_one_folder(hwnd);
        }
        let abs = self.absolute();
        let list: Vec<*const ITEMIDLIST> = abs.iter().map(|p| p.0 as *const _).collect();
        let classes: &[PCWSTR] = match dirs {
            0 => &[w!("*"), w!("AllFilesystemObjects")],
            n if n == list.len() => &[w!("Directory"), w!("Folder"), w!("AllFilesystemObjects")],
            _ => &[w!("AllFilesystemObjects")],
        };
        let desktop = 0u32;
        unsafe {
            let keys: Vec<HKEY> = classes
                .iter()
                .filter_map(|c| {
                    let mut k = HKEY::default();
                    RegOpenKeyExW(HKEY_CLASSES_ROOT, *c, None, KEY_READ, &mut k).is_ok().then_some(k)
                })
                .collect();
            let mut d = DEFCONTEXTMENU {
                hwnd,
                pidlFolder: &desktop as *const u32 as *mut ITEMIDLIST,
                psf: std::mem::ManuallyDrop::new(SHGetDesktopFolder().ok()),
                cidl: list.len() as u32,
                apidl: list.as_ptr() as _,
                cKeys: keys.len() as u32,
                aKeys: keys.as_ptr(),
                ..Default::default()
            };
            let cm = SHCreateDefaultContextMenu(&d).ok();
            std::mem::ManuallyDrop::drop(&mut d.psf);
            for k in keys {
                let _ = RegCloseKey(k);
            }
            cm
        }
    }
}

/// The items as plain ID lists: a worker makes them, which takes a look at the disk, and the UI
/// thread uses them without another one.
#[derive(Clone)]
pub(super) struct Lists {
    ids: Vec<ShellId>,
    /// All from one folder.
    one: bool,
    /// As [`Ids::away`].
    pub away: Option<u32>,
}

impl Lists {
    pub fn count(&self) -> usize {
        self.ids.len()
    }

    pub fn data_object(&self, hwnd: HWND) -> Option<IDataObject> {
        if self.one {
            return crate::shellns::ui_object(hwnd, &self.ids);
        }
        // Items of several folders are given relative to the desktop, the empty ID list.
        let list: Vec<*const ITEMIDLIST> = self.ids.iter().map(ShellId::as_ptr).collect();
        let desktop = 0u32;
        unsafe { SHCreateDataObject(Some(&desktop as *const u32 as *const ITEMIDLIST), Some(&list), None).ok() }
    }
}

/// Explorer's menu for `paths`, wherever they live; items that are gone are left out.
pub(super) fn item_cm(hwnd: HWND, paths: &[PathBuf]) -> Option<IContextMenu> {
    let i = ids(paths);
    let dirs = if i.folders.len() < 2 { 0 } else { paths.iter().filter(|p| p.is_dir()).count() };
    i.menu(hwnd, dirs)
}

/// The shell's drop target for dropping onto `path` (into a folder or drive, onto an app or a .zip).
pub fn drop_target(hwnd: HWND, path: &Path) -> Option<IDropTarget> {
    ids(&[path.to_path_buf()]).of_one_folder(hwnd)
}

/// The shell's data object for `paths` (what the clipboard and a drag carry), from any folders.
pub fn data_object(hwnd: HWND, paths: &[PathBuf]) -> Option<IDataObject> {
    ids(paths).data_object(hwnd)
}

/// Why the shell knows nothing at `p`: its name, or what its disk or server says of it.
pub(super) fn not_found(p: &Path) -> Error {
    if let Some(hr) = ops::mistaken(p) {
        return Error::from_hresult(hr);
    }
    std::fs::symlink_metadata(p).err().map_or_else(|| E_FAIL.into(), Error::from)
}

/// Shell items for an IFileOperation. The folder they share is looked up once: that is what
/// takes the time with thousands of them.
#[derive(Default)]
pub(super) struct Items {
    folder: Option<(PathBuf, Pidl, IShellFolder)>,
}

impl Items {
    pub fn get(&mut self, p: &Path) -> Result<IShellItem> {
        if let Some(hr) = ops::mistaken(p) {
            return Err(Error::from_hresult(hr));
        }
        // The parent may forbid the look the parser takes, but not the operation itself.
        let id = find_data(p).and_then(|data| {
            let Some(dir) = p.parent() else { return pidl(p) };
            if self.folder.as_ref().is_none_or(|c| c.0 != dir) {
                let Some((id, folder)) = pidl(dir).and_then(|id| bind(&id).map(|f| (id, f))) else { return pidl(p) };
                self.folder = Some((dir.to_path_buf(), id, folder));
            }
            let (_, id, folder) = self.folder.as_ref()?;
            let c = child_id(folder, p.file_name()?, data)?;
            Some(Pidl(unsafe { ILCombine(Some(id.0), Some(c.0)) }))
        });
        let id = id.ok_or_else(|| not_found(p))?;
        unsafe { SHCreateItemFromIDList(id.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn hdrop(d: &IDataObject) -> Vec<PathBuf> {
        crate::droptarget::hdrop_paths(d)
    }

    #[test]
    fn data_object_takes_items_from_any_folder_and_skips_missing_ones() {
        let _ = unsafe { OleInitialize(None) };
        let root = std::env::temp_dir().join(format!("fm-ids-{}", std::process::id()));
        for d in ["a", "b", "Příliš žluťoučký"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let files = [root.join(r"a\1.txt"), root.join(r"b\2.txt"), root.join(r"Příliš žluťoučký\kůň.txt"), root.join(r"a\3.txt")];
        for f in &files {
            std::fs::write(f, "x").unwrap();
        }
        let mut want = files.to_vec();
        want.push(root.join(r"b\neni.txt"));
        let i = ids(&want);
        assert_eq!(i.count(), 4);
        assert_eq!(i.missing, [root.join(r"b\neni.txt")]);
        let mut got = hdrop(&i.data_object(HWND::default()).unwrap());
        got.sort();
        let mut all = files.to_vec();
        all.sort();
        assert_eq!(got, all);
        assert!(item_cm(HWND::default(), &files).is_some());
        // Many items of one folder: fast, and exactly those asked for.
        let many: Vec<PathBuf> = (0..3000).map(|k| root.join("a").join(format!("s{k}.txt"))).collect();
        for f in &many {
            std::fs::write(f, "").unwrap();
        }
        let t = std::time::Instant::now();
        let d = data_object(HWND::default(), &many).unwrap();
        println!("3000 items: {:?}", t.elapsed());
        assert_eq!(hdrop(&d).len(), 3000);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn long_paths_have_shell_items() {
        let _ = unsafe { OleInitialize(None) };
        let root = std::env::temp_dir().join(format!("fm-idl-{}", std::process::id()));
        let mut deep = root.clone();
        while deep.as_os_str().len() < 300 {
            deep.push("složka s dlouhým jménem 0123456789");
        }
        let long = |p: &Path| PathBuf::from(format!(r"\\?\{}", p.display()));
        std::fs::create_dir_all(long(&deep)).unwrap();
        let f = deep.join("soubor.txt");
        std::fs::write(long(&f), "x").unwrap();
        assert!(Items::default().get(&f).is_ok());
        assert_eq!(ids(&[f.clone(), root.join("neni")]).count(), 1);
        std::fs::remove_dir_all(long(&root)).unwrap();
    }
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod names_tests;
