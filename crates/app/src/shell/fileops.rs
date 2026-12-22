//! Clipboard, copy, move, delete, rename, new and duplicate.
use super::*;

/// File paths on the clipboard and whether they were cut (Preferred DropEffect = move).
/// None for anything that is not plain files (the shell's paste handles those).
pub(super) fn clipboard_files(hwnd: HWND) -> Option<(Vec<PathBuf>, bool)> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let read = || -> Option<(Vec<PathBuf>, bool)> {
            let h = GetClipboardData(15).ok()?; // CF_HDROP
            let drop = HDROP(h.0);
            let n = DragQueryFileW(drop, u32::MAX, None);
            let mut paths = Vec::new();
            for i in 0..n {
                let len = DragQueryFileW(drop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(drop, i, Some(&mut buf));
                paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
            }
            let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            let moving = GetClipboardData(fmt)
                .ok()
                .map(|g| {
                    let hg = HGLOBAL(g.0);
                    let p = GlobalLock(hg) as *const u32;
                    let v = if p.is_null() { 0 } else { *p };
                    let _ = GlobalUnlock(hg);
                    v & DROPEFFECT_MOVE.0 != 0
                })
                .unwrap_or(false);
            (!paths.is_empty()).then_some((paths, moving))
        };
        let r = read();
        let _ = CloseClipboard();
        r
    }
}

pub(super) fn can_paste() -> bool {
    unsafe { IsClipboardFormatAvailable(15).is_ok() } // CF_HDROP
}

pub fn paste(app: &mut App) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return;
    };
    if !can_paste() {
        app.note("Ve schránce nejsou žádné soubory.");
        return;
    }
    if let Some((paths, moving)) = clipboard_files(app.hwnd) {
        if !moving && paths.iter().all(|p| p.parent() == Some(dir.as_path())) {
            duplicate_into(app, &dir, paths);
        } else if moving && paths.iter().all(|p| p.parent() == Some(dir.as_path())) {
            // Cut and pasted back into the same folder: nothing to do.
        } else {
            file_op(app.hwnd, paths, Some(dir), if moving { Op::Move } else { Op::Copy }, true);
            if moving {
                // A cut is used up by its paste (Explorer).
                unsafe {
                    if OpenClipboard(Some(app.hwnd)).is_ok() {
                        let _ = EmptyClipboard();
                        let _ = CloseClipboard();
                    }
                }
            }
        }
        return;
    }
    if let Some(bg) = background_cm(app.hwnd, &dir) {
        unsafe {
            if let Ok(m) = CreatePopupMenu() {
                let _ = bg.QueryContextMenu(m, 0, SHELL_FIRST, SHELL_LAST, CMF_NORMAL);
                if !invoke_verb(&bg, app.hwnd, "paste") {
                    app.note("Vložení se nepodařilo.");
                }
                let _ = DestroyMenu(m);
            }
        }
    }
}

/// Explorer's "Copy as path": quoted full paths, one per line.
pub fn copy_path(app: &mut App) {
    let paths = app.tab().selected_paths();
    let text = if paths.is_empty() {
        app.tab()
            .loc
            .folder()
            .map(|d| format!("\"{}\"", d.display()))
            .unwrap_or_default()
    } else {
        paths
            .iter()
            .map(|p| format!("\"{}\"", p.display()))
            .collect::<Vec<_>>()
            .join("\r\n")
    };
    if set_clipboard_text(app.hwnd, &text) {
        app.note("Cesta zkopírována");
    }
}

pub(crate) fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    let w = wide(text);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let bytes = w.len() * 2;
        let ok = (|| -> Option<()> {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes).ok()?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(13, Some(HANDLE(h.0))).ok()?; // CF_UNICODETEXT
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// Deletes the selection to the Recycle Bin (or permanently with Shift), on a worker thread with
/// the shell's own progress and confirmation UI.
pub fn delete(app: &mut App, permanent: bool) {
    let paths = app.tab().selected_paths();
    if paths.is_empty()
        || !matches!(
            app.tab().loc,
            Loc::Folder(_) | Loc::Search { .. } | Loc::Recents | Loc::Tag(_)
        )
    {
        return;
    }
    if !permanent && app.prefs.ask_delete {
        let what = match &paths[..] {
            [p] => format!("položku „{}“", p.file_name().unwrap_or(p.as_os_str()).to_string_lossy()),
            v => format!("vybrané položky ({})", v.len()),
        };
        if !crate::win::confirm(app, &format!("Přesunout {what} do koše?")) {
            return;
        }
    }
    // Keep the cursor near where the deleted items were.
    let next = app.tab().sel.indices().last().map(|&i| i + 1);
    let next_name = next
        .and_then(|i| app.tab().entries.get(i))
        .map(|e| e.name.clone());
    file_op(
        app.hwnd,
        paths,
        None,
        if permanent {
            Op::DeletePermanent
        } else {
            Op::Recycle
        },
        true,
    );
    if let Some(n) = next_name {
        app.tab_mut().sel.clear();
        if let Some(i) = app.tab().entries.iter().position(|e| e.name == n) {
            app.tab_mut().sel.focus = Some(i);
        }
    }
}

#[derive(Clone, Copy)]
pub enum Op {
    Recycle,
    DeletePermanent,
    Copy,
    Move,
}

/// Runs an IFileOperation on its own STA thread; the shell shows progress, conflicts and errors.
/// With `record`, what actually happened goes onto the undo stack when it finishes.
pub fn file_op(owner: HWND, paths: Vec<PathBuf>, dest: Option<PathBuf>, op: Op, record: bool) {
    let owner_raw = owner.0 as usize;
    let hub = crate::win::hub().0 as usize;
    let guard = crate::win::OpGuard::new();
    std::thread::spawn(move || unsafe {
        let _guard = guard;
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let done = file_op_sync(HWND(owner_raw as *mut c_void), &paths, dest.as_deref(), op);
        if record {
            if let Some(op) = done {
                let b = Box::into_raw(Box::new(crate::undo::Done { op }));
                if PostMessageW(Some(HWND(hub as *mut c_void)), crate::win::WM_APP_OPDONE, WPARAM(0), LPARAM(b as isize)).is_err() {
                    drop(Box::from_raw(b));
                }
            }
        }
        CoUninitialize();
    });
}

/// The same, on the calling (STA) thread. Returns what happened, for undo.
pub fn file_op_sync(owner: HWND, paths: &[PathBuf], dest: Option<&Path>, op: Op) -> Option<crate::undo::Op> {
    let target = |p: &PathBuf| dest.zip(p.file_name()).map(|(d, n)| d.join(n));
    let existed: Vec<bool> = paths.iter().map(|p| target(p).is_some_and(|t| t.exists())).collect();
    let run = || -> Result<()> {
        unsafe {
            let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            fo.SetOwnerWindow(owner)?;
            let flags = match op {
                Op::Recycle => FOF_ALLOWUNDO.0 as u32 | FOFX_RECYCLEONDELETE.0 | FOF_WANTNUKEWARNING.0 as u32,
                Op::DeletePermanent => FOF_WANTNUKEWARNING.0 as u32,
                Op::Copy | Op::Move => FOF_ALLOWUNDO.0 as u32 | FOF_NOCONFIRMMKDIR.0 as u32,
            };
            fo.SetOperationFlags(FILEOPERATION_FLAGS(flags))?;
            let dest_item: Option<IShellItem> = match dest {
                Some(d) => Some(SHCreateItemFromParsingName(PCWSTR(wide(&d.to_string_lossy()).as_ptr()), None)?),
                None => None,
            };
            for p in paths {
                let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide(&p.to_string_lossy()).as_ptr()), None)?;
                match op {
                    Op::Recycle | Op::DeletePermanent => fo.DeleteItem(&item, None)?,
                    Op::Copy => fo.CopyItem(&item, dest_item.as_ref(), PCWSTR::null(), None)?,
                    Op::Move => fo.MoveItem(&item, dest_item.as_ref(), PCWSTR::null(), None)?,
                }
            }
            fo.PerformOperations()
        }
    };
    if let Err(e) = run() {
        crate::prefs::log(&format!("file operation failed: {e}"));
    }
    match op {
        Op::Recycle => Some(crate::undo::Op::Recycled(paths.iter().filter(|p| !p.exists()).cloned().collect())),
        Op::DeletePermanent => None,
        Op::Move => Some(crate::undo::Op::Moved(
            paths
                .iter()
                .filter_map(|p| target(p).map(|t| (p.clone(), t)))
                .filter(|(p, t)| !p.exists() && t.exists())
                .collect(),
        )),
        Op::Copy => Some(crate::undo::Op::Created(
            paths
                .iter()
                .zip(existed)
                .filter_map(|(p, before)| target(p).filter(|t| !before && t.exists()))
                .collect(),
        )),
    }
}

pub fn rename(old: &Path, new_name: &str) -> std::result::Result<(), String> {
    rename_on_disk(old, new_name)?;
    crate::tags::renamed(old, &old.with_file_name(new_name));
    Ok(())
}

/// [`rename`] without the tags, which live on the UI thread: this may wait for the disk.
pub fn rename_on_disk(old: &Path, new_name: &str) -> std::result::Result<(), String> {
    fm_fs::validate_name(new_name).map_err(|e| e.to_string())?;
    let Some(parent) = old.parent() else {
        return Err("Kořen disku nelze přejmenovat.".into());
    };
    let new = parent.join(new_name);
    let (wo, wn) = (fsys::wide_path(old), fsys::wide_path(&new));
    unsafe {
        if let Err(e) = MoveFileExW(PCWSTR(wo.as_ptr()), PCWSTR(wn.as_ptr()), MOVE_FILE_FLAGS(0)) {
            let code = (e.code().0 & 0xFFFF) as u32;
            return Err(match code {
                183 | 80 => format!("Položka s názvem „{new_name}“ už existuje."),
                5 => "K přejmenování nemáte oprávnění.".into(),
                32 => "Soubor je otevřený v jiné aplikaci.".into(),
                _ => format!("Přejmenování se nepodařilo ({}).", e.message()),
            });
        }
        let event = if new.is_dir() {
            SHCNE_RENAMEFOLDER
        } else {
            SHCNE_RENAMEITEM
        };
        let (a, b) = (wide(&old.to_string_lossy()), wide(&new.to_string_lossy()));
        SHChangeNotify(
            event,
            SHCNF_PATHW,
            Some(a.as_ptr() as *const c_void),
            Some(b.as_ptr() as *const c_void),
        );
    }
    Ok(())
}

pub fn new_folder(app: &mut App) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        app.note("Tady nelze vytvořit složku.");
        return;
    };
    let to = dir.clone();
    crate::bg::run(app, move || fm_fs::create_new_dir(&to, "Nová složka"), move |app, made| folder_made(app, &dir, made));
}

fn folder_made(app: &mut App, dir: &Path, made: std::io::Result<PathBuf>) {
    match made {
        Ok(p) => {
            notify_created(&p, true);
            crate::undo::push(crate::undo::Op::Created(vec![p.clone()]));
            // A slow disk: the user went elsewhere meanwhile.
            if app.tab().loc.folder() != Some(dir) {
                return;
            }
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
            if app.tab().view == View::Columns || app.tab().view == View::Gallery {
                app.set_view(View::List);
            }
            app.reload(name.as_deref());
            crate::win::begin_rename(app);
        }
        Err(e) => app.note(&format!(
            "Složku nelze vytvořit: {}",
            crate::app::describe_io(&e)
        )),
    }
}

pub(super) fn notify_created(p: &Path, dir: bool) {
    let w = wide(&p.to_string_lossy());
    unsafe {
        SHChangeNotify(
            if dir { SHCNE_MKDIR } else { SHCNE_CREATE },
            SHCNF_PATHW,
            Some(w.as_ptr() as *const c_void),
            None,
        )
    };
}

/// Finder's "New Folder with Selection": creates a folder and moves the selection into it.
pub fn new_folder_with_selection(app: &mut App) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return;
    };
    let paths = app.tab().selected_paths();
    if paths.is_empty() {
        return;
    }
    match fm_fs::create_new_dir(&dir, "Nová složka s položkami") {
        Ok(p) => {
            notify_created(&p, true);
            crate::undo::push(crate::undo::Op::Group(vec![
                crate::undo::Op::Created(vec![p.clone()]),
                crate::undo::Op::Moved(
                    paths.iter().filter_map(|s| s.file_name().map(|n| (s.clone(), p.join(n)))).collect(),
                ),
            ]));
            file_op(app.hwnd, paths, Some(p.clone()), Op::Move, false);
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
            app.reload(name.as_deref());
            crate::win::begin_rename(app);
        }
        Err(e) => app.note(&crate::app::describe_io(&e)),
    }
}

/// Finder's Duplicate (Ctrl+D): "name - kopie.ext" next to the original, via the shell copy engine.
pub fn duplicate(app: &mut App) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        return;
    };
    let paths = app.tab().selected_paths();
    duplicate_into(app, &dir, paths);
}

/// Copies `paths` into `dir` as "name - kopie" (", 2", …), which is what copying an item into
/// its own folder does in Explorer. The copies go onto the undo stack.
pub(super) fn duplicate_into(app: &mut App, dir: &Path, paths: Vec<PathBuf>) {
    let mut made = Vec::new();
    let mut taken = names(dir);
    for p in paths {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_dir = p.is_dir();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 && !is_dir => (name[..i].to_string(), name[i + 1..].to_string()),
            _ => (name.clone(), String::new()),
        };
        let target = fm_fs::unique_name(
            |n| taken.contains(&n.to_lowercase()),
            &format!("{stem} - kopie"),
            &ext,
        );
        taken.insert(target.to_lowercase());
        made.push(dir.join(&target));
        std::thread::spawn({
            let (p, dir, owner) = (p.clone(), dir.to_path_buf(), app.hwnd.0 as usize);
            let guard = crate::win::OpGuard::new();
            move || unsafe {
                let _guard = guard;
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let run = || -> Result<()> {
                    let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
                    fo.SetOwnerWindow(HWND(owner as *mut c_void))?;
                    fo.SetOperationFlags(FILEOPERATION_FLAGS(FOF_ALLOWUNDO.0 as u32))?;
                    let item: IShellItem = SHCreateItemFromParsingName(
                        PCWSTR(wide(&p.to_string_lossy()).as_ptr()),
                        None,
                    )?;
                    let dest: IShellItem = SHCreateItemFromParsingName(
                        PCWSTR(wide(&dir.to_string_lossy()).as_ptr()),
                        None,
                    )?;
                    let tw = wide(&target);
                    fo.CopyItem(&item, &dest, PCWSTR(tw.as_ptr()), None)?;
                    fo.PerformOperations()
                };
                let _ = run();
                CoUninitialize();
            }
        });
    }
    if !made.is_empty() {
        crate::undo::push(crate::undo::Op::Created(made));
    }
}
