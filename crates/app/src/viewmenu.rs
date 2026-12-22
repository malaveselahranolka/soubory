//! The menus of the view itself: Zobrazení, Řadit podle, Seskupit podle, and the folded toolbar's
//! view button. Their commands work the same from the background menu, ⋯ and the palette.
use crate::app::{App, View};
use crate::fsys;
use crate::shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const VIEWS: [(&str, View); 5] = [
    ("Ikony\tCtrl+1", View::Icons),
    ("Seznam\tCtrl+2", View::List),
    ("Sloupce\tCtrl+3", View::Columns),
    ("Galerie\tCtrl+4", View::Gallery),
    ("Dlaždice\tCtrl+5", View::Tiles),
];

const SORTS: [(&str, fsys::SortKey); 5] = [
    ("Název", fsys::SortKey::Name),
    ("Datum změny", fsys::SortKey::Modified),
    ("Datum vytvoření", fsys::SortKey::Created),
    ("Velikost", fsys::SortKey::Size),
    ("Druh", fsys::SortKey::Kind),
];

/// The submenus Zobrazení, Řadit podle and Seskupit podle, appended to `m`.
pub fn view_items(app: &App, m: HMENU) {
    let v = submenu(m, "Zobrazení");
    for (k, (name, view)) in VIEWS.iter().enumerate() {
        append(v, C_VIEW0 + k as u32, name, app.tab().view == *view, true);
    }
    sort_items(app, submenu(m, "Řadit podle"));
    group_items(app, submenu(m, "Seskupit podle"));
}

fn sort_items(app: &App, s: HMENU) {
    let t = app.tab();
    for (k, (name, key)) in SORTS.iter().enumerate() {
        append(s, C_SORT0 + k as u32, name, t.sort == *key, true);
    }
    sep(s);
    append(s, C_FOLDERS_FIRST, "Složky nahoře", app.prefs.folders_first, true);
}

fn group_items(app: &App, g: HMENU) {
    for (k, (key, name, ..)) in crate::groups::KEYS.iter().enumerate() {
        if k == 1 {
            sep(g);
        }
        append(g, C_GROUP0 + k as u32, name, app.tab().group == *key, true);
    }
}

/// The folded view button of a narrow window: the views, then sorting and grouping.
pub fn view_menu(app: &mut App) {
    let r = app.lay.view_btn;
    let pt = crate::win::to_screen(app, r.x, r.b() + 4.0);
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        for (k, (name, view)) in VIEWS.iter().enumerate() {
            append(m, C_VIEW0 + k as u32, name, app.tab().view == *view, true);
        }
        sep(m);
        sort_items(app, submenu(m, "Řadit podle"));
        group_items(app, submenu(m, "Seskupit podle"));
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        command(app, cmd);
    }
}

/// Runs a command of these menus; other ids do nothing.
pub fn command(app: &mut App, cmd: u32) {
    match cmd {
        C_FOLDERS_FIRST => crate::prefs::change(app, |p| p.folders_first = !p.folders_first),
        c if (C_VIEW0..C_VIEW0 + 5).contains(&c) => app.set_view(VIEWS[(c - C_VIEW0) as usize].1),
        c if (C_GROUP0..C_GROUP0 + crate::groups::KEYS.len() as u32).contains(&c) => app.set_group(crate::groups::KEYS[(c - C_GROUP0) as usize].0),
        c if (C_SORT0..C_SORT0 + 5).contains(&c) => app.set_sort(SORTS[(c - C_SORT0) as usize].1),
        _ => {}
    }
}
