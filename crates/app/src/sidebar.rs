//! Sidebar model: places, then storage, then tags, with the Recycle Bin at the bottom. Groups are
//! set apart by dividers instead of headers.
use crate::app::Loc;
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
    },
    Tag(usize),
}

impl Row {
    fn item(label: impl Into<String>, ico: Ico, loc: Loc) -> Row {
        Row::Item { label: label.into(), ico, loc, eject: false, usage: None }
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
        if let Some(p) = fsys::known_folder(id) {
            rows.push(Row::item(fsys::display_name(&p), ico, Loc::Folder(p)));
        }
    }
    for p in prefs.favorites.iter().filter(|p| fsys::hung(p) || p.is_dir()) {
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
    if let Some(od) = fsys::onedrive().filter(|_| shown("onedrive")) {
        rows.push(Row::item(fsys::display_name(&od), Ico::Cloud, Loc::Folder(od)));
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
        // volumes() leaves network drives at 0: their capacity is not read on the UI thread.
        let usage = usage(v.total, v.free);
        rows.push(Row::Item { label: v.label, ico, loc: Loc::Folder(v.root), eject: v.removable, usage });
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
