//! „Domů“: one more list, of where people go most: the folders and favourites of the sidebar, the
//! drives, and the files opened last. It only points at them (`Loc::only_shows`): whatever would
//! delete, move, rename or change them says so instead. Folders and drives come from what the sidebar
//! knows already, so they are there in the first frame and no disk is asked for them; the recent files
//! are read on a worker and stand last, so nothing above them moves when they come.
use crate::app::{App, Loc, Tab};
use crate::fsys::{self, Entry};
use crate::groups::Given;
use crate::sidebar::Row;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// The groups in their order.
const GROUPS: [&str; 3] = ["Složky", "Jednotky", "Nedávné soubory"];
const FOLDERS: usize = 0;
const DRIVES: usize = 1;
const FILES: usize = 2;
/// So many recent files.
const RECENT: usize = 12;

thread_local! {
    /// The recent files as they were read last, for every window: they are there at once when the
    /// page opens again.
    static READ: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    /// Windows whose worker reads them now, and whether they were asked for once more meanwhile.
    static READING: RefCell<Vec<(isize, bool)>> = const { RefCell::new(Vec::new()) };
}

/// A drive's row, here and in "Tento počítač". Its capacity is what was read last (facts::ask reads
/// it again); a network drive has none until its server has answered.
pub fn drive(name: String, root: PathBuf) -> Entry {
    let size = crate::facts::drive(&root).map_or(0, |d| d.0);
    Entry { name, is_dir: true, size, attrs: 0x10, ..fsys::bare_entry(&root) }
}

/// A folder under the name the sidebar has for it. One that is away is dimmed, as there.
fn folder(label: &str, p: &Path) -> Entry {
    let away = fsys::missing(p);
    let bare = fsys::bare_entry(p);
    Entry { is_dir: true, attrs: if away { 0 } else { 0x10 }, sized: away, label: (bare.name != label).then(|| label.into()), ..bare }
}

/// The rows, and the group of each. A folder pinned twice, or a drive among the favourites, is there
/// once.
fn entries(app: &App) -> (Vec<Entry>, Given) {
    let rows: Vec<(&String, &Loc)> = app.side_rows.iter().filter(|r| !crate::tree::grown(r)).filter_map(|r| if let Row::Item { label, loc, .. } = r { Some((label, loc)) } else { None }).collect();
    // The folders stand above "Tento počítač", its drives below it.
    let (above, below) = rows.split_at(rows.iter().position(|r| *r.1 == Loc::Computer).unwrap_or(rows.len()));
    let at = |v: &[(&String, &Loc)]| v.iter().filter_map(|(l, loc)| Some((l.to_string(), loc.folder()?.to_path_buf()))).collect::<Vec<_>>();
    let found = crate::devices::found();
    let drives = at(below).into_iter().filter(|(_, p)| !found.iter().any(|f| f.loc.folder() == Some(p))).map(|(l, p)| drive(l, p)).chain(crate::devices::entries());
    let folders = at(above).into_iter().map(|(l, p)| folder(&l, &p));
    let mut given = Given { labels: GROUPS.map(String::from).to_vec(), of: Default::default() };
    let mut v: Vec<(usize, Entry)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let files = READ.with(|r| r.borrow().clone());
    for (g, e) in drives.map(|e| (DRIVES, e)).chain(folders.map(|e| (FOLDERS, e))).chain(files.into_iter().map(|e| (FILES, e))) {
        let p = e.path_in(Path::new(""));
        if seen.insert(p.to_string_lossy().to_lowercase()) {
            given.of.insert(p, g);
            v.push((g, e));
        }
    }
    v.sort_by_key(|r| r.0);
    (v.into_iter().map(|r| r.1).collect(), given)
}

/// The place lists itself (App::reload); [`look`] follows for what is not known yet.
pub fn list(app: &mut App) -> Vec<Entry> {
    let (v, given) = entries(app);
    app.tab_mut().given = given;
    v
}

/// Whether a row of the page is a drive or a phone.
pub fn is_drive(t: &Tab, e: &Entry) -> bool {
    let p = e.path_in(Path::new(""));
    e.shell.is_some() || t.given.of.get(&p).map_or(p.parent().is_none(), |&g| g == DRIVES)
}

/// The sidebar's row for the one folder or drive selected: its menu is that row's.
pub fn side_row(app: &App) -> Option<usize> {
    let t = app.tab();
    let i = t.sel.first().filter(|_| t.loc == Loc::Home && t.sel.count() == 1)?;
    let to = crate::shellns::loc_of(app, i)?;
    app.side_rows.iter().position(|r| matches!(r, Row::Item { loc, .. } if *loc == to) && !crate::tree::grown(r))
}

/// The sidebar, the drives or the recent files changed: the page follows where it is on screen, and
/// what is selected stays so. Rows that are the same are left alone. (A tab that is not shown lists
/// again when it is.)
pub fn follow(app: &mut App) {
    // Beside a folder opened from it in Columns: listed on the way back.
    app.tabs.iter_mut().flat_map(|t| &mut t.cols_left).filter(|p| p.place == Some(Loc::Home)).for_each(|p| p.due = true);
    crate::panes::showing(app, &Loc::Home, |app| {
        // Not listed yet, or under a press: it lists itself in a moment.
        if app.tab().loaded_dir.is_none() || app.busy() {
            app.tab_mut().stale = true;
            return;
        }
        let first = app.prefs.folders_first;
        let (mut v, given) = entries(app);
        if let Some(f) = crate::pick::filter_of(app) {
            v.retain(|e| crate::pick::shows(&f, e));
        }
        let t = app.tab();
        if !t.ranked() {
            crate::listsort::Order::of(t, first).sort(&mut v, &t.dir());
        }
        if crate::groups::wanted(t) {
            v.sort_by_key(|e| given.of[&e.path_in(Path::new(""))]);
        }
        let same = |(a, b): (&Entry, &Entry)| a.id() == b.id() && a.shell == b.shell && a.shown(true) == b.shown(true) && (a.size, a.modified, a.attrs) == (b.size, b.modified, b.attrs);
        if v.len() == t.entries.len() && v.iter().zip(&t.entries).all(same) {
            return;
        }
        app.tab_mut().given = given;
        app.fill(v);
        app.invalidate();
    });
}

/// This window's worker is done, or was given up with its window.
struct Reading(isize);

impl Drop for Reading {
    fn drop(&mut self) {
        READING.with(|r| r.borrow_mut().retain(|x| x.0 != self.0));
    }
}

/// Reads the recent files again on a worker, one at a time in a window; every window's page follows.
pub fn look(app: &mut App) {
    // The page is listed before its window is made, which has no place for the answer until then:
    // win::open_window asks once it is there.
    if app.hwnd.is_invalid() && !app.offscreen {
        return;
    }
    let me = app.hwnd.0 as isize;
    let under_way = READING.with(|r| {
        let mut r = r.borrow_mut();
        let old = r.iter_mut().find(|x| x.0 == me).map(|x| x.1 = true);
        if old.is_none() {
            r.push((me, false));
        }
        old.is_some()
    });
    if under_way {
        return;
    }
    let mine = Reading(me);
    crate::bg::run(app, read, move |app, v| {
        let again = READING.with(|r| r.borrow().iter().any(|x| *x == (mine.0, true)));
        drop(mine);
        READ.with(|r| *r.borrow_mut() = v);
        follow(app);
        crate::win::for_each_other_app(app.hwnd, follow);
        if again {
            look(app);
        }
    });
}

#[cfg(not(test))]
fn read() -> Vec<Entry> {
    crate::shell::recent_items(RECENT)
}

/// Tests never see what the user opened: only the files they name (`tests::page`), on this thread.
#[cfg(test)]
fn read() -> Vec<Entry> {
    tests::FILES.with(|f| fsys::entries_of(f.borrow().iter().take(RECENT).cloned().collect()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::View;
    use crate::fsys::SortKey;
    use crate::groups::GroupKey;
    use crate::phosphor::Ico;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    thread_local!(pub static FILES: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) });

    /// The page with these folders as favourites, these recent files and a drive Q: that is not
    /// there. Nothing of the user's is in it: no known folder, no drive.
    pub fn page(favorites: &[PathBuf], recent: &[PathBuf]) -> App {
        FILES.with(|f| *f.borrow_mut() = recent.to_vec());
        let mut app = App::new(Loc::Home);
        app.offscreen = true;
        app.prefs.side_hidden = crate::sidebar::OPTIONAL.iter().map(|o| o.0.to_string()).chain(["home".into()]).collect();
        app.prefs.favorites = favorites.to_vec();
        places(&mut app);
        app.reload(None);
        app
    }

    /// The sidebar is built again as by `sidebar::rebuild`, without the drives of this computer.
    pub fn places(app: &mut App) {
        let mut rows = crate::sidebar::build(&app.prefs);
        rows.retain(|r| !matches!(r, Row::Item { loc: Loc::Folder(p), .. } if p.parent().is_none()));
        let pc = rows.iter().position(|r| matches!(r, Row::Item { loc: Loc::Computer, .. })).unwrap();
        rows.insert(pc + 1, Row::Item { label: "Data (Q:)".into(), ico: Ico::HardDrive, loc: Loc::Folder(r"Q:\".into()), eject: true, usage: Some(0.75), twig: Default::default() });
        crate::tree::put(app, rows);
        follow(app);
    }

    /// Folders and files of a test; the files get older one by one.
    fn made(tag: &str, dirs: &[&str], files: &[&str]) -> (PathBuf, Vec<PathBuf>, Vec<PathBuf>) {
        let root = std::env::temp_dir().join(format!("fm-home-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in dirs {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for (k, f) in files.iter().enumerate() {
            std::fs::write(root.join(f), vec![b'x'; 10 * (files.len() - k)]).unwrap();
        }
        let all = |v: &[&str]| v.iter().map(|n| root.join(n)).collect::<Vec<_>>();
        (root.clone(), all(dirs), all(files))
    }

    fn names(app: &App) -> Vec<&str> {
        app.tab().entries.iter().map(|e| e.shown(true)).collect()
    }

    fn groups(app: &App) -> Vec<(&str, usize, bool)> {
        app.shown_groups().iter().map(|g| (g.label.as_str(), g.len, g.closed)).collect()
    }

    fn select(app: &mut App, name: &str) {
        let i = names(app).iter().position(|n| *n == name).unwrap_or_else(|| panic!("no {name}"));
        app.tab_mut().sel.select_only(i);
    }

    fn selected(app: &App) -> Vec<&str> {
        app.tab().sel.indices().into_iter().map(|i| app.tab().entries[i].shown(true)).collect()
    }

    #[test]
    fn folders_then_drives_then_recent_files() {
        let (root, dirs, files) = made("order", &["Zakázky", "Archiv"], &["z.txt", "a.pdf"]);
        // Twice among the favourites, and a drive among them: each is there once.
        let favorites = [&dirs[..], &[dirs[0].clone(), r"Q:\".into()]].concat();
        let app = page(&favorites, &files);
        assert_eq!(names(&app), ["Zakázky", "Archiv", "Data (Q:)", "z.txt", "a.pdf"], "as the sidebar and Windows have them");
        assert_eq!(groups(&app), [("Složky", 2, false), ("Jednotky", 1, false), ("Nedávné soubory", 2, false)]);
        let t = app.tab();
        assert_eq!((t.view, t.ranked(), t.loading, t.error.as_deref()), (View::Tiles, true, false, None));
        assert_eq!(t.entries.iter().map(|e| (t.is_drive(e), e.is_dir)).collect::<Vec<_>>(), [(false, true), (false, true), (true, true), (false, false), (false, false)]);
        // A drive's size is what was read last.
        crate::facts::set_space(Path::new(r"Z:\"), 100, 25);
        assert_eq!(drive("Data".into(), r"Z:\".into()).size, 100);
        // Twelve at most, and a group with nothing in it is not shown.
        let app = page(&[], &(0..20).map(|n| { let p = root.join(format!("{n}.txt")); std::fs::write(&p, "x").unwrap(); p }).collect::<Vec<_>>());
        assert_eq!(groups(&app), [("Jednotky", 1, false), ("Nedávné soubory", 12, false)]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The rows come from what the sidebar knows: a drive that is not there is listed as it said
    /// last, and a favourite on a drive that hangs is not asked about.
    #[test]
    fn no_disk_is_asked() {
        let far = crate::fsys::free_drive(3);
        crate::fsys::hangs(&far, true);
        let t = std::time::Instant::now();
        let app = page(&[far.join("Fotky")], &[]);
        assert!(t.elapsed() < std::time::Duration::from_secs(3), "{:?}", t.elapsed());
        assert_eq!(names(&app), ["Fotky", "Data (Q:)"]);
        assert!(!app.tab().entries[0].missing(), "nothing is known about it");
        crate::fsys::hangs(&far, false);
    }

    /// One that is known to be gone is dimmed as in the sidebar.
    #[test]
    fn a_favourite_that_is_away_says_so() {
        let (root, dirs, _) = made("away", &["tu"], &[]);
        let app = page(&[dirs[0].clone(), root.join("jinde")], &[]);
        assert_eq!(app.tab().entries.iter().map(|e| (e.shown(true), e.missing(), e.is_dir)).collect::<Vec<_>>(), [("tu", false, true), ("jinde", true, true), ("Data (Q:)", false, true)]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Recent files come late: nothing above them moves and what is selected stays so.
    #[test]
    fn late_files_move_nothing() {
        let (root, dirs, files) = made("late", &["a", "b", "c"], &["1.txt", "2.txt"]);
        for view in [View::Tiles, View::List, View::Icons] {
            READ.with(|r| r.borrow_mut().clear());
            let mut app = page(&dirs, &[]);
            app.set_view(view);
            select(&mut app, "b");
            let place = |app: &App| (0..4).map(|i| app.item_rect(i)).chain((0..2).map(|g| app.group_header_rect(g))).collect::<Vec<_>>();
            let before = place(&app);
            FILES.with(|f| *f.borrow_mut() = files.clone());
            look(&mut app);
            assert_eq!(names(&app), ["a", "b", "c", "Data (Q:)", "1.txt", "2.txt"]);
            assert_eq!((place(&app) == before, selected(&app)), (true, vec!["b"]), "{view:?}");
            // Opened again they are there at once, before a worker has looked.
            app.go(Loc::Computer);
            READ.with(|r| assert_eq!(r.borrow().len(), 2));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Pinning, hiding and a drive that goes: the page follows, a folded group stays folded, and rows
    /// that are the same are left alone.
    #[test]
    fn it_follows_the_sidebar() {
        let (root, dirs, files) = made("follow", &["a", "b", "c"], &["1.txt"]);
        let mut app = page(&dirs[..2], &files);
        app.tab_mut().closed.insert("Jednotky".into());
        app.reload(None);
        select(&mut app, "b");
        app.prefs.favorites = vec![dirs[2].clone(), dirs[1].clone(), dirs[0].clone()];
        places(&mut app);
        assert_eq!((names(&app), selected(&app)), (vec!["c", "b", "a", "Data (Q:)", "1.txt"], vec!["b"]));
        assert_eq!(groups(&app), [("Složky", 3, false), ("Jednotky", 1, true), ("Nedávné soubory", 1, false)]);
        let at = app.tab().loaded_at;
        places(&mut app);
        look(&mut app);
        assert_eq!(app.tab().loaded_at, at, "listed again for nothing");
        // Not under a press: afterwards.
        app.pressed = crate::app::Hit::Row(1);
        app.prefs.favorites.remove(0);
        places(&mut app);
        assert_eq!(names(&app).len(), 5);
        app.pressed = crate::app::Hit::None;
        app.flush_deferred();
        assert_eq!((names(&app), selected(&app)), (vec!["b", "a", "Data (Q:)", "1.txt"], vec!["b"]));
        // Unplugged.
        app.side_rows.retain(|r| !matches!(r, Row::Item { ico: Ico::HardDrive, .. }));
        follow(&mut app);
        assert_eq!(names(&app), ["b", "a", "1.txt"]);
        // In the other pane too.
        crate::panes::open(&mut app, Loc::Computer);
        app.prefs.favorites.clear();
        crate::panes::activate(&mut app);
        assert_eq!(app.tab().loc, Loc::Computer);
        places(&mut app);
        assert_eq!(crate::panes::beside(&mut app, |a| names(a).len()), Some(2));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The way it really goes: what is pinned or hidden in the sidebar, and a drive that comes or
    /// goes, is on the page without anybody asking for it.
    #[test]
    fn a_change_of_the_sidebar_reaches_the_page_by_itself() {
        let (root, dirs, _) = made("pinned", &["a", "b", "c"], &[]);
        let mut app = page(&dirs[..2], &[]);
        select(&mut app, "b");
        // Windows says so: Q: is gone. (This computer's own drives are there from now on.)
        crate::win::follow_drives_in(&mut app, |p| p == Path::new(r"Q:\"));
        assert_eq!((app.tab().loc.clone(), names(&app).contains(&"Data (Q:)"), selected(&app)), (Loc::Home, false, vec!["b"]));
        let folders = |app: &App| {
            let n = app.shown_groups()[0].len;
            names(app)[..n].join(" ")
        };
        crate::prefs::change(&mut app, |p| p.favorites.push(dirs[2].clone()));
        assert_eq!((folders(&app).as_str(), selected(&app)), ("a b c", vec!["b"]));
        // Also with the row of the page above them, in another order.
        crate::prefs::change(&mut app, |p| (p.start, p.favorites) = ("overview".into(), vec![dirs[2].clone(), dirs[1].clone()]));
        assert_eq!((folders(&app).as_str(), selected(&app)), ("c b", vec!["b"]));
        crate::prefs::change(&mut app, |p| p.side_hidden.retain(|k| k != "desktop"));
        assert_eq!((app.shown_groups()[0].len, selected(&app)), (3, vec!["b"]), "a known folder is shown again");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Sorting works inside the groups and is remembered, as the view is; the third click and
    /// „Obnovit výchozí zobrazení“ are back at the order of the sidebar.
    #[test]
    fn it_remembers_its_sorting() {
        let (root, dirs, files) = made("sort", &["b", "a"], &["y.txt", "x.txt"]);
        let mut app = page(&dirs, &files);
        let own = vec!["b", "a", "Data (Q:)", "y.txt", "x.txt"];
        let away_and_back = |app: &mut App| {
            app.go(Loc::Computer);
            app.go(Loc::Home);
        };
        app.set_sort(SortKey::Name);
        app.set_view(View::List);
        let sorted = vec!["a", "b", "Data (Q:)", "x.txt", "y.txt"];
        assert_eq!(names(&app), sorted);
        away_and_back(&mut app);
        assert_eq!((names(&app), app.tab().view, app.tab().ranked()), (sorted.clone(), View::List, false));
        // Another tab opens so too, and the way back keeps what was there.
        app.back();
        app.back();
        assert_eq!((app.tab().loc.clone(), names(&app)), (Loc::Home, sorted.clone()));
        app.new_tab(Loc::Home);
        assert_eq!(names(&app), sorted);
        app.set_sort(SortKey::Name);
        assert_eq!(names(&app), ["b", "a", "Data (Q:)", "y.txt", "x.txt"], "groups do not turn");
        app.set_sort(SortKey::Name);
        assert!(app.tab().ranked());
        assert_eq!(names(&app), own);
        away_and_back(&mut app);
        assert_eq!((names(&app), app.tab().ranked()), (own.clone(), true));
        app.set_sort(SortKey::Size);
        crate::viewstore::reset(&mut app);
        assert_eq!((names(&app), app.tab().view), (own, View::Tiles));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Alt+Home and the keyboard's own key, from anywhere; Home alone stays the first item.
    #[test]
    fn the_keys_lead_there() {
        let mut app = page(&[], &[]);
        for (vk, alt) in [(VK_HOME, true), (VK_BROWSER_HOME, false)] {
            app.go(Loc::Computer);
            app.key(vk, false, false, alt);
            assert_eq!(app.tab().loc, Loc::Home);
        }
        // Without a second pane too: opening one would not help.
        app.tab_mut().sel.select_only(0);
        app.key(VK_M, true, true, false);
        assert_eq!(app.status_note.take().map(|n| n.text).as_deref(), Loc::Home.refusal());
        app.key(VK_HOME, false, false, false);
        assert_eq!((app.tab().loc.clone(), app.tab().sel.focus), (Loc::Home, Some(0)));
        app.key(VK_UP, false, false, true);
        assert_eq!(app.tab().loc, Loc::Computer);
        // Once in the palette, also while the sidebar has it.
        for _ in 0..2 {
            crate::palette::open(&mut app);
            crate::palette::filter(&mut app, "prejit domu");
            assert_eq!(crate::palette::rows(&app).iter().filter(|r| r.0 == "Přejít: Domů").count(), 1);
            app.go(Loc::Computer);
            crate::palette::run(&mut app, None);
            assert_eq!(app.tab().loc, Loc::Home);
            app.side_rows.insert(0, Row::Item { label: "Domů".into(), ico: Ico::Monitor, loc: Loc::Home, eject: false, usage: None, twig: Default::default() });
        }
    }

    /// Enter goes on from here, Ctrl+Enter in a new tab; a file opens by its program.
    #[test]
    fn its_rows_open() {
        let (root, dirs, files) = made("open", &["a", "b"], &["1.txt"]);
        let mut app = page(&dirs, &files);
        select(&mut app, "b");
        app.key(VK_RETURN, false, false, false);
        assert_eq!((app.tab().loc.clone(), app.tabs.len()), (Loc::Folder(dirs[1].clone()), 1));
        app.back();
        assert_eq!(selected(&app), ["b"]);
        app.key(VK_RETURN, true, false, false);
        assert_eq!((app.tab().loc.clone(), app.tabs.len()), (Loc::Folder(dirs[1].clone()), 2));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A double click opens a row and folds a group; beside them it does nothing.
    #[test]
    fn a_double_click_opens() {
        let (root, dirs, files) = made("dclick", &["a", "b"], &["1.txt"]);
        let mut app = page(&dirs, &files);
        let below = app.item_rect(3).b() + 40.0;
        for view in [View::Tiles, View::List, View::Icons] {
            app.set_view(view);
            let r = app.group_header_rect(1);
            app.double_click(r.x + 30.0, r.cy());
            assert_eq!(groups(&app)[1], ("Jednotky", 1, true), "{view:?}");
            app.double_click(r.x + 30.0, r.cy());
            app.double_click(r.x + 30.0, below + 200.0);
            assert_eq!((app.tab().loc.clone(), groups(&app)[1]), (Loc::Home, ("Jednotky", 1, false)));
            let r = app.item_rect(1);
            app.double_click(r.x + 40.0, r.cy());
            assert_eq!((app.tab().loc.clone(), app.tabs.len()), (Loc::Folder(dirs[1].clone()), 1), "{view:?}");
            app.back();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Nothing to show is no error and no wait, and what comes later is there.
    #[test]
    fn an_empty_page_says_so() {
        let (root, dirs, _) = made("empty", &["a"], &[]);
        let mut app = page(&[], &[]);
        app.side_rows.retain(|r| !matches!(r, Row::Item { ico: Ico::HardDrive, .. }));
        follow(&mut app);
        let t = app.tab();
        assert_eq!((t.entries.len(), t.loading, t.waiting, t.error.as_deref(), app.shown_groups().len()), (0, false, false, None, 0));
        app.key(VK_DOWN, false, false, false);
        app.key(VK_RETURN, false, false, false);
        assert_eq!(app.tab().loc, Loc::Home);
        app.prefs.favorites = dirs;
        places(&mut app);
        assert_eq!(names(&app), ["a", "Data (Q:)"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Its groups are its own: every row of „Seskupit podle“ is grey but for folding.
    #[test]
    fn it_cannot_be_grouped_otherwise() {
        let mut app = page(&[], &[]);
        for (loc, grey) in [(Loc::Home, true), (Loc::Computer, false)] {
            app.go(loc.clone());
            crate::shell::menudev::log();
            crate::viewmenu::view_menu(&mut app);
            let log = crate::shell::menudev::log();
            let rows: Vec<&str> = log.lines().skip_while(|l| !l.starts_with("Seskupit podle")).skip(1).take_while(|l| l.starts_with("  ")).filter(|l| !l.contains("všechny skupiny") && !l.contains("---")).collect();
            assert!(rows.len() > 5, "{log}");
            assert_eq!(rows[..5].iter().all(|l| l.contains("šedá")), grey, "{loc:?}\n{log}");
        }
    }

    /// fm's own operations and F5 read the recent files again, also for a window that shows another
    /// tab meanwhile.
    #[test]
    fn operations_and_f5_read_the_files_again() {
        let (root, dirs, files) = made("again", &["a"], &["1.txt", "2.txt", "3.txt"]);
        let mut app = page(&dirs, &files[..1]);
        select(&mut app, "a");
        FILES.with(|f| *f.borrow_mut() = files[..2].to_vec());
        crate::undo::refresh(&mut app);
        assert_eq!((names(&app), selected(&app)), (vec!["a", "Data (Q:)", "1.txt", "2.txt"], vec!["a"]));
        FILES.with(|f| *f.borrow_mut() = files.clone());
        app.key(VK_F5, false, false, false);
        // (F5 asks for the drives of this computer too.)
        let recent = |app: &App| names(app).into_iter().filter(|n| n.ends_with(".txt")).collect::<Vec<_>>().join(" ");
        assert_eq!((recent(&app).as_str(), selected(&app)), ("1.txt 2.txt 3.txt", vec!["a"]));
        // Deleted or moved: gone from the page, whichever tab is in front.
        app.new_tab(Loc::Computer);
        std::fs::remove_file(&files[1]).unwrap();
        FILES.with(|f| *f.borrow_mut() = vec![files[0].clone(), files[2].clone()]);
        crate::undo::refresh(&mut app);
        app.switch_tab(0);
        assert_eq!(recent(&app), "1.txt 3.txt");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The row of the page on top of the sidebar moves the places for favourites down with them and
    /// changes nothing else about them.
    #[test]
    fn favourites_are_placed_under_its_row_too() {
        let (root, dirs, _) = made("pin", &["a", "b", "c"], &[]);
        let slots = |app: &App| {
            (0..=3).map(|n| {
                let r = crate::sidebar::pin_edge(app, n);
                let (at, line) = crate::sidebar::pin_slot(app, r.cx(), r.cy()).unwrap();
                assert_eq!(line, r);
                (at, r.y)
            }).collect::<Vec<_>>()
        };
        let mut without = page(&dirs, &[]);
        (without.w, without.h) = (1100.0, 700.0);
        without.relayout();
        let mut app = page(&dirs, &[]);
        (app.w, app.h) = (1100.0, 700.0);
        app.prefs.start = "overview".into();
        places(&mut app);
        app.relayout();
        assert!(matches!(&app.side_rows[0], Row::Item { loc: Loc::Home, .. }));
        let (a, b) = (slots(&without), slots(&app));
        let row = b[0].1 - a[0].1;
        assert!(row > 20.0);
        assert_eq!(b, a.iter().map(|(at, y)| (*at, y + row)).collect::<Vec<_>>());
        // Its own row takes no favourite: neither its middle nor its upper edge.
        let top = crate::paint::side_row_rect(&app, 0);
        assert!([top.y, top.cy()].iter().all(|y| crate::sidebar::pin_slot(&app, top.cx(), *y).is_none()));
        // The last one goes first.
        crate::sidebar::pin(&mut app, 0, &dirs[2..]);
        assert_eq!((app.prefs.favorites.clone(), app.shown_groups()[0].len), (vec![dirs[2].clone(), dirs[0].clone(), dirs[1].clone()], 3));
        assert_eq!(names(&app)[..3], ["c", "a", "b"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Files, and whatever is selected together, have the items' menu without what changes them.
    #[test]
    fn files_and_mixed_selections_have_the_items_menu() {
        let (root, dirs, files) = made("mixed", &["a", "b"], &["1.zip", "2.txt"]);
        let mut app = page(&dirs, &files);
        crate::panes::open(&mut app, Loc::Folder(root.clone()));
        for picked in [&["1.zip"][..], &["1.zip", "2.txt"], &["a", "2.txt"], &["a", "b"], &["a", "Data (Q:)", "2.txt"]] {
            select(&mut app, picked[0]);
            for n in &picked[1..] {
                let i = names(&app).iter().position(|m| m == n).unwrap();
                app.tab_mut().sel.toggle(i);
            }
            crate::shell::menudev::log();
            crate::shell::item_menu(&mut app, Default::default());
            let log = crate::shell::menudev::log();
            let has = |s: &&str| log.lines().any(|l| l.strip_prefix(*s).is_some_and(|r| r.starts_with(" | ") || r.starts_with(" [")));
            let changes = ["Vyjmout", "Přejmenovat", "Přesunout do koše", "Přesunout do druhého panelu", "Zabalit do ZIP", "Zabalit do jiného formátu", "Rozbalit vše", "Rozbalit do…", "Duplikovat"];
            assert_eq!(changes.iter().filter(|s| has(s)).count(), 0, "{picked:?}\n{log}");
            assert!(["Otevřít", "Kopírovat cestu", "Vlastnosti"].iter().all(|s| has(s)), "{picked:?}\n{log}");
            // A drive among them is not copied, as in "Tento počítač"; what is with it can be put aside.
            assert_eq!([has(&"Kopírovat"), has(&"Odložit na poličku")], [!picked.contains(&"Data (Q:)"), true], "{picked:?}\n{log}");
            assert_eq!(has(&"Otevřít umístění souboru"), picked.len() == 1, "{picked:?}\n{log}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A second click on what is selected would rename elsewhere. Nobody asked for it here, so there
    /// is nothing to be refused.
    #[test]
    fn a_slow_second_click_is_only_a_click() {
        let (root, dirs, _) = made("slow", &["Zakázky z jara"], &[]);
        let mut app = page(&dirs, &[]);
        for (loc, armed) in [(Loc::Home, false), (Loc::Recents, true)] {
            app.tab_mut().loc = loc;
            select(&mut app, "Zakázky z jara");
            app.focus = crate::app::Focus::Content;
            app.tab_mut().view = View::List;
            app.relayout();
            let r = app.item_rect(0);
            app.mouse_down(r.x + 60.0, r.cy(), false, false);
            app.mouse_up(r.x + 60.0, r.cy(), false, false);
            assert_eq!((selected(&app), crate::win::slow_armed()), (vec!["Zakázky z jara"], armed));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// One folder or drive has the menu of its row in the sidebar, whatever it is called there.
    #[test]
    fn one_folder_or_drive_has_the_sidebars_menu() {
        let (root, dirs, files) = made("menu", &["a", "b"], &["1.txt"]);
        let mut app = page(&dirs, &files);
        let pt = windows::Win32::Foundation::POINT::default();
        // The rows of fm: those of Windows come when they come, with a row that says so until then.
        let rows = || crate::shell::menudev::log().lines().filter(|l| l.contains("[0x80") && !l.contains("se načítají")).collect::<Vec<_>>().join("\n");
        for name in ["a", "Data (Q:)"] {
            select(&mut app, name);
            let k = side_row(&app).unwrap();
            assert!(matches!(&app.side_rows[k], Row::Item { label, .. } if label == name));
            rows();
            crate::shell::item_menu(&mut app, pt);
            let here = rows();
            crate::shell::sidebar_menu(&mut app, k, pt);
            assert_eq!(here, rows(), "{name}");
            let has = |s: &str| here.lines().any(|l| l.starts_with(s));
            assert_eq!((has("Vysunout"), has("Odebrat z oblíbených"), has("Vlastnosti"), has("Vyjmout"), has("Přesunout do koše")), (name != "a", name == "a", true, false, false), "{here}");
        }
        select(&mut app, "1.txt");
        assert_eq!(side_row(&app), None);
        app.tab_mut().sel.select_all();
        assert_eq!(side_row(&app), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Its row stands on top of the sidebar for who starts there, at once in every window; "home" and
    /// nothing stay the user's own folder.
    #[test]
    fn where_fm_starts() {
        use crate::target::start_loc;
        let own = start_loc("");
        assert!(matches!(own, Loc::Folder(_)) && start_loc("home") == own && start_loc("overview") == Loc::Home);
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        let on_top = |app: &App| matches!(app.side_rows.first(), Some(Row::Item { label, loc: Loc::Home, ico: Ico::Compass, .. }) if label == "Domů");
        assert!(!on_top(&app));
        for (start, there) in [("overview", true), ("home", false), ("overview", true), ("computer", false)] {
            crate::prefs::change(&mut app, |p| p.start = start.into());
            assert_eq!((on_top(&app), app.side_rows.iter().filter(|r| matches!(r, Row::Item { loc: Loc::Home, .. })).count()), (there, there as usize), "{start}");
        }
    }

    /// Two panes, the page on the right: a row opened from it in Columns, and what changed meanwhile
    /// is there on the way back.
    #[test]
    fn in_columns_it_is_listed_on_the_way_back() {
        let (root, dirs, _) = made("columns", &["a", "b"], &[]);
        std::fs::create_dir(dirs[0].join("dál")).unwrap();
        let mut app = page(&dirs[..1], &[]);
        app.tab_mut().view = View::Columns;
        select(&mut app, "a");
        crate::views::sync_columns(&mut app);
        assert!(crate::views::column_right(&mut app, true));
        assert_eq!(app.tab().loc, Loc::Folder(dirs[0].clone()));
        app.prefs.favorites = dirs.clone();
        places(&mut app);
        assert!(crate::views::column_left(&mut app));
        assert_eq!((app.tab().loc.clone(), names(&app)), (Loc::Home, vec!["a", "b", "Data (Q:)"]));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A page with the folder "a" in it, and in Columns gone into that folder, which has three files.
    fn into_a(tag: &str, first: impl FnOnce(&mut App)) -> (PathBuf, Loc, App) {
        let (root, dirs, _) = made(tag, &["a"], &[]);
        ["1.txt", "2.txt", "3.txt"].iter().for_each(|n| std::fs::write(dirs[0].join(n), n).unwrap());
        let mut app = page(&dirs, &[]);
        first(&mut app);
        app.set_view(View::Columns);
        select(&mut app, "a");
        crate::views::sync_columns(&mut app);
        assert!(crate::views::column_right(&mut app, true));
        let folder = Loc::Folder(dirs[0].clone());
        assert_eq!(app.tab().loc, folder);
        (root, folder, app)
    }

    /// Nor does the size of the icons go on to the next column, or get remembered there.
    #[test]
    fn the_size_of_icons_stays_with_its_place() {
        let (root, a, mut app) = into_a("col-icon", |app| {
            app.tab_mut().icon = 128.0;
            crate::viewstore::record(app);
        });
        app.sort_by(SortKey::Size, false);
        assert_eq!((app.tab().icon, crate::viewstore::look(&a).icon), (64.0, 64.0));
        assert!(crate::views::column_left(&mut app));
        assert_eq!(app.tab().icon, 128.0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A picker does not ask how the folder was kept.
    #[test]
    fn a_folder_opened_in_columns_has_no_groups_of_the_page() {
        let (root, _, mut app) = into_a("col-given", |app| app.pick = Some(crate::pick::Picker::offline(Default::default())));
        app.set_view(View::List);
        assert_eq!((app.tab().group, groups(&app)), (GroupKey::None, vec![]));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn groups_chosen_in_a_folder_beside_it_do_not_come_to_the_page() {
        let mut own = Vec::new();
        let (root, _, mut app) = into_a("col-group", |app| own = groups(app).iter().map(|g| g.0.to_string()).collect());
        app.set_group(GroupKey::Kind);
        assert!(crate::views::column_left(&mut app));
        app.set_view(View::List);
        assert_eq!((app.tab().group, groups(&app).iter().map(|g| g.0.to_string()).collect::<Vec<_>>()), (GroupKey::Given, own));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// By free space, which no folder has a column for: every file has the same.
    #[test]
    fn an_order_only_the_page_has_stays_with_it_in_columns() {
        let (root, folder, mut app) = into_a("col-sort", |app| app.sort_by(SortKey::Free, false));
        assert_eq!((names(&app), app.tab().sort, app.tab().asc), (vec!["1.txt", "2.txt", "3.txt"], SortKey::Name, true));
        crate::viewstore::record(&app);
        assert_eq!(crate::viewstore::look(&folder).sort, SortKey::Name);
        assert!(crate::views::column_left(&mut app));
        assert_eq!((app.tab().sort, app.tab().asc), (SortKey::Free, false));
        assert_eq!(app.tab().col_right.as_ref().unwrap().entries[0].name, "1.txt");
        // One chosen in the folder is that of all columns, as ever.
        assert!(crate::views::column_right(&mut app, true));
        app.sort_by(SortKey::Size, false);
        assert!(crate::views::column_left(&mut app));
        assert_eq!((app.tab().sort, app.tab().asc), (SortKey::Size, false));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Nor does a folder take over those of the one before it, and nothing foreign is remembered.
    #[test]
    fn groups_of_a_folder_do_not_go_on_into_the_next_column() {
        let (root, a, mut app) = into_a("col-deep", |app| std::fs::create_dir(app.tab().path_of(0).join("b")).unwrap());
        app.set_group(GroupKey::Kind);
        select(&mut app, "b");
        crate::views::sync_columns(&mut app);
        assert!(crate::views::column_right(&mut app, false));
        let b = Loc::Folder(a.folder().unwrap().join("b"));
        assert_eq!((&app.tab().loc, app.tab().group), (&b, GroupKey::None));
        app.sort_by(SortKey::Size, false);
        assert_eq!([&a, &b].map(|l| crate::viewstore::look(l).group), [GroupKey::Kind, GroupKey::None]);
        assert!(crate::views::column_left(&mut app));
        assert_eq!(app.tab().group, GroupKey::Kind);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The same for a place that can be grouped as a folder can.
    #[test]
    fn groups_of_a_folder_do_not_come_back_to_the_shelf() {
        let (root, dirs, _) = made("col-shelf", &["a"], &[]);
        let mut app = page(&[], &[]);
        crate::shelf::add(&mut app, dirs, 1);
        app.go(Loc::Shelf);
        app.set_view(View::Columns);
        select(&mut app, "a");
        crate::views::sync_columns(&mut app);
        assert!(crate::views::column_right(&mut app, false));
        app.set_group(GroupKey::Kind);
        assert!(crate::views::column_left(&mut app));
        app.set_view(View::List);
        assert_eq!((app.tab().group, crate::viewstore::look(&Loc::Shelf).group), (GroupKey::None, GroupKey::None));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_columns_of_a_list_stay_with_its_place() {
        let set = |c: SortKey| vec![(SortKey::Name, 300.0), (c, 90.0)];
        let (root, a, mut app) = into_a("col-set", |app| {
            app.tab_mut().cols = set(SortKey::Location);
            crate::viewstore::record(app);
        });
        app.sort_by(SortKey::Size, false);
        assert_eq!((&app.tab().cols, crate::viewstore::look(&a).cols), (&vec![], vec![]));
        // The folder has its own now.
        app.tab_mut().cols = set(SortKey::Kind);
        crate::viewstore::record(&app);
        assert!(crate::views::column_left(&mut app));
        assert_eq!(app.tab().cols, set(SortKey::Location));
        assert!(crate::views::column_right(&mut app, true));
        assert_eq!(app.tab().cols, set(SortKey::Kind));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A picker remembers nothing for later: what was changed in a column is there on the way back.
    #[test]
    fn a_picker_gives_a_column_back_as_it_was_left() {
        let set = vec![(SortKey::Name, 300.0), (SortKey::Location, 90.0)];
        let (root, _, mut app) = into_a("col-pick", |app| {
            app.pick = Some(crate::pick::Picker::offline(Default::default()));
            app.tab_mut().cols = set.clone();
        });
        assert_eq!(app.tab().cols, vec![]);
        app.set_group(GroupKey::Kind);
        assert!(crate::views::column_left(&mut app));
        assert_eq!((app.tab().group, &app.tab().cols), (GroupKey::Given, &set));
        assert!(crate::views::column_right(&mut app, true));
        assert_eq!((app.tab().group, &app.tab().cols), (GroupKey::Kind, &vec![]));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
