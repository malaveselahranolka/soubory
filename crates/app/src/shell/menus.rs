//! The context menus, the "…" menu and the app's own commands in them.
use super::*;

/// Right-click on items: our Finder-style entries, then Explorer's full menu.
pub fn item_menu(app: &mut App, pt: POINT) {
    if matches!(app.tab().loc, Loc::Shell { .. }) {
        crate::shellns::item_menu(app, pt);
        return;
    }
    let paths = app.tab().selected_paths();
    if paths.is_empty() {
        return;
    }
    let shift = unsafe { GetKeyState(0x10) } < 0;
    let Some(cm) = item_cm(app.hwnd, &paths) else {
        return;
    };
    let single_dir = paths.len() == 1 && paths[0].is_dir();
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let mut flags = CMF_NORMAL | CMF_CANRENAME;
        if shift {
            flags |= CMF_EXTENDEDVERBS;
        }
        if cm
            .QueryContextMenu(m, 0, SHELL_FIRST, SHELL_LAST, flags)
            .is_err()
        {
            let _ = DestroyMenu(m);
            return;
        }
        // Our items at the top, Finder style.
        let top = CreatePopupMenu().unwrap_or_default();
        append(top, C_QUICKLOOK, "Rychlý náhled\tMezerník", false, true);
        if single_dir {
            append(top, C_NEW_TAB, "Otevřít v nové kartě", false, true);
        }
        // A picker changes no lists of the user's (tags, favorites, saved searches): a `--pick`
        // child runs in the host's file view, and the resident's picker saves no prefs.
        let own = app.pick.is_none();
        let tags = submenu(top, "Štítky");
        let current = crate::tags::mask_of_all(&paths);
        for (i, (_, name)) in crate::theme::TAGS.iter().enumerate() {
            append(tags, C_TAG0 + i as u32, name, current & (1 << i) != 0, own);
        }
        sep(tags);
        append(tags, C_TAG_CLEAR, "Odebrat štítky", false, own && current != 0);
        append(
            top,
            C_COPY_PATH,
            "Kopírovat cestu\tCtrl+Shift+C",
            false,
            true,
        );
        append(top, C_DUPLICATE, "Duplikovat\tCtrl+D", false, true);
        if paths.len() > 1 {
            append(
                top,
                C_NEW_FOLDER_WITH,
                &format!("Nová složka s výběrem ({} položek)", paths.len()),
                false,
                true,
            );
        }
        if single_dir {
            let fav = app.prefs.favorites.iter().any(|f| f == &paths[0]);
            append(
                top,
                C_FAVORITE,
                if fav {
                    "Odebrat z oblíbených"
                } else {
                    "Přidat do oblíbených"
                },
                false,
                own,
            );
        }
        // Move our items before the shell's.
        let n = GetMenuItemCount(Some(top));
        for k in (0..n).rev() {
            let mut info = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_STATE | MIIM_FTYPE,
                ..Default::default()
            };
            let mut buf = [0u16; 256];
            info.dwTypeData = PWSTR(buf.as_mut_ptr());
            info.cch = buf.len() as u32;
            let _ = GetMenuItemInfoW(top, k as u32, true, &mut info);
            let _ = InsertMenuItemW(m, 0, true, &info);
        }
        let _ = InsertMenuW(m, n as u32, MF_BYPOSITION | MF_SEPARATOR, 0, None);
        // The submenu now belongs to `m`; detach it from `top` before destroying `top`.
        while GetMenuItemCount(Some(top)) > 0 {
            let _ = RemoveMenu(top, 0, MF_BYPOSITION);
        }
        let _ = DestroyMenu(top);

        let cmd = with_active(&[&cm], || track(app, m, pt));
        let _ = DestroyMenu(m);
        match cmd {
            0 => {}
            C_QUICKLOOK => crate::quicklook::toggle(app),
            C_NEW_TAB => app.new_tab(Loc::Folder(paths[0].clone())),
            C_COPY_PATH => copy_path(app),
            C_DUPLICATE => duplicate(app),
            C_NEW_FOLDER_WITH => new_folder_with_selection(app),
            C_FAVORITE => toggle_favorite(app, &paths[0]),
            C_TAG_CLEAR => {
                crate::tags::clear(&paths);
                tags_changed(app);
            }
            c if (C_TAG0..C_TAG0 + 7).contains(&c) => {
                crate::tags::toggle(&paths, (c - C_TAG0) as usize);
                tags_changed(app);
            }
            c if (SHELL_FIRST..=SHELL_LAST).contains(&c) => {
                let off = c - SHELL_FIRST;
                let verb = verb_of(&cm, off);
                if verb.eq_ignore_ascii_case("rename") {
                    crate::win::begin_rename(app);
                } else if verb.eq_ignore_ascii_case("delete") {
                    delete(app, shift);
                } else {
                    let dir = app.tab().loc.folder().map(Path::to_path_buf);
                    invoke(&cm, app.hwnd, off, dir.as_deref(), Some(pt));
                }
            }
            _ => {}
        }
    }
}

/// Right-click on empty space: New, Paste, view options, then the folder's shell extensions.
pub fn background_menu(app: &mut App, pt: POINT) {
    if matches!(app.tab().loc, Loc::Shell { .. }) {
        crate::shellns::background_menu(app, pt);
        return;
    }
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else {
        more_menu_at(app, pt);
        return;
    };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        // View and sort.
        view_items(app, m);
        sep(m);
        append(m, C_REFRESH, "Aktualizovat\tF5", false, true);
        append(m, C_PASTE, "Vložit\tCtrl+V", false, can_paste());
        for (id, back, name, key) in [(C_UNDO, true, "Vrátit zpět", "Ctrl+Z"), (C_REDO, false, "Znovu", "Ctrl+Y")] {
            if let Some(what) = crate::undo::next(back) {
                append(m, id, &format!("{name}: {}\t{key}", what.replace('&', "&&")), false, true);
            }
        }
        sep(m);
        let newcm = add_new_items(m, &dir);
        sep(m);
        append(m, C_TERMINAL, "Otevřít v Terminálu", false, true);
        append(
            m,
            C_SELECT_ALL,
            "Vybrat vše\tCtrl+A",
            false,
            !app.tab().entries.is_empty(),
        );
        // Shell background extensions ("Open with Code", "Git Bash here"…).
        let bg = background_cm(app.hwnd, &dir);
        let mut bg_ok = false;
        if let Some(b) = &bg {
            sep(m);
            let pos = GetMenuItemCount(Some(m)) as u32;
            bg_ok = b
                .QueryContextMenu(m, pos, SHELL_FIRST, SHELL_LAST, CMF_NORMAL | CMF_NODEFAULT)
                .is_ok();
            dedupe_background(m, pos);
        }
        sep(m);
        append(m, C_PROPS, "Vlastnosti\tAlt+Enter", false, true);
        tidy_separators(m);

        let mut active: Vec<&IContextMenu> = Vec::new();
        if let Some(nc) = &newcm {
            active.push(nc);
        }
        if let (Some(b), true) = (&bg, bg_ok) {
            active.push(b);
        }
        let before = names(&dir);
        let cmd = with_active(&active, || track(app, m, pt));
        let _ = DestroyMenu(m);
        match cmd {
            0 => {}
            c if c == C_NEW_FOLDER || (NEW_FIRST..=NEW_LAST).contains(&c) => run_new_item(app, newcm.as_ref(), &dir, &before, c),
            c if (SHELL_FIRST..=SHELL_LAST).contains(&c) => {
                if let Some(b) = &bg {
                    invoke(b, app.hwnd, c - SHELL_FIRST, Some(&dir), Some(pt));
                }
            }
            c => own_command(app, c),
        }
    }
}

/// The background menu's New part: "Nová složka", then the shell's New submenu (left out when it
/// fails). Also the whole menu of a picker's Nový button.
pub(super) fn add_new_items(m: HMENU, dir: &Path) -> Option<IContextMenu> {
    append(m, C_NEW_FOLDER, "Nová složka\tCtrl+Shift+N", false, true);
    let nc = new_menu(dir)?;
    let added = unsafe { nc.QueryContextMenu(m, GetMenuItemCount(Some(m)) as u32, NEW_FIRST, NEW_LAST, CMF_NORMAL) }.is_ok();
    added.then_some(nc)
}

/// A command from [`add_new_items`]: the created item is selected and renamed, like Explorer.
pub(super) fn run_new_item(app: &mut App, nc: Option<&IContextMenu>, dir: &Path, before: &HashSet<String>, cmd: u32) {
    if cmd == C_NEW_FOLDER {
        new_folder(app);
        return;
    }
    let Some(nc) = nc.filter(|_| (NEW_FIRST..=NEW_LAST).contains(&cmd)) else { return };
    invoke(nc, app.hwnd, cmd - NEW_FIRST, Some(dir), None);
    if let Some(name) = created_since(dir, before) {
        app.reload(Some(&name));
        if app.tab().sel.count() == 0 && app.pick.is_some() {
            app.note(&format!("„{name}“ je vytvořený, ale zvolený typ souboru ho skrývá."));
        }
        crate::undo::push(crate::undo::Op::Created(vec![dir.join(&name)]));
        crate::win::begin_rename(app);
    }
}

/// A picker's Nový button: the New items alone, opening upwards from `pt` (the button's top).
pub fn new_items_menu(app: &mut App, pt: POINT) {
    let Some(dir) = app.tab().loc.folder().map(Path::to_path_buf) else { return };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let newcm = add_new_items(m, &dir);
        let active: Vec<&IContextMenu> = newcm.iter().collect();
        let before = names(&dir);
        let cmd = with_active(&active, || track_aligned(app, m, pt, TPM_BOTTOMALIGN));
        let _ = DestroyMenu(m);
        run_new_item(app, newcm.as_ref(), &dir, &before, cmd);
    }
}

/// Removes background entries we already offer ourselves (View, Sort, Refresh, Paste, New, Properties).
pub(super) fn dedupe_background(m: HMENU, from: u32) {
    unsafe {
        let mut k = GetMenuItemCount(Some(m)) - 1;
        while k >= from as i32 {
            let id = GetMenuItemID(m, k);
            let mut buf = [0u16; 128];
            let n = GetMenuStringW(m, k as u32, Some(&mut buf), MF_BYPOSITION);
            let text = String::from_utf16_lossy(&buf[..n.max(0) as usize])
                .replace('&', "")
                .to_lowercase();
            let dup = [
                "zobrazit",
                "seřadit",
                "řadit",
                "seskupit",
                "aktualizovat",
                "vložit",
                "nový",
                "vlastnosti",
                "view",
                "sort",
                "group",
                "refresh",
                "paste",
                "new",
                "properties",
                "přizpůsobit",
            ]
            .iter()
            .any(|d| text.starts_with(d));
            if dup && (id == u32::MAX || (SHELL_FIRST..=SHELL_LAST).contains(&id)) {
                let _ = DeleteMenu(m, k as u32, MF_BYPOSITION);
            }
            k -= 1;
        }
    }
}

/// No leading, trailing or doubled separators.
pub(super) fn tidy_separators(m: HMENU) {
    unsafe {
        let mut prev_sep = true;
        let mut k = 0;
        while k < GetMenuItemCount(Some(m)) {
            let is_sep = GetMenuState(m, k as u32, MF_BYPOSITION) & MF_SEPARATOR.0 != 0;
            if is_sep && prev_sep {
                let _ = DeleteMenu(m, k as u32, MF_BYPOSITION);
                continue;
            }
            prev_sep = is_sep;
            k += 1;
        }
        let n = GetMenuItemCount(Some(m));
        if n > 0 && GetMenuState(m, (n - 1) as u32, MF_BYPOSITION) & MF_SEPARATOR.0 != 0 {
            let _ = DeleteMenu(m, (n - 1) as u32, MF_BYPOSITION);
        }
    }
}

pub(super) fn view_items(app: &App, m: HMENU) {
    let v = submenu(m, "Zobrazení");
    let cur = app.tab().view;
    for (k, (name, view)) in [
        ("Ikony\tCtrl+1", View::Icons),
        ("Seznam\tCtrl+2", View::List),
        ("Sloupce\tCtrl+3", View::Columns),
        ("Galerie\tCtrl+4", View::Gallery),
        ("Dlaždice\tCtrl+5", View::Tiles),
    ]
    .iter()
    .enumerate()
    {
        append(v, C_VIEW0 + k as u32, name, cur == *view, true);
    }
    let s = submenu(m, "Řadit podle");
    let t = app.tab();
    for (k, (name, key)) in [
        ("Název", fsys::SortKey::Name),
        ("Datum změny", fsys::SortKey::Modified),
        ("Datum vytvoření", fsys::SortKey::Created),
        ("Velikost", fsys::SortKey::Size),
        ("Druh", fsys::SortKey::Kind),
    ]
    .iter()
    .enumerate()
    {
        append(s, C_SORT0 + k as u32, name, t.sort == *key, true);
    }
    sep(s);
    append(
        s,
        C_FOLDERS_FIRST,
        "Složky nahoře",
        app.prefs.folders_first,
        true,
    );
    let g = submenu(m, "Seskupit podle");
    for (k, (key, name, ..)) in crate::groups::KEYS.iter().enumerate() {
        if k == 1 {
            sep(g);
        }
        append(g, C_GROUP0 + k as u32, name, t.group == *key, true);
    }
}

/// Toolbar "⋯" menu.
/// Explorer's address-bar chevron: the subfolders of crumb `k` (drives for "Tento počítač"),
/// the one on the current path checked. Opens upward from the path bar.
pub fn crumb_menu(app: &mut App, k: usize) {
    let Some(loc) = crate::paint::crumb_path(app, k) else { return };
    let here = crate::paint::crumb_path(app, k + 1);
    let mut items: Vec<(String, Loc)> = match &loc {
        Loc::Computer => fsys::volumes().into_iter().map(|v| (v.label, Loc::Folder(v.root))).collect(),
        Loc::Folder(p) => subfolders(p, app.prefs.show_hidden),
        _ => return,
    };
    if !matches!(loc, Loc::Computer) {
        items.sort_by(|a, b| fsys::name_cmp(&a.0, &b.0));
    }
    // shortcut: a native menu stays usable up to about a thousand items; Explorer scrolls further.
    items.truncate(1000);
    let Some((x, y)) = crate::paint::chevron_anchor(app, k) else { return };
    let pt = crate::win::to_screen(app, x, y);
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        if items.is_empty() {
            append(m, 0, "Žádné podsložky", false, false);
        }
        for (i, (name, l)) in items.iter().enumerate() {
            append(m, i as u32 + 1, &name.replace('&', "&&"), here.as_ref() == Some(l), true);
        }
        let _ = SetForegroundWindow(app.hwnd);
        let r = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0, pt.x, pt.y, app.hwnd, None);
        let _ = PostMessageW(Some(app.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        if let Some((_, l)) = (r.0 as usize).checked_sub(1).and_then(|i| items.get(i)) {
            app.go(l.clone());
        }
    }
}

/// Subfolders by name, without opening any of them (no OneDrive hydration).
pub(super) fn subfolders(dir: &Path, hidden: bool) -> Vec<(String, Loc)> {
    use std::os::windows::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    // DirEntry::metadata comes from the directory listing itself; no item is opened.
    rd.flatten()
        .filter(|e| {
            e.metadata().is_ok_and(|m| {
                let a = m.file_attributes();
                a & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && (hidden || a & FILE_ATTRIBUTE_HIDDEN.0 == 0)
            })
        })
        .map(|e| (e.file_name().to_string_lossy().into_owned(), Loc::Folder(e.path())))
        .collect()
}

pub fn more_menu(app: &mut App) {
    let r = app.lay.more;
    let pt = crate::win::to_screen(app, r.x, r.b() + 4.0);
    more_menu_at(app, pt);
}

pub(super) fn more_menu_at(app: &mut App, pt: POINT) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let in_folder = app.tab().loc.folder().is_some();
        append(
            m,
            C_NEW_FOLDER,
            "Nová složka\tCtrl+Shift+N",
            false,
            in_folder,
        );
        append(m, C_NEW_TAB, "Nová karta\tCtrl+T", false, true);
        append(m, C_NEW_WINDOW, "Nové okno\tCtrl+N", false, in_folder);
        sep(m);
        view_items(app, m);
        append(
            m,
            C_HIDDEN,
            "Zobrazit skryté soubory\tCtrl+Shift+.",
            app.prefs.show_hidden,
            true,
        );
        append(
            m,
            C_PREVIEW,
            "Náhledový panel\tAlt+P",
            app.preview_on,
            true,
        );
        append(
            m,
            C_SIDEBAR,
            "Postranní panel\tCtrl+Shift+S",
            app.sidebar_on,
            true,
        );
        append(m, C_FULL, "Celá obrazovka\tF11", app.full.is_some(), app.pick.is_none());
        sep(m);
        if let Loc::Search { text, scope } = &app.tab().loc {
            let saved = app.prefs.saved.iter().any(|(t, s)| t == text.trim() && s == scope);
            append(m, C_SAVE_SEARCH, "Uložit hledání", saved, app.pick.is_none() && !text.trim().is_empty() && !saved);
        }
        append(m, C_GOTO, "Přejít na složku…\tCtrl+L", false, true);
        append(m, C_TERMINAL, "Otevřít v Terminálu", false, in_folder);
        append(m, C_EXPLORER, "Otevřít v Průzkumníkovi", false, true);
        append(m, C_PROPS, "Vlastnosti složky", false, in_folder);
        sep(m);
        append(m, C_MAP_DRIVE, "Připojit síťovou jednotku…", false, true);
        append(m, C_UNMAP_DRIVE, "Odpojit síťovou jednotku…", false, true);
        sep(m);
        append(m, C_SETTINGS, "Nastavení\tCtrl+,", false, app.pick.is_none());
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        own_command(app, cmd);
    }
}

/// Commands the palette runs by the same IDs as the More menu.
pub(crate) mod cmd {
    pub(crate) use crate::shell::{
        C_GOTO as GOTO, C_HIDDEN as HIDDEN, C_MAP_DRIVE as MAP_DRIVE, C_NEW_FOLDER as NEW_FOLDER, C_NEW_TAB as NEW_TAB,
        C_NEW_WINDOW as NEW_WINDOW, C_PREVIEW as PREVIEW, C_PROPS as PROPS, C_REFRESH as REFRESH, C_SAVE_SEARCH as SAVE_SEARCH,
        C_SELECT_ALL as SELECT_ALL, C_SIDEBAR as SIDEBAR, C_SORT0 as SORT0, C_TERMINAL as TERMINAL, C_UNMAP_DRIVE as UNMAP_DRIVE,
        C_VIEW0 as VIEW0, C_GROUP0 as GROUP0,
    };
}

pub fn run_command(app: &mut App, cmd: u32) {
    own_command(app, cmd);
}

pub(super) fn own_command(app: &mut App, cmd: u32) {
    match cmd {
        C_NEW_FOLDER => new_folder(app),
        C_NEW_TAB => {
            let loc = app.tab().loc.clone();
            app.new_tab(loc);
        }
        C_NEW_WINDOW => crate::win::new_window(app),
        C_PASTE => paste(app),
        C_TERMINAL => open_terminal(app),
        C_EXPLORER => crate::win::open_in_explorer(app),
        C_PROPS => {
            if let Some(d) = app.tab().loc.folder() {
                show_properties(app.hwnd, d);
            }
        }
        C_HIDDEN => app.toggle_hidden(),
        C_FOLDERS_FIRST => {
            crate::prefs::change(app, |p| p.folders_first = !p.folders_first);
        }
        C_PREVIEW => {
            app.preview_on = !app.preview_on;
            app.relayout();
            app.invalidate();
        }
        C_SIDEBAR => {
            app.sidebar_on = !app.sidebar_on;
            app.relayout();
            app.invalidate();
        }
        C_FULL => crate::win::toggle_full(app),
        C_UNDO => crate::undo::undo(app),
        C_REDO => crate::undo::redo(app),
        C_GOTO => crate::win::go_to_folder(app),
        C_SETTINGS => crate::settings::open(app),
        C_SAVE_SEARCH => save_search(app),
        // Windows' own dialogs; the drive watcher updates every sidebar when a drive appears.
        C_MAP_DRIVE => unsafe {
            let _ = windows::Win32::NetworkManagement::WNet::WNetConnectionDialog(app.hwnd, windows::Win32::NetworkManagement::WNet::RESOURCETYPE_DISK.0);
        },
        C_UNMAP_DRIVE => unsafe {
            let _ = windows::Win32::NetworkManagement::WNet::WNetDisconnectDialog(Some(app.hwnd), windows::Win32::NetworkManagement::WNet::RESOURCETYPE_DISK.0);
        },
        C_REFRESH => {
            app.reload(None);
            app.invalidate();
        }
        C_SELECT_ALL => {
            app.tab_mut().sel.select_all();
            app.invalidate();
        }
        c if (C_VIEW0..C_VIEW0 + 5).contains(&c) => app.set_view(
            [View::Icons, View::List, View::Columns, View::Gallery, View::Tiles][(c - C_VIEW0) as usize],
        ),
        c if (C_GROUP0..C_GROUP0 + crate::groups::KEYS.len() as u32).contains(&c) => {
            app.set_group(crate::groups::KEYS[(c - C_GROUP0) as usize].0);
        }
        c if (C_SORT0..C_SORT0 + 5).contains(&c) => {
            let key = [
                fsys::SortKey::Name,
                fsys::SortKey::Modified,
                fsys::SortKey::Created,
                fsys::SortKey::Size,
                fsys::SortKey::Kind,
            ][(c - C_SORT0) as usize];
            app.set_sort(key);
        }
        _ => {}
    }
}

pub fn sidebar_menu(app: &mut App, i: usize, pt: POINT) {
    let Some(crate::sidebar::Row::Item { loc, eject, .. }) = app.side_rows.get(i).cloned() else {
        return;
    };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        append(m, C_OPEN, "Otevřít", false, true);
        append(m, C_NEW_TAB, "Otevřít v nové kartě", false, true);
        let is_fav = matches!(&loc, Loc::Folder(p) if app.prefs.favorites.contains(p));
        if is_fav {
            append(m, C_REMOVE_FAV, "Odebrat z oblíbených", false, app.pick.is_none());
        }
        if matches!(loc, Loc::Search { .. }) {
            append(m, C_REMOVE_SEARCH, "Odebrat z postranního panelu", false, app.pick.is_none());
        }
        if eject {
            append(m, C_EJECT, "Vysunout", false, true);
        }
        if loc.folder().is_some() {
            sep(m);
            append(m, C_PROPS, "Vlastnosti", false, true);
        }
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        match cmd {
            C_OPEN => match loc {
                Loc::Search { text, scope } => app.open_search(text, scope),
                other => app.go(other),
            },
            C_NEW_TAB => app.new_tab(loc),
            C_REMOVE_FAV => {
                if let Loc::Folder(p) = &loc {
                    toggle_favorite(app, p);
                }
            }
            C_REMOVE_SEARCH => {
                if let Loc::Search { text, scope } = &loc {
                    crate::prefs::change(app, |p| p.saved.retain(|(t, s)| !(t == text && s == scope)));
                }
            }
            C_EJECT => {
                if let Loc::Folder(p) = &loc {
                    if let Some(cm) = item_cm(app.hwnd, std::slice::from_ref(p)) {
                        if let Ok(m2) = CreatePopupMenu() {
                            let _ = cm.QueryContextMenu(m2, 0, SHELL_FIRST, SHELL_LAST, CMF_NORMAL);
                            invoke_verb(&cm, app.hwnd, "eject");
                            let _ = DestroyMenu(m2);
                        }
                    }
                    app.side_rows = crate::sidebar::build(&app.prefs);
                    app.invalidate();
                }
            }
            C_PROPS => {
                if let Some(p) = loc.folder() {
                    show_properties(app.hwnd, p);
                }
            }
            _ => {}
        }
    }
}

pub(super) fn toggle_favorite(app: &mut App, p: &Path) {
    if app.pick.is_some() {
        return;
    }
    crate::prefs::change(app, |prefs| match prefs.favorites.iter().position(|f| f == p) {
        Some(k) => {
            prefs.favorites.remove(k);
        }
        None => prefs.favorites.push(p.to_path_buf()),
    });
}

/// "Uložit hledání": the current search becomes a sidebar item in every window.
pub fn save_search(app: &mut App) {
    if app.pick.is_some() {
        return;
    }
    let Loc::Search { text, scope } = app.tab().loc.clone() else { return };
    let item = (text.replace(['\t', '\r', '\n'], " ").trim().to_string(), scope);
    if item.0.is_empty() || app.prefs.saved.contains(&item) {
        return;
    }
    crate::prefs::change(app, |p| p.saved.push(item));
    app.note("Hledání je uložené v postranním panelu.");
}
