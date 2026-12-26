//! Menus of places rather than files: sidebar rows, tabs, the path bar; and what is done with a
//! drive or with the list of recent files.
use super::host::{Part, Src};
use super::menus::{Slot, run_shell, toggle_favorite, track_shell};
use super::*;
use crate::sidebar::Row;

/// Of a place in the sidebar or the path bar the shell's own rename, delete and cut are left
/// out: they would move the user's folders from where nobody looks for that.
fn shell_slot(loc: &Loc) -> Option<Slot> {
    let src = match loc {
        Loc::Folder(p) if fsys::hung(p) => return None,
        Loc::Folder(p) => Src::Paths(vec![p.clone()]),
        _ => Src::Ids(vec![shell_id(loc)?]),
    };
    Some(Slot { part: Part { src, first: SHELL_FIRST, last: SHELL_LAST, flags: CMF_NORMAL | CMF_ITEMMENU }, without: PLACE_OWN })
}

fn shell_id(loc: &Loc) -> Option<crate::shellns::ShellId> {
    match loc {
        Loc::Shell { id, .. } => Some(id.clone()),
        Loc::Computer => crate::shellns::ShellId::known(&FOLDERID_ComputerFolder),
        _ => None,
    }
}

/// "Vlastnosti" of a place: a folder, the Bin, the computer.
pub(super) fn place_properties(app: &App, loc: &Loc) {
    if let Some(p) = loc.dir_shown() {
        show_properties(app.hwnd, p);
    } else if let Some(id) = shell_id(loc) {
        crate::shellns::invoke(app, vec![id], "properties");
    }
}

const PLACE_OWN: &[&str] = &[
    // OWN_ITEM and what a place's own rows below do.
    "open", "explore", "opennewwindow", "opennewtab", "opennewprocess", "cut", "copy", "delete", "rename", "properties", "copyaspath",
    "pintohome", "unpinfromhome", "pintohomefile", "unpinfromhomefile", "eject", "disconnect", "empty", "link", "pastelink",
];

/// Right-click on row `i` of the sidebar.
pub fn sidebar_menu(app: &mut App, i: usize, pt: POINT) {
    match app.side_rows.get(i).cloned() {
        Some(Row::Item { loc, eject, .. }) => place_menu(app, loc, eject, Some(i), pt),
        Some(Row::Tag(k)) => place_menu(app, Loc::Tag(k), false, Some(i), pt),
        _ => {}
    }
}

/// Right-click on crumb `k` of the path bar; None: on its free part, for the whole path.
pub fn path_menu(app: &mut App, k: Option<usize>, pt: POINT) {
    if crate::win::path_editing(app) {
        return;
    }
    let loc = k.and_then(|k| crate::paint::crumb_path(app, k)).unwrap_or_else(|| app.tab().loc.clone());
    place_menu(app, loc, false, None, pt);
}

fn is_root(p: &Path) -> bool {
    p.parent().is_none()
}

pub(super) fn place_menu(app: &mut App, to: Loc, eject: bool, side: Option<usize>, pt: POINT) {
    // An overview's crumb is about the folder; only opening it means the overview. So are duplicates.
    let loc = if let Loc::Usage { dir, .. } | Loc::Duplicates(dir) = &to { Loc::Folder(dir.clone()) } else { to.clone() };
    let overview = matches!(to, Loc::Usage { .. });
    // A picker opens no windows and changes no lists of the user's.
    let own = app.pick.is_none();
    let bin = matches!(&loc, Loc::Shell { id, .. } if crate::shellns::is_recycle_bin(id));
    let drive = loc.folder().filter(|p| is_root(p)).map(Path::to_path_buf);
    // A remembered drive that is not connected: only fm's own rows, nothing to ask the shell about.
    let gone = drive.as_ref().is_some_and(|p| crate::devices::gone(p).is_some());
    let network = gone || drive.as_ref().is_some_and(|p| fsys::is_remote(p));
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        if side.is_some() || to != app.tab().loc {
            append(m, C_OPEN, "Otevřít", false, true);
        }
        append(m, C_NEW_TAB, "Otevřít v nové kartě", false, true);
        if own {
            append(m, C_OPEN_WINDOW, "Otevřít v novém okně", false, true);
        }
        sep(m);
        // As in Explorer: a path for other programs is quoted, an address is what the field takes.
        let address = side.is_none().then(|| crate::address::of(&loc)).unwrap_or_default();
        if !address.is_empty() {
            append(m, C_COPY_PATH, "Kopírovat adresu", false, true);
        } else if loc.folder().is_some() {
            append(m, C_COPY_PATH, "Kopírovat cestu", false, true);
        }
        if side.is_none() {
            append(m, C_GOTO, "Upravit adresu\tCtrl+L", false, true);
        }
        if let Some(p) = loc.folder() {
            let fav = app.prefs.favorites.contains(&p.to_path_buf());
            // Any other place of the sidebar is there already, unlike a folder in its tree.
            if fav || side.is_none_or(|i| app.side_rows.get(i).is_some_and(crate::tree::grown)) {
                append(m, C_FAVORITE, if fav { "Odebrat z oblíbených" } else { "Přidat do oblíbených" }, false, own);
            }
            if !gone && crate::usage::offered(app, p) {
                append(m, C_USAGE, "Co zabírá místo", overview, true);
            }
            if !gone && crate::dups::offered(app, p) {
                append(m, C_DUPS, "Najít duplicity", matches!(to, Loc::Duplicates(_)), true);
            }
        }
        match &loc {
            Loc::Search { .. } if side.is_some() => append(m, C_REMOVE_SEARCH, "Odebrat z postranního panelu", false, own),
            Loc::Recents => append(m, C_CLEAR_RECENT, "Vymazat historii…", false, own),
            _ if bin => append(m, C_EMPTY_BIN, "Vysypat koš…", false, own),
            _ => {}
        }
        if drive.is_some() {
            sep(m);
            if eject {
                append(m, C_EJECT, "Vysunout", false, true);
            }
            if network {
                append(m, C_DISCONNECT, "Odpojit síťovou jednotku", false, own);
            }
            append(m, C_RENAME, "Přejmenovat", false, own && !gone);
        }
        sep(m);
        let slot = shell_slot(&loc).filter(|_| !gone);
        if slot.is_some() {
            append(m, C_LATE, "Další položky se načítají…", false, false);
            sep(m);
        }
        if !gone && (loc.folder().is_some() || matches!(loc, Loc::Shell { .. } | Loc::Computer)) {
            append(m, C_PROPS, "Vlastnosti", false, true);
        }
        // Parents with no room on a narrow path bar, the nearest ones.
        let mut hidden = if side.is_none() { crate::paint::hidden_crumbs(app) } else { Vec::new() };
        hidden.drain(..hidden.len().saturating_sub(HIDDEN_MAX));
        sep(m);
        for (i, (_, name)) in hidden.iter().enumerate() {
            append(m, C_HIDDEN0 + i as u32, &name.replace('&', "&&"), false, true);
        }
        menus::tidy_separators(m);
        let (cmd, shown) = track_shell(app, m, pt, TPM_TOPALIGN, slot.into_iter().collect());
        match cmd {
            C_OPEN => match to {
                Loc::Search { text, scope } => app.open_search(text, scope),
                other => app.go(other),
            },
            C_NEW_TAB => app.new_tab(to),
            C_OPEN_WINDOW => {
                crate::win::open_window(to, Some(app.hwnd), None);
            }
            C_USAGE if overview => app.go(loc),
            C_USAGE => {
                if let Some(p) = loc.folder() {
                    crate::usage::open(app, p.to_path_buf());
                }
            }
            C_DUPS if matches!(to, Loc::Duplicates(_)) => app.go(loc),
            C_DUPS => {
                if let Some(p) = loc.folder() {
                    crate::dups::open(app, p.to_path_buf());
                }
            }
            C_COPY_PATH if !address.is_empty() => {
                if set_clipboard_text(app.hwnd, &address) {
                    app.note("Adresa zkopírována");
                }
            }
            C_COPY_PATH => {
                if let Some(p) = loc.folder()
                    && set_clipboard_text(app.hwnd, &format!("\"{}\"", p.display()))
                {
                    app.note("Cesta zkopírována");
                }
            }
            C_GOTO => crate::win::go_to_folder(app),
            c if (C_HIDDEN0..C_HIDDEN0 + hidden.len() as u32).contains(&c) => app.go(hidden.swap_remove((c - C_HIDDEN0) as usize).0),
            C_FAVORITE => {
                if let Some(p) = loc.folder() {
                    toggle_favorite(app, p);
                }
            }
            C_REMOVE_SEARCH => {
                if let Loc::Search { text, scope } = &loc {
                    crate::prefs::change(app, |p| p.saved.retain(|(t, s)| !(t == text && s == scope)));
                }
            }
            C_CLEAR_RECENT => clear_recent(app),
            C_EMPTY_BIN => crate::placebar::empty_bin(app),
            C_DISCONNECT if gone => {
                if let Some(p) = &drive {
                    forget_drive(app, p);
                }
            }
            C_EJECT => {
                if let Some(p) = &drive {
                    crate::removal::eject(app, p);
                }
            }
            C_DISCONNECT => {
                if let Some(p) = &drive {
                    drive_verb(app, p, "disconnect");
                }
            }
            C_RENAME => {
                if let Some(p) = &drive {
                    rename_drive(app, p);
                }
            }
            C_PROPS => place_properties(app, &loc),
            c if (SHELL_FIRST..=SHELL_LAST).contains(&c) => {
                if let Some(s) = shown {
                    let dir = loc.folder().map(Path::to_path_buf);
                    run_shell(app, &s, c, dir, pt);
                }
            }
            _ => {}
        }
    }
}

// ---- drives -----------------------------------------------------------------------------------------

/// Runs a drive's own verb ("disconnect", "unlock-bde") off the UI thread; the drive
/// watcher updates the windows afterwards.
pub(crate) fn drive_verb(app: &App, root: &Path, verb: &'static str) {
    let (p, owner) = (root.to_path_buf(), app.hwnd.0 as isize);
    super::host::run(move |hwnd| {
        if let Some(cm) = item_cm(hwnd, &[p]) {
            invoke_named(&cm, HWND(owner as *mut c_void), verb);
        }
    });
}

/// A remembered drive is not to come back at the next sign-in.
fn forget_drive(app: &mut App, root: &Path) {
    use windows::Win32::NetworkManagement::WNet::{CONNECT_UPDATE_PROFILE, WNetCancelConnection2W};
    let w = wide(root.to_string_lossy().trim_end_matches('\\'));
    crate::bg::run(app, move || unsafe { WNetCancelConnection2W(PCWSTR(w.as_ptr()), CONNECT_UPDATE_PROFILE, false).0 }, |app, code| {
        if code != 0 {
            app.fail(&format!("Odpojení se nepodařilo: {}.", crate::app::io_reason(&std::io::Error::from_raw_os_error(code as i32))));
        }
        crate::win::check_drives();
    });
}

/// A drive is renamed where it is listed: in "Tento počítač".
fn rename_drive(app: &mut App, root: &Path) {
    app.go(Loc::Computer);
    if matches!(app.tab().view, View::Columns | View::Gallery) {
        app.set_view(View::List);
    }
    if let Some(i) = app.tab().entries.iter().position(|e| e.full.as_deref() == Some(root)) {
        app.tab_mut().sel.select_only(i);
        crate::win::begin_rename(app);
    }
}

// ---- recent files -------------------------------------------------------------------------------------

/// "Odebrat z nedávných": the selected files leave the list; the files stay.
pub fn forget_recent(app: &mut App) {
    let paths = app.tab().selected_paths();
    let Some(dir) = recent_dir() else { return };
    crate::bg::run(
        app,
        move || forget_in(&dir, &paths),
        |app, _| {
            crate::home::look(app);
            crate::panes::showing(app, &Loc::Recents, |app| app.reload(None));
        },
    );
}

/// Deletes the shortcuts in `dir` that lead to `paths`; how many.
fn forget_in(dir: &Path, paths: &[PathBuf]) -> usize {
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let gone: HashSet<String> = paths.iter().map(|p| key(p)).collect();
    let links = fsys::list_dir(dir, true).unwrap_or_default();
    links
        .iter()
        .map(|e| dir.join(&e.name))
        .filter(|lnk| link_target(lnk).is_some_and(|t| gone.contains(&key(&t))))
        .filter(|lnk| std::fs::remove_file(lnk).is_ok())
        .count()
}

/// "Vymazat historii": Windows' own list of recent files, for every program.
pub fn clear_recent(app: &mut App) {
    if !crate::win::confirm(app, "Vymazat historii nedávných souborů? Zmizí i z nabídky Start a z Průzkumníka. Samotné soubory zůstanou.") {
        return;
    }
    crate::bg::run(
        app,
        || unsafe { SHAddToRecentDocs(SHARD_PIDL.0 as u32, None) },
        |app, ()| {
            crate::home::look(app);
            crate::panes::showing(app, &Loc::Recents, |app| app.reload(None));
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_deletes_the_shortcut_and_not_the_file() {
        let d = std::env::temp_dir().join(format!("fm-recent-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Recent")).unwrap();
        let (a, b) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = OleInitialize(None);
                for f in [&a, &b] {
                    let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                    sl.SetPath(PCWSTR(wide(&f.to_string_lossy()).as_ptr())).unwrap();
                    let lnk = d.join("Recent").join(format!("{}.lnk", f.file_name().unwrap().to_string_lossy()));
                    sl.cast::<IPersistFile>().unwrap().Save(PCWSTR(wide(&lnk.to_string_lossy()).as_ptr()), true).unwrap();
                }
                assert_eq!(forget_in(&d.join("Recent"), std::slice::from_ref(&a)), 1);
                assert!(a.exists() && b.exists());
                assert!(!d.join(r"Recent\a.txt.lnk").exists() && d.join(r"Recent\b.txt.lnk").exists());
            }
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
