//! Sidebar model: places, then storage, then tags, with the Recycle Bin at the bottom. Groups are
//! set apart by dividers instead of headers.
use crate::app::{App, Hit, Loc};
use crate::geom::Rect;
use crate::fsys;
use crate::phosphor::Ico;
use windows::Win32::UI::Shell::*;

#[derive(Clone, Debug)]
pub enum Row {
    /// A hairline between groups.
    Divider,
    /// Takes the height left over, so what follows sits at the bottom.
    Spacer,
    Item {
        label: String,
        ico: Ico,
        loc: Loc,
        eject: bool,
        /// A drive's used share (0..=1), shown as a bar under its name.
        usage: Option<f32>,
        /// Where in the folder tree it is (tree.rs).
        twig: crate::tree::Twig,
    },
    /// What the tree says in place of the folders in `dir`: not a target of anything.
    Note { text: &'static str, depth: usize, dir: std::path::PathBuf },
    Tag(usize),
}

impl Row {
    fn item(label: impl Into<String>, ico: Ico, loc: Loc) -> Row {
        Row::Item { label: label.into(), ico, loc, eject: false, usage: None, twig: Default::default() }
    }
}

fn usage(total: u64, free: u64) -> Option<f32> {
    (total > 0).then(|| (1.0 - free as f64 / total as f64).clamp(0.0, 1.0) as f32)
}

/// Rows the user can hide (Nastavení → Postranní panel): the saved key and the name there.
pub const OPTIONAL: [(&str, &str); 11] = [
    ("recents", "Nedávné"),
    ("desktop", "Plocha"),
    ("documents", "Dokumenty"),
    ("downloads", "Stažené soubory"),
    ("pictures", "Obrázky"),
    ("music", "Hudba"),
    ("videos", "Videa"),
    ("onedrive", "OneDrive"),
    ("network", "Síť"),
    ("tags", "Štítky"),
    ("bin", "Koš"),
];

pub fn build(prefs: &crate::app::Prefs) -> Vec<Row> {
    let shown = |key: &str| !prefs.side_hidden.iter().any(|h| h == key);
    let mut rows = Vec::new();
    // Only for who starts there; the house is the user's own folder.
    if prefs.start == "overview" {
        rows.push(Row::item(Loc::Home.title(), Ico::Compass, Loc::Home));
    }
    if shown("recents") {
        rows.push(Row::item("Nedávné", Ico::ClockCounterClockwise, Loc::Recents));
    }
    let known = [
        ("home", &FOLDERID_Profile, Ico::House),
        ("desktop", &FOLDERID_Desktop, Ico::Monitor),
        ("documents", &FOLDERID_Documents, Ico::FileText),
        ("downloads", &FOLDERID_Downloads, Ico::DownloadSimple),
        ("pictures", &FOLDERID_Pictures, Ico::Image),
        ("music", &FOLDERID_Music, Ico::MusicNotes),
        ("videos", &FOLDERID_Videos, Ico::FilmStrip),
    ];
    for (_, id, ico) in known.into_iter().filter(|k| shown(k.0)) {
        if let Some(p) = fsys::known_place(id) {
            rows.push(Row::item(fsys::display_name(&p), ico, Loc::Folder(p)));
        }
    }
    // Always there, also while its drive or server is away (dimmed then, fsys::missing).
    for p in &prefs.favorites {
        rows.push(Row::item(fsys::display_name(p), Ico::Folder, Loc::Folder(p.clone())));
    }
    for (text, scope) in &prefs.saved {
        let label = match scope {
            Some(f) => format!("{text} ({})", fsys::display_name(f)),
            None => text.clone(),
        };
        rows.push(Row::item(label, Ico::FileMagnifyingGlass, Loc::Search { text: text.clone(), scope: scope.clone() }));
    }
    rows.push(Row::Divider);
    for (name, p) in crate::cloud::folders(&fsys::onedrives(), shown("onedrive")) {
        rows.push(Row::item(name, Ico::Cloud, Loc::Folder(p)));
    }
    rows.push(Row::item("Tento počítač", Ico::DesktopTower, Loc::Computer));
    for v in fsys::volumes() {
        let ico = if v.network {
            Ico::Network
        } else if v.removable {
            Ico::Usb
        } else {
            Ico::HardDrive
        };
        // volumes() leaves network drives at 0: their capacity is not read on the UI thread, and
        // what a server has said already stays known.
        if v.total > 0 {
            crate::facts::set_space(&v.root, v.total, v.free);
        }
        let usage = usage(v.total, v.free);
        rows.push(Row::Item { label: v.label, ico, loc: Loc::Folder(v.root), eject: v.eject, usage, twig: Default::default() });
    }
    for f in crate::devices::found() {
        let ico = if f.kind == crate::devices::Kind::Device { Ico::Usb } else { Ico::Network };
        rows.push(Row::item(f.name, ico, f.loc));
    }
    if let Some(loc) = crate::devices::libraries() {
        rows.push(Row::item("Knihovny", Ico::Folder, loc));
    }
    if let Some(loc) = crate::shellns::network().filter(|_| shown("network")) {
        rows.push(Row::item("Síť", Ico::Network, loc));
    }
    if let Some(loc) = crate::cloud::linux() {
        rows.push(Row::item("Linux", Ico::HardDrives, loc));
    }
    if shown("tags") {
        rows.push(Row::Divider);
        rows.extend((0..crate::theme::TAGS.len()).map(Row::Tag));
    }
    if let Some(loc) = crate::shellns::recycle_bin().filter(|_| shown("bin")) {
        rows.push(Row::Spacer);
        rows.push(Row::Divider);
        rows.push(Row::item("Koš", Ico::Trash, loc));
    }
    rows
}

/// Builds the rows again, with the folder tree on them.
pub fn rebuild(app: &mut App) {
    let rows = build(&app.prefs);
    crate::tree::put(app, rows);
    crate::tree::refresh(app);
    crate::tree::follow_open(app);
    crate::home::follow(app);
}

/// The favourites on show: (row, place in the saved list).
fn favorites(app: &App) -> Vec<(usize, usize)> {
    let fav = &app.prefs.favorites;
    app.side_rows
        .iter()
        .enumerate()
        .filter_map(|(k, r)| match r {
            Row::Item { loc: Loc::Folder(p), ico: Ico::Folder, .. } if !crate::tree::grown(r) => fav.iter().position(|f| f == p).map(|i| (k, i)),
            _ => None,
        })
        .collect()
}

/// The line above the `n`-th favourite shown, or under the last one; without any, under the
/// known folders.
pub fn pin_edge(app: &App, n: usize) -> Rect {
    let fav = favorites(app);
    let r = match fav.get(n).or(fav.last()) {
        Some(f) if n >= fav.len() => crate::paint::side_row_rect(app, crate::tree::end(&app.side_rows, f.0)),
        Some(f) => crate::paint::side_row_rect(app, f.0),
        None => {
            let end = app.side_rows.iter().position(|r| matches!(r, Row::Divider | Row::Item { loc: Loc::Search { .. }, .. })).unwrap_or(0);
            crate::paint::side_row_rect(app, end.saturating_sub(1))
        }
    };
    let y = if n < fav.len() { r.y } else { r.b() };
    Rect::new(r.x + 8.0, y - 1.0, r.w - 16.0, 2.0)
}

thread_local! {
    /// A favourite is being dragged (one drag at a time in a process).
    static MOVING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A favourite on its way goes only among the others: a near miss must not leave a shortcut to
/// it in some folder.
pub fn moving() -> bool {
    MOVING.get()
}

/// A dragged folder at (x, y) would be pinned there: the place in the saved list and the line to
/// show. The middle of a row stays a drop into that folder.
pub fn pin_slot(app: &App, x: f32, y: f32) -> Option<(usize, Rect)> {
    if !app.sidebar_on || app.pick.is_some() || !app.lay.sidebar.contains(x, y) {
        return None;
    }
    let fav = favorites(app);
    let reach = if moving() { 24.0 } else { 6.0 };
    let edges = (0..=fav.len()).map(|n| (n, pin_edge(app, n))).filter(|(_, l)| (l.cy() - y).abs() <= reach);
    edges.min_by(|a, b| (a.1.cy() - y).abs().total_cmp(&(b.1.cy() - y).abs())).map(|(n, l)| {
        let at = fav.get(n).map_or_else(|| fav.last().map_or(app.prefs.favorites.len(), |f| f.1 + 1), |f| f.1);
        (at, l)
    })
}

fn has_row(app: &App, p: &std::path::Path) -> bool {
    app.side_rows.iter().any(|r| matches!(r, Row::Item { loc: Loc::Folder(q), .. } if q == p) && !crate::tree::grown(r))
}

/// Pins `dirs` before the favourite `at`; those that are favourites already move there.
pub fn pin(app: &mut App, at: usize, dirs: &[std::path::PathBuf]) {
    let mut dirs = dirs.to_vec();
    // Dokumenty or a drive have their row; twice would be of no use.
    dirs.retain(|p| app.prefs.favorites.contains(p) || !has_row(app, p));
    crate::prefs::change(app, move |p| place(&mut p.favorites, at, dirs));
}

fn place(fav: &mut Vec<std::path::PathBuf>, at: usize, dirs: Vec<std::path::PathBuf>) {
    let at = at.min(fav.len());
    let at = at - fav[..at].iter().filter(|f| dirs.contains(f)).count();
    fav.retain(|f| !dirs.contains(f));
    fav.splice(at..at, dirs);
}

/// The very first start: what the user pinned in Explorer is among the favourites here too.
pub fn first_run(app: &mut App) {
    crate::bg::run(app, crate::devices::quick_access, |app, mut dirs| {
        dirs.retain(|p| !has_row(app, p));
        crate::prefs::change(app, |p| p.favorites.extend(dirs));
    });
}

/// A pressed favourite left its row: it is being dragged.
pub fn drag(app: &mut App, x: f32, y: f32) -> bool {
    let Hit::SideRow(k) = app.pressed else { return false };
    if app.pick.is_some() || app.hit(x, y) == app.pressed || !favorites(app).iter().any(|f| f.0 == k) {
        return false;
    }
    if let Row::Item { loc: Loc::Folder(p), .. } = app.side_rows[k].clone() {
        MOVING.set(true);
        crate::shell::drag_favorite(app, &p);
        MOVING.set(false);
    }
    true
}

/// Re-reads the drives' fill after a file operation (the drives build() measured).
pub fn refresh_usage(rows: &mut [Row]) {
    for r in rows {
        if let Row::Item { loc: Loc::Folder(root), usage: u @ Some(_), .. } = r
            && !fsys::hung(root)
            && let Some((total, free)) = fsys::disk_space(root)
        {
            *u = usage(total, free).or(*u);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_are_placed_and_moved() {
        let v = |s: &str| s.chars().map(|c| c.to_string().into()).collect::<Vec<std::path::PathBuf>>();
        let after = |at: usize, add: &str| {
            let mut f = v("abc");
            place(&mut f, at, v(add));
            f.iter().map(|p| p.to_string_lossy().into_owned()).collect::<String>()
        };
        assert_eq!(after(0, "x"), "xabc");
        assert_eq!(after(3, "xy"), "abcxy");
        assert_eq!(after(3, "a"), "bca");
        assert_eq!(after(0, "c"), "cab");
        assert_eq!(after(1, "a"), "abc");
        assert_eq!(after(2, "a"), "bac");
        assert_eq!(after(9, "a"), "bca");
    }

    #[test]
    fn usage_is_the_used_share() {
        assert_eq!(usage(0, 0), None);
        assert_eq!(usage(100, 25), Some(0.75));
        assert_eq!(usage(100, 100), Some(0.0));
        assert_eq!(usage(100, 200), Some(0.0));
    }

    #[test]
    fn groups_are_divided_and_the_bin_is_last() {
        let prefs = crate::app::Prefs { saved: vec![("faktura".into(), None)], ..Default::default() };
        let rows = build(&prefs);
        assert!(matches!(rows.first(), Some(Row::Item { loc: Loc::Recents, .. })));
        assert_eq!(rows.iter().filter(|r| matches!(r, Row::Tag(_))).count(), crate::theme::TAGS.len());
        assert!(rows.iter().any(|r| matches!(r, Row::Item { loc: Loc::Computer, .. })));
        assert!(rows.iter().any(|r| matches!(r, Row::Item { ico: Ico::FileMagnifyingGlass, .. })));
        if crate::shellns::recycle_bin().is_some() {
            let n = rows.len();
            assert!(matches!(&rows[n - 3..], [Row::Spacer, Row::Divider, Row::Item { label, .. }] if label == "Koš"));
        }
        assert!(!matches!(rows.first(), Some(Row::Divider)));
        assert!(rows.windows(2).all(|w| !matches!(w, [Row::Divider, Row::Divider])));
    }

    #[test]
    fn hidden_rows_stay_out() {
        let all: Vec<String> = OPTIONAL.iter().map(|o| o.0.to_string()).collect();
        let rows = build(&crate::app::Prefs { side_hidden: all, ..Default::default() });
        assert!(!rows.iter().any(|r| matches!(r, Row::Tag(_) | Row::Item { loc: Loc::Recents, .. })));
        // Home and This PC always stay: there is a way everywhere from them.
        assert!(rows.iter().any(|r| matches!(r, Row::Item { ico: Ico::House, .. })));
        assert!(rows.iter().any(|r| matches!(r, Row::Item { loc: Loc::Computer, .. })));
        assert!(rows.windows(2).all(|w| !matches!(w, [Row::Divider, Row::Divider])));
        assert!(!matches!(rows.last(), Some(Row::Divider)));
    }
}
