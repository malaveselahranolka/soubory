//! The menus of the view itself: Zobrazení, Řadit podle, Seskupit podle, and the folded toolbar's
//! view button. Their commands work the same from the background menu, ⋯ and the palette.
use crate::app::{App, Loc, View};
use crate::columns;
use crate::fsys::SortKey;
use crate::shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const VIEWS: [(&str, View, u32); 6] = [
    ("Ikony\tCtrl+1", View::Icons, C_VIEW0),
    ("Seznam\tCtrl+2", View::List, C_VIEW0 + 1),
    ("Sloupce\tCtrl+3", View::Columns, C_VIEW0 + 2),
    ("Galerie\tCtrl+4", View::Gallery, C_VIEW0 + 3),
    ("Dlaždice\tCtrl+5", View::Tiles, C_VIEW0 + 4),
    ("Názvy\tCtrl+6", View::Names, C_NAMES),
];

/// C_SORT0 + the place here.
const SORTS: [SortKey; 10] =
    [SortKey::Name, SortKey::Modified, SortKey::Created, SortKey::Size, SortKey::Kind, SortKey::Ext, SortKey::Tags, SortKey::Location, SortKey::Opened, SortKey::Free];

pub const C_VIEW_ALL: u32 = OWN + 85;
pub const C_VIEW_RESET: u32 = OWN + 86;
const C_SORT_ASC: u32 = OWN + 87;
const C_SORT_DESC: u32 = OWN + 88;
const C_GROUP_ASC: u32 = OWN + 89;
const C_GROUP_DESC: u32 = OWN + 90;
const C_SEL_INVERT: u32 = OWN + 91;
const C_SEL_NONE: u32 = OWN + 92;
const C_SEL_KIND: u32 = OWN + 93;
const C_FOLD_ALL: u32 = OWN + 94;
const C_UNFOLD_ALL: u32 = OWN + 95;
/// Sorting and grouping by a shown column that has no place above, by its place in the menu.
const C_SORT_SHOWN: u32 = OWN + 240;
const C_GROUP_SHOWN: u32 = C_SORT_SHOWN + SHOWN;
const SHOWN: u32 = 32;
pub const C_UP: u32 = OWN + 102;
pub const C_NEW_ITEM: u32 = OWN + 103;

/// Výběr: what the keyboard's Ctrl+A cannot do.
pub fn selection_items(app: &App, m: HMENU) {
    let t = app.tab();
    let (any, picked) = (!t.entries.is_empty(), t.sel.count() > 0);
    let s = submenu(m, "Výběr");
    append(s, C_SELECT_ALL, "Vybrat vše\tCtrl+A", false, any);
    append(s, C_SEL_NONE, "Zrušit výběr\tEsc", false, picked);
    append(s, C_SEL_INVERT, "Invertovat výběr", false, any);
    append(s, C_SEL_KIND, "Vybrat stejný druh", false, picked);
}

/// The submenus Zobrazení, Řadit podle and Seskupit podle, appended to `m`.
pub fn view_items(app: &App, m: HMENU) {
    let v = submenu(m, "Zobrazení");
    for (name, view, id) in &VIEWS {
        append(v, *id, name, app.tab().view == *view, true);
    }
    view_defaults(app, v);
    sort_items(app, submenu(m, "Řadit podle"));
    group_items(app, submenu(m, "Seskupit podle"));
}

/// How the whole of Zobrazení is kept: one look for every folder, or fm's own.
fn view_defaults(app: &App, m: HMENU) {
    sep(m);
    append(m, C_BOXES, "Zaškrtávací políčka položek", app.prefs.boxes, true);
    sep(m);
    // How an overview looks is not for folders, nor how a place with groups of its own does.
    append(m, C_VIEW_ALL, "Použít pro všechny složky", false, !matches!(app.tab().loc, Loc::Usage { .. }) && !app.tab().loc.gives_groups());
    append(m, C_VIEW_RESET, "Obnovit výchozí zobrazení", false, true);
}

fn sort_items(app: &App, s: HMENU) {
    let t = app.tab();
    // A search by relevance has no sorting to show.
    let ranked = t.ranked();
    let here = columns::choices(app);
    for (k, key) in SORTS.iter().enumerate().filter(|(_, k)| here.contains(k)) {
        // The share of the whole is the order of the sizes.
        let on = t.sort == *key || (*key == SortKey::Size && t.sort == SortKey::Share);
        append(s, C_SORT0 + k as u32, columns::menu_title(&t.loc, *key), !ranked && on, true);
    }
    for (k, key) in sorts_shown(app).iter().enumerate() {
        append(s, C_SORT_SHOWN + k as u32, columns::menu_title(&t.loc, *key), !ranked && t.sort == *key, true);
    }
    sep(s);
    append(s, C_SORT_ASC, "Vzestupně", !ranked && t.asc, !ranked);
    append(s, C_SORT_DESC, "Sestupně", !ranked && !t.asc, !ranked);
    sep(s);
    append(s, C_FOLDERS_FIRST, "Složky nahoře", app.prefs.folders_first, true);
}

fn sorts_shown(app: &App) -> Vec<SortKey> {
    columns::shown(app).into_iter().map(|c| c.0).filter(|c| matches!(c, SortKey::Media(_))).take(SHOWN as usize).collect()
}

/// The one it is grouped by stays when its column goes.
fn groups_shown(app: &App) -> Vec<SortKey> {
    let mut v: Vec<SortKey> = columns::shown(app).into_iter().map(|c| c.0).filter(|c| crate::groups::can(*c)).take(SHOWN as usize - 1).collect();
    if let crate::groups::GroupKey::By(c) = app.tab().group
        && !v.contains(&c)
    {
        v.push(c);
    }
    v
}

fn group_items(app: &App, g: HMENU) {
    let t = app.tab();
    for (k, (key, name, ..)) in crate::groups::KEYS.iter().enumerate() {
        if k == 1 {
            sep(g);
        }
        // The date in the Recycle Bin is that of the deletion.
        let name = if *key == crate::groups::GroupKey::Modified { columns::menu_title(&t.loc, SortKey::Modified) } else { name };
        append(g, C_GROUP0 + k as u32, name, t.group == *key, !t.loc.gives_groups());
    }
    for (k, key) in groups_shown(app).iter().enumerate() {
        append(g, C_GROUP_SHOWN + k as u32, columns::menu_title(&t.loc, *key), t.group == crate::groups::GroupKey::By(*key), !t.loc.gives_groups());
    }
    let on = t.group != crate::groups::GroupKey::None && !t.loc.gives_groups();
    let asc = crate::groups::groups_ascend(&crate::groups::ctx(t, app.prefs.folders_first));
    sep(g);
    append(g, C_GROUP_ASC, "Vzestupně", on && asc, on);
    append(g, C_GROUP_DESC, "Sestupně", on && !asc, on);
    let (n, folded) = (app.shown_groups().len(), app.shown_groups().iter().filter(|g| g.closed).count());
    sep(g);
    append(g, C_FOLD_ALL, "Sbalit všechny skupiny", false, folded < n);
    append(g, C_UNFOLD_ALL, "Rozbalit všechny skupiny", false, folded > 0);
}

/// The folded view button of a narrow window: the views, then sorting and grouping.
pub fn view_menu(app: &mut App) {
    let r = app.lay.view_btn;
    let pt = crate::win::to_screen(app, r.x, r.b() + 4.0);
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        for (name, view, id) in &VIEWS {
            append(m, *id, name, app.tab().view == *view, true);
        }
        sep(m);
        sort_items(app, submenu(m, "Řadit podle"));
        group_items(app, submenu(m, "Seskupit podle"));
        view_defaults(app, m);
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        command(app, cmd);
    }
}

/// Runs a command of these menus; other ids do nothing.
pub fn command(app: &mut App, cmd: u32) {
    match cmd {
        C_BOXES => crate::prefs::change(app, |p| p.boxes = !p.boxes),
        C_FOLDERS_FIRST => crate::prefs::change(app, |p| p.folders_first = !p.folders_first),
        c if VIEWS.iter().any(|v| v.2 == c) => VIEWS.iter().filter(|v| v.2 == c).for_each(|v| app.set_view(v.1)),
        c if (C_GROUP0..C_GROUP0 + crate::groups::KEYS.len() as u32).contains(&c) => app.set_group(crate::groups::KEYS[(c - C_GROUP0) as usize].0),
        C_SORT_ASC | C_SORT_DESC => {
            let key = app.tab().sort;
            app.sort_by(key, cmd == C_SORT_ASC)
        }
        C_UP => app.up(),
        C_SEL_INVERT => app.invert_selection(),
        C_SEL_NONE => app.select_none(),
        C_SEL_KIND => app.select_same_kind(),
        c if (C_SORT_SHOWN..C_SORT_SHOWN + SHOWN).contains(&c) => sorts_shown(app).get((c - C_SORT_SHOWN) as usize).into_iter().for_each(|k| app.set_sort(*k)),
        c if (C_GROUP_SHOWN..C_GROUP_SHOWN + SHOWN).contains(&c) => groups_shown(app).get((c - C_GROUP_SHOWN) as usize).into_iter().for_each(|k| app.set_group(crate::groups::GroupKey::By(*k))),
        C_FOLD_ALL | C_UNFOLD_ALL => app.fold_all(cmd == C_FOLD_ALL),
        C_GROUP_ASC | C_GROUP_DESC => app.set_group_asc(cmd == C_GROUP_ASC),
        C_VIEW_ALL => {
            if crate::win::confirm(app, "Zobrazit takto všechny složky?\n\nZobrazení nastavené v jednotlivých složkách se tím zruší.") {
                crate::viewstore::use_for_all(app);
            }
        }
        C_VIEW_RESET => {
            if crate::win::confirm(app, "Obnovit výchozí zobrazení všech složek?\n\nZobrazení, řazení, seskupení a sloupce, které jste nastavili, se zapomenou.") {
                crate::viewstore::reset(app);
            }
        }
        // The key alone, in its natural direction; Vzestupně and Sestupně turn it.
        c if (C_SORT0..C_SORT0 + SORTS.len() as u32).contains(&c) => {
            let key = SORTS[(c - C_SORT0) as usize];
            let t = app.tab();
            if t.sort != key || t.ranked() {
                app.sort_by(key, columns::natural_asc(key));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::GroupKey;

    #[test]
    fn a_shown_column_sorts_and_groups_from_the_menus() {
        let mut app = App::new(Loc::Folder(r"Q:\sloupce".into()));
        app.offscreen = true;
        app.tab_mut().view = View::List;
        assert!(groups_shown(&app).is_empty() && sorts_shown(&app).is_empty(), "the usual columns have their places");
        let author = columns::from_id("System.Author").unwrap();
        for c in [SortKey::Ext, author] {
            columns::toggle(&mut app, c);
        }
        assert!(groups_shown(&app) == [SortKey::Ext, author] && sorts_shown(&app) == [author]);
        command(&mut app, C_GROUP_SHOWN + 1);
        command(&mut app, C_SORT_SHOWN);
        assert_eq!((app.tab().group, app.tab().sort), (GroupKey::By(author), author));
        // The menu still says what the list is grouped by when the column is gone.
        columns::toggle(&mut app, author);
        assert_eq!(groups_shown(&app), [SortKey::Ext, author]);
    }
}
