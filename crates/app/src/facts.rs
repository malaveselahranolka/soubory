//! What the app knows about items beside their directory entry: when a recent file was opened, a
//! drive's free space. Kept here by path, so an [`crate::fsys::Entry`] stays what a listing gives.
use crate::app::{App, Loc};
use crate::fsys::{self, SortKey};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

#[derive(Default)]
struct Facts {
    opened: HashMap<PathBuf, u64>,
    /// Capacity and free space by drive root, and by folder where the status bar asked (a disk
    /// may be mounted in a folder).
    space: HashMap<PathBuf, (u64, u64)>,
    /// Asked on a thread that has not come back; a server that never answers is asked once.
    asking: HashSet<PathBuf>,
}

static FACTS: LazyLock<Mutex<Facts>> = LazyLock::new(Default::default);

fn with<R>(f: impl FnOnce(&mut Facts) -> R) -> R {
    f(&mut FACTS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A recent file's last opening (FILETIME), 0 when unknown.
pub fn opened(p: &Path) -> u64 {
    with(|f| f.opened.get(p).copied().unwrap_or(0))
}

pub fn set_opened(p: &Path, t: u64) {
    with(|f| f.opened.insert(p.to_path_buf(), t));
}

/// A drive's (capacity, free space), once read; None for anything that is not a drive.
pub fn drive(root: &Path) -> Option<(u64, u64)> {
    root.parent().is_none().then(|| with(|f| f.space.get(root).copied()))?
}

pub fn free(root: &Path) -> Option<u64> {
    drive(root).map(|d| d.1)
}

/// "Volné: 120 GB z 476 GB".
pub fn drive_text(root: &Path) -> Option<String> {
    drive(root).map(|(total, free)| format!("Volné: {} z {}", fsys::format_size(free), fsys::format_size(total)))
}

/// Explorer's word for a drive ("Typ" in Tento počítač). A share has none: Windows would ask its
/// server, and the window would wait.
pub fn drive_kind(root: &Path) -> Option<&'static str> {
    if !fsys::is_letter(root) {
        return None;
    }
    let w = fsys::wide(&root.to_string_lossy());
    Some(match unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(w.as_ptr())) } {
        2 => "Vyměnitelný disk",
        3 => "Místní disk",
        4 => "Síťová jednotka",
        5 => "Jednotka CD/DVD",
        6 => "Disk RAM",
        _ => return None,
    })
}

/// Free space where `dir` is: what was asked for it, or what its drive said last.
pub fn free_in(dir: &Path) -> Option<u64> {
    with(|f| f.space.get(dir).or_else(|| f.space.get(dir.ancestors().last()?)).map(|s| s.1))
}

/// 0 in all (no medium, the server does not answer) forgets it.
pub fn set_space(p: &Path, total: u64, free: u64) {
    with(|f| {
        // Folders come and go; the drives are asked for again when they are shown.
        if f.space.len() > 500 {
            f.space.clear();
        }
        if total > 0 { f.space.insert(p.to_path_buf(), (total, free)) } else { f.space.remove(p) }
    });
}

/// Reads the free space of these places on a thread: painting and moving the mouse never wait for
/// a disk or a server.
pub fn ask(app: &mut App, places: Vec<PathBuf>) {
    let places: Vec<PathBuf> = places.into_iter().filter(|p| !fsys::hung(p) && with(|f| f.asking.insert(p.clone()))).collect();
    if places.is_empty() {
        return;
    }
    let work = move || {
        places.into_iter().fold(false, |changed, p| {
            let before = with(|f| f.space.get(&p).copied());
            let now = fsys::disk_space(&p);
            let (total, free) = now.unwrap_or((0, 0));
            set_space(&p, total, free);
            with(|f| f.asking.remove(&p));
            changed | (before != now)
        })
    };
    crate::bg::run(app, work, |app, changed| {
        if changed {
            learned(app);
        }
    });
}

/// The places whose free space the window shows.
pub fn shown(app: &App) -> Vec<PathBuf> {
    match &app.tab().loc {
        Loc::Folder(p) | Loc::Usage { dir: p, .. } => vec![p.clone()],
        Loc::Computer | Loc::Home => app.tab().entries.iter().filter(|e| app.tab().is_drive(e)).filter_map(|e| e.full.clone()).collect(),
        _ => Vec::new(),
    }
}

/// A disk or server said something new after [`ask`] had taken its last word. No disk is asked.
pub fn follow(app: &mut App) {
    let mut places = Vec::new();
    crate::panes::each_shown(app, |a| places.extend(shown(a)));
    for p in places {
        if !fsys::hung(&p)
            && let Some((total, free)) = fsys::disk_space(&p)
        {
            set_space(&p, total, free);
        }
    }
    learned(app);
}

/// Network drives in "Tento počítač" and „Domů“ get their capacity once the server has said it.
fn learned(app: &mut App) {
    let sizes = |app: &mut App| {
        let t = app.tab_mut();
        let drives: Vec<usize> = (0..t.entries.len()).filter(|&i| t.is_drive(&t.entries[i])).collect();
        for i in drives {
            let e = &mut t.entries[i];
            e.size = e.full.as_deref().and_then(drive).map_or(e.size, |d| d.0);
        }
        if matches!(t.sort, SortKey::Size | SortKey::Free) {
            t.resort_pending = true;
            app.flush_deferred();
        }
    };
    crate::panes::showing(app, &Loc::Computer, sizes);
    crate::panes::showing(app, &Loc::Home, sizes);
    app.invalidate();
}
