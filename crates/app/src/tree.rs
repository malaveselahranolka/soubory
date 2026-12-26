//! The folder tree in the sidebar (Nastavení → Postranní panel, off by default): drives and
//! folders there open in place with a chevron, as in Explorer's navigation pane. The folders
//! inside become rows of the sidebar like any other, so clicks, drops, menus and readers treat
//! them the same; [`Twig`] says where in the tree a row is. What is open lives with the window.
use crate::app::{App, Focus, Hit, Loc};
use crate::fsys;
use crate::geom::Rect;
use crate::phosphor::Ico;
use crate::sidebar::Row;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// A row's place in the tree; the default for every row while the tree is off.
#[derive(Clone, Debug, Default)]
pub struct Twig {
    /// The place in the sidebar it grows from; None for the places themselves. The same folder
    /// can be there under two of them, each opened on its own.
    pub root: Option<Rc<Path>>,
    pub depth: usize,
    /// The chevron: open or closed. None on what has no folders inside.
    pub open: Option<bool>,
    /// A drive while „Tento počítač“ is closed: still one of the places, but not on show.
    pub folded: bool,
}

#[derive(Default)]
pub struct Tree {
    /// Folders opened, by the place they grow from.
    open: HashMap<PathBuf, HashSet<PathBuf>>,
    kids: HashMap<PathBuf, Kids>,
    asked: u64,
    /// For UI Automation: how many times the rows changed and a chevron was turned, and which one
    /// that was last.
    pub stamp: (u64, u64),
    turned: Option<(PathBuf, PathBuf, bool)>,
    /// „Tento počítač“ is closed, the drives under it are away.
    shut: bool,
    /// The folder the tree was last opened to by itself.
    at: Option<PathBuf>,
    way: Option<Way>,
    whole: Option<Whole>,
}

/// Opening the way to a folder: the place it starts from and what was listed for it so far.
struct Way {
    root: PathBuf,
    to: PathBuf,
    asked: HashSet<PathBuf>,
}

/// Opening everything in a folder, level by level: how many more may open, whether some did not,
/// and whose folders are awaited.
struct Whole {
    root: PathBuf,
    left: usize,
    cut: bool,
    asked: HashSet<PathBuf>,
}

/// So many folders at most open with one key: under a drive there may be a million.
const MANY: usize = 300;

/// What is known of the folders in one folder.
#[derive(Default)]
struct Kids {
    /// None until it could be read.
    dirs: Option<Vec<Kid>>,
    /// In place of the folders: why there are none, or that they are on their way.
    note: &'static str,
    /// The last request, the one whose answer is shown, and whether to ask once more after it.
    asked: u64,
    shown: u64,
    again: bool,
}

#[derive(PartialEq)]
struct Kid {
    label: String,
    path: PathBuf,
    ico: Ico,
}

const STEP: f32 = 12.0;
/// A name keeps at least this much of the row, however deep it is.
const NAME_MIN: f32 = 64.0;
const SILENT: &str = "Neodpovídá";

// ---- the rows -------------------------------------------------------------------------------------------

/// A folder's row by what it is: the place it grows from and its own path.
fn key(r: &Row) -> Option<(&Path, &Path)> {
    match r {
        Row::Item { loc: Loc::Folder(p), twig, .. } => Some((twig.root.as_deref().unwrap_or(p), p)),
        Row::Item { loc: Loc::Computer, .. } => Some((Path::new(""), Path::new(""))),
        _ => None,
    }
}

fn same(a: &Row, b: &Row) -> bool {
    match (a, b) {
        (Row::Tag(a), Row::Tag(b)) => a == b,
        (Row::Item { loc: x, .. }, Row::Item { loc: y, .. }) => x == y && key(a) == key(b),
        _ => false,
    }
}

/// Grown under a place, not a place of the sidebar itself.
pub fn grown(r: &Row) -> bool {
    matches!(r, Row::Note { .. }) || matches!(r, Row::Item { twig, .. } if twig.root.is_some())
}

pub fn folded(r: &Row) -> bool {
    matches!(r, Row::Item { twig, .. } if twig.folded)
}

/// What „Tento počítač“ holds: the drives and phones that follow it.
fn in_computer(r: &Row) -> bool {
    let Row::Item { loc, .. } = r else { return false };
    matches!(loc, Loc::Folder(p) if p.parent().is_none() && !p.to_string_lossy().starts_with(r"\\")) || crate::devices::found().iter().any(|f| f.loc == *loc)
}

/// `p` is `dir` or in it, however either is spelt.
fn within(p: &Path, dir: &Path) -> bool {
    let low = |p: &Path| PathBuf::from(crate::shell::plain(p).to_string_lossy().to_lowercase());
    low(p).starts_with(low(dir))
}

/// The last row of what grows under row `k`.
pub fn end(rows: &[Row], k: usize) -> usize {
    k + rows[(k + 1).min(rows.len())..].iter().take_while(|r| grown(r)).count()
}

impl Tree {
    fn is_open(&self, root: &Path, p: &Path) -> bool {
        self.open.get(root).is_some_and(|s| s.contains(p))
    }

    fn chevron(&self, root: &Path, p: &Path) -> Option<bool> {
        let leaf = self.kids.get(p).is_some_and(|k| k.dirs.as_ref().is_some_and(|d| d.is_empty()));
        (!leaf).then(|| self.is_open(root, p))
    }

    /// The sidebar's places with what is open under them.
    fn grow(&self, places: Vec<Row>) -> Vec<Row> {
        let mut out = Vec::with_capacity(places.len());
        let drives = places.iter().position(|r| matches!(r, Row::Item { loc: Loc::Computer, .. })).map_or(0..0, |k| k + 1..k + 1 + places[k + 1..].iter().take_while(|r| in_computer(r)).count());
        for (k, mut r) in places.into_iter().enumerate() {
            let mut depth = 0;
            if let Row::Item { twig, .. } = &mut r {
                if drives.contains(&k) {
                    (depth, twig.folded) = (1, self.shut);
                }
                twig.depth = depth;
                twig.open = (k + 1 == drives.start && !drives.is_empty()).then_some(!self.shut);
            }
            let Row::Item { loc: Loc::Folder(p), twig, .. } = &mut r else {
                out.push(r);
                continue;
            };
            let root: Rc<Path> = p.as_path().into();
            twig.open = self.chevron(&root, &root);
            let open = twig.open == Some(true) && !twig.folded;
            out.push(r);
            if open {
                self.branch(&mut out, &root, &root, depth + 1);
            }
        }
        out
    }

    fn branch(&self, out: &mut Vec<Row>, root: &Rc<Path>, dir: &Path, depth: usize) {
        let Some(k) = self.kids.get(dir) else { return };
        if !k.note.is_empty() {
            out.push(Row::Note { text: k.note, depth, dir: dir.to_path_buf() });
        }
        for kid in k.dirs.iter().flatten() {
            let open = self.chevron(root, &kid.path);
            out.push(Row::Item {
                label: kid.label.clone(),
                ico: kid.ico,
                loc: Loc::Folder(kid.path.clone()),
                eject: false,
                usage: None,
                twig: Twig { root: Some(root.clone()), depth, open, folded: false },
            });
            if open == Some(true) {
                self.branch(out, root, &kid.path, depth + 1);
            }
        }
    }
}

/// Puts the sidebar's `places` in force, with the tree on them. What the user sees and points at
/// stays: the place scrolled to, the row in focus and the one being pressed.
pub fn put(app: &mut App, places: Vec<Row>) {
    if !app.prefs.side_tree {
        app.side_rows = places;
        app.tree = Tree::default();
        return;
    }
    let s = app.lay.sidebar;
    let y = |app: &App, k| crate::paint::side_row_rect(app, k).y;
    let top = if app.side_scroll > 0.0 {
        // Dividers and dots are passed over.
        (0..10).find_map(|n| crate::paint::side_row_at(app, s.x + 1.0, s.y + 1.0 + 16.0 * n as f32)).map(|k| (k, y(app, k)))
    } else {
        None
    };
    let rows = app.tree.grow(places);
    let old = std::mem::replace(&mut app.side_rows, rows);
    app.tree.stamp.0 += 1;
    let find = |app: &App, k: usize| old.get(k).and_then(|r| app.side_rows.iter().position(|n| same(n, r)));
    if let Some((now, was)) = top.and_then(|(k, was)| Some((find(app, k)?, was))) {
        app.side_scroll += y(app, now) - was;
    }
    app.side_scroll = app.side_scroll.clamp(0.0, (crate::paint::sidebar_height(app) - s.h).max(0.0));
    if let Focus::Bar(Hit::SideRow(k)) = app.focus {
        // A row that went away leaves the focus to the nearest folder above it.
        let up = || {
            let (root, p) = key(old.get(k)?)?;
            let on_show = |p: &Path| app.side_rows.iter().position(|r| key(r) == Some((root, p)) && !folded(r));
            p.ancestors().skip(1).find_map(on_show).or_else(|| app.side_rows.iter().position(|r| matches!(r, Row::Item { loc: Loc::Computer, .. })).filter(|_| app.tree.shut))
        };
        app.focus = find(app, k).filter(|&k| !folded(&app.side_rows[k])).or_else(up).map_or(Focus::Content, |k| Focus::Bar(Hit::SideRow(k)));
    }
    if let Hit::SideRow(k) = app.pressed {
        app.pressed = find(app, k).map_or(Hit::None, Hit::SideRow);
    }
    if matches!(app.hover, Hit::SideRow(_)) {
        let (x, y) = app.bars.mouse;
        app.hover = app.hit(x, y);
    }
    app.invalidate();
}

/// The same places, after something in the tree changed.
fn regrow(app: &mut App) {
    let places = app.side_rows.iter().filter(|r| !grown(r)).cloned().collect();
    put(app, places);
}

// ---- reading folders ------------------------------------------------------------------------------------

/// The folders in `dir`, as the list would show them (on a worker).
fn read(dir: &Path, hidden: bool) -> std::io::Result<Vec<Kid>> {
    let mut v = fsys::list_guarded(dir, hidden, true)?;
    v.retain(|e| e.is_dir);
    fsys::sort(&mut v, fsys::SortKey::Name, true, true);
    let kid = |e: fsys::Entry| {
        let path = e.path_in(dir);
        Kid { ico: crate::fileicons::emblem(&path).unwrap_or(Ico::Folder), label: e.shown(true).to_string(), path }
    };
    Ok(v.into_iter().map(kid).collect())
}

fn why(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(5) => "Bez přístupu",
        Some(2 | 3) => "Už tu není",
        Some(15) => "Není připojeno",
        Some(21) => "Není připraveno",
        Some(1460) => SILENT,
        Some(crate::placebar::LOCKED) => "Zamčeno",
        _ => "Nelze zobrazit",
    }
}

/// Lists `dirs` again, off the UI thread and each drive on its own: one that hangs keeps only
/// its own folders waiting.
fn load(app: &mut App, dirs: Vec<PathBuf>) {
    app.tree.asked += 1;
    let (n, hidden) = (app.tree.asked, app.prefs.show_hidden);
    let mut drives: HashMap<Option<String>, Vec<PathBuf>> = HashMap::new();
    for d in dirs {
        app.tree.kids.entry(d.clone()).or_default().asked = n;
        drives.entry(crate::links::key(&d)).or_default().push(d);
    }
    for dirs in drives.into_values() {
        let work = move || dirs.into_iter().map(|d| (read(&d, hidden), d)).collect::<Vec<_>>();
        crate::bg::run(app, work, move |app, got| arrived(app, n, got));
    }
}

fn arrived(app: &mut App, n: u64, got: Vec<(std::io::Result<Vec<Kid>>, PathBuf)>) {
    if !app.prefs.side_tree {
        return;
    }
    let (mut changed, mut again) = (false, Vec::new());
    let dirs: Vec<PathBuf> = got.iter().map(|g| g.1.clone()).collect();
    for (r, dir) in got {
        let k = app.tree.kids.entry(dir.clone()).or_default();
        if n < k.shown {
            continue;
        }
        k.shown = n;
        if n >= k.asked && std::mem::take(&mut k.again) {
            again.push(dir);
        }
        let (dirs, note) = match r {
            Ok(v) => (Some(v), ""),
            // A drive that is only silent now has not lost its folders.
            Err(e) if why(&e) == SILENT && k.dirs.is_some() => continue,
            Err(e) => (None, why(&e)),
        };
        if k.dirs != dirs || k.note != note {
            (k.dirs, k.note, changed) = (dirs, note, true);
        }
    }
    if changed {
        regrow(app);
    }
    if !again.is_empty() {
        load(app, again);
    }
    deeper(app, dirs);
    step(app);
}

/// The open folders on show; also those that turned out to have none inside.
fn open_now(app: &App) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let open = app.side_rows.iter().filter(|r| !folded(r)).filter_map(key).filter(|(root, p)| app.tree.is_open(root, p));
    open.filter(|(_, p)| seen.insert(*p)).map(|(_, p)| p.to_path_buf()).collect()
}

/// Folders may have come and gone: `dirs` are listed again, those already being read after that.
fn recheck(app: &mut App, mut dirs: Vec<PathBuf>) {
    dirs.retain(|d| {
        let k = app.tree.kids.entry(d.clone()).or_default();
        k.again = k.asked > k.shown;
        !k.again && !fsys::hung(d) && !crate::removal::away(d)
    });
    if !dirs.is_empty() {
        load(app, dirs);
    }
}

/// The window comes to the front, or a file operation is over.
pub fn refresh(app: &mut App) {
    if app.prefs.side_tree {
        let dirs = open_now(app);
        recheck(app, dirs);
    }
}

/// Folders are somewhere else now (follow.rs): they stay open there, with what is open in them. A place of
/// the user's own that went itself is led there next (`prefs::follow`); under any other nothing changes, for
/// its row keeps the old path.
pub fn follow(app: &mut App, ways: &crate::follow::Ways) {
    if !app.prefs.side_tree {
        return;
    }
    let mut any = false;
    let mut to = |p: PathBuf| match ways.path(&p) {
        Some(n) => {
            any = true;
            n
        }
        None => p,
    };
    let favorites = &app.prefs.favorites;
    let stays = |root: &Path| ways.path(root).is_some() && !favorites.iter().any(|f| f == root);
    for (root, open) in std::mem::take(&mut app.tree.open) {
        let (root, open) = if stays(&root) { (root, open) } else { (to(root), open.into_iter().map(&mut to).collect()) };
        app.tree.open.insert(root, open);
    }
    app.tree.kids = std::mem::take(&mut app.tree.kids).into_iter().map(|(p, k)| (to(p), k)).collect();
    for (dir, k) in &mut app.tree.kids {
        let Some(dirs) = &mut k.dirs else { continue };
        dirs.retain_mut(|kid| {
            let Some(n) = ways.path(&kid.path) else { return true };
            any = true;
            if let Some(name) = n.file_name().filter(|_| n.file_name() != kid.path.file_name()) {
                kid.label = name.to_string_lossy().into_owned();
            }
            kid.path = n;
            crate::fsys::parent(&kid.path).as_ref() == Some(dir)
        });
    }
    if any {
        // The row in focus is found again by its new path.
        for r in &mut app.side_rows {
            let Row::Item { loc, twig, .. } = r else { continue };
            let Loc::Folder(p) = &*loc else { continue };
            if !stays(twig.root.as_deref().unwrap_or(p)) {
                twig.root = twig.root.take().map(|r| ways.path(&r).map_or(r, Into::into));
                ways.loc(loc);
            }
        }
        regrow(app);
        refresh(app);
    }
}

/// The folder on show changed on disk.
pub fn folder_changed(app: &mut App) {
    if app.prefs.side_tree
        && let Some(p) = app.tab().loc.folder().map(Path::to_path_buf)
        && open_now(app).contains(&p)
    {
        recheck(app, vec![p]);
    }
}

/// A drive that kept everyone waiting answered: what it could not say before is asked again.
pub fn answered(app: &mut App) {
    if app.prefs.side_tree {
        let mut dirs = open_now(app);
        dirs.retain(|d| app.tree.kids.get(d).is_some_and(|k| k.note == SILENT));
        recheck(app, dirs);
    }
}

// ---- opening more at once -------------------------------------------------------------------------------

/// With "Rozbalit k otevřené složce" on: another folder is open now. What the user closes afterwards
/// stays closed.
pub fn follow_open(app: &mut App) {
    // Before the window is there no answer would find it.
    if !app.prefs.side_tree || !app.prefs.side_follow || app.guest || !app.offscreen && app.hwnd.is_invalid() {
        return;
    }
    let at = app.tab().loc.folder().map(Path::to_path_buf);
    if app.tree.at != at {
        app.tree.at = at;
        expand(app);
    }
}

/// Ctrl+Shift+E: the tree, and the way to the open folder in it.
pub fn show_open(app: &mut App) {
    if !app.sidebar_on {
        app.toggle_sidebar();
    }
    let off = !app.prefs.side_tree;
    if off {
        crate::prefs::change(app, |p| p.side_tree = true);
    }
    match (expand(app), off) {
        (false, false) => app.note("Toto místo ve stromu složek není."),
        (false, true) => app.note("Toto místo ve stromu složek není. Strom je teď zapnutý, vypnete ho v Nastavení › Postranní panel."),
        (true, true) => app.note("Strom složek je zapnutý. Vypnete ho v Nastavení › Postranní panel."),
        _ => {}
    }
}

/// The folders above the open one open, from the nearest place. False when it is in none of them.
fn expand(app: &mut App) -> bool {
    app.tree.way = None;
    let Some(to) = app.tab().loc.folder().map(Path::to_path_buf) else { return false };
    let folder = |r: &Row| if let Row::Item { loc: Loc::Folder(p), .. } = r { Some(p.clone()) } else { None };
    let there = |p: &Path| within(p, &to) && within(&to, p);
    if let Some(k) = app.side_rows.iter().position(|r| !folded(r) && folder(r).is_some_and(|p| there(&p))) {
        crate::focus::reveal_side(app, k);
        return true;
    }
    let places = app.side_rows.iter().filter(|r| !grown(r));
    let Some((away, root)) = places.filter_map(|r| Some((folded(r), folder(r)?))).filter(|p| within(&to, &p.1)).min_by_key(|p| std::cmp::Reverse(p.1.components().count())) else { return false };
    app.tree.shut &= !away;
    app.tree.way = Some(Way { root, to, asked: HashSet::new() });
    step(app);
    if away {
        refresh(app);
    }
    true
}

/// One step on the way: opens as far as the folders are known and has the rest listed.
fn step(app: &mut App) {
    let Some(mut w) = app.tree.way.take() else { return };
    let (mut d, mut ask, mut waits) = (w.root.clone(), Vec::new(), false);
    while !within(&d, &w.to) {
        let opened = app.tree.open.entry(w.root.clone()).or_default().insert(d.clone());
        let kids = app.tree.kids.get(&d);
        let next = kids.and_then(|k| k.dirs.iter().flatten().find(|k| within(&w.to, &k.path))).map(|k| k.path.clone());
        waits = next.is_none() && kids.is_some_and(|k| k.asked > k.shown);
        if (opened || next.is_none()) && w.asked.insert(d.clone()) {
            ask.push(d.clone());
            waits |= next.is_none();
        }
        // A folder not shown there (a hidden one) ends it.
        let Some(next) = next else { break };
        d = next;
    }
    let root = w.root.clone();
    app.tree.way = waits.then_some(w);
    regrow(app);
    if !waits && let Some(k) = app.side_rows.iter().position(|r| key(r) == Some((&root, &d))) {
        crate::focus::reveal_side(app, k);
    }
    if !ask.is_empty() {
        load(app, ask);
        let n = app.tree.asked;
        late(app, d, n, &WAITS);
    }
}

/// `*` on the number pad: everything in row `k` opens, [`MANY`] folders at most.
fn open_all(app: &mut App, k: usize) {
    let Some((root, p)) = app.side_rows.get(k).and_then(key).map(|(r, p)| (r.to_path_buf(), p.to_path_buf())) else { return };
    if p.as_os_str().is_empty() {
        return fold(app, k, true);
    }
    app.tree.whole = Some(Whole { root, left: MANY, cut: false, asked: [p.clone()].into() });
    if matches!(&app.side_rows[k], Row::Item { twig, .. } if twig.open == Some(false)) { fold(app, k, true) } else { load(app, vec![p]) }
}

/// The folders in `dirs` are known: on with those of them that everything is to open in.
fn deeper(app: &mut App, dirs: Vec<PathBuf>) {
    let Some(mut w) = app.tree.whole.take() else { return };
    let mut next = Vec::new();
    for d in dirs.iter().filter(|d| w.asked.remove(*d)) {
        next.extend(app.tree.kids.get(d).and_then(|k| k.dirs.as_ref()).into_iter().flatten().map(|k| k.path.clone()));
    }
    w.cut |= next.len() > w.left;
    next.truncate(w.left);
    w.left -= next.len();
    w.asked.extend(next.iter().cloned());
    app.tree.open.entry(w.root.clone()).or_default().extend(next.iter().cloned());
    if w.asked.is_empty() {
        if w.cut {
            app.note(&format!("Otevřelo se prvních {MANY} složek, další otevřete šipkou."));
        }
        return;
    }
    app.tree.whole = Some(w);
    if !next.is_empty() {
        regrow(app);
        load(app, next);
    }
}

/// Opens or closes row `k`.
pub fn fold(app: &mut App, k: usize, open: bool) {
    let Some((root, p)) = app.side_rows.get(k).filter(|r| matches!(r, Row::Item { twig, .. } if twig.open == Some(!open))).and_then(key) else { return };
    let (root, p) = (root.to_path_buf(), p.to_path_buf());
    if !open {
        (app.tree.way, app.tree.whole) = (None, None);
    }
    if p.as_os_str().is_empty() {
        app.tree.shut = !open;
        app.tree.stamp.1 += 1;
        app.tree.turned = Some((root, p, open));
        regrow(app);
        if open {
            // What is open under the drives was not looked at while they were away.
            refresh(app);
        }
        return;
    }
    let set = app.tree.open.entry(root.clone()).or_default();
    if open { set.insert(p.clone()) } else { set.remove(&p) };
    app.tree.stamp.1 += 1;
    app.tree.turned = Some((root.clone(), p.clone(), open));
    if !open {
        return regrow(app);
    }
    // The user asks for it: however its drive failed the last time.
    fsys::retry(&p);
    if let Some(k) = app.tree.kids.get_mut(&p).filter(|k| k.dirs.is_none()) {
        k.note = "";
    }
    regrow(app);
    // With it come back the folders left open inside.
    let mut dirs = open_now(app);
    dirs.retain(|d| *d != p && d.starts_with(&p));
    dirs.insert(0, p.clone());
    load(app, dirs);
    let n = app.tree.asked;
    late(app, p, n, &WAITS);
}

/// Most answers come before the first would only flash by; the second when the list says so too.
const WAITS: [(u64, &str); 2] = [(400, "Načítání…"), (30_000, SILENT)];

/// While request `n` for the folders in `p` waits, says each of `notes` after its time (ms).
fn late(app: &mut App, p: PathBuf, n: u64, notes: &'static [(u64, &'static str)]) {
    let waits = move |k: &&mut Kids| k.asked == n && k.shown < n && k.dirs.is_none();
    let Some((&(ms, note), rest)) = notes.split_first().filter(|_| app.tree.kids.get_mut(&p).filter(waits).is_some()) else { return };
    crate::bg::run(app, move || std::thread::sleep(std::time::Duration::from_millis(ms)), move |app, ()| {
        if let Some(k) = app.tree.kids.get_mut(&p).filter(waits) {
            k.note = note;
            regrow(app);
            late(app, p, n, rest);
        }
    });
}

// ---- mouse, keyboard, drawing ---------------------------------------------------------------------------

/// How far the icon and the name of a row `w` wide are moved in.
pub fn indent(row: &Row, w: f32) -> f32 {
    let (Row::Item { twig: Twig { depth, .. }, .. } | Row::Note { depth, .. }) = row else { return 0.0 };
    (*depth as f32 * STEP).min((w - 44.0 - NAME_MIN).max(0.0))
}

/// The chevron of a row drawn at `r`: in the free space before the icon.
pub fn chevron_rect(row: &Row, r: Rect) -> Rect {
    Rect::new(r.x + indent(row, r.w) - 1.0, r.y, 9.0, r.h)
}

/// A press at `x` on the chevron of what is there turns it.
pub fn press(app: &mut App, h: Hit, x: f32) -> bool {
    let Hit::SideRow(k) = h else { return false };
    let Some(row @ Row::Item { twig: Twig { open: Some(open), depth, .. }, .. }) = app.side_rows.get(k) else { return false };
    let c = chevron_rect(row, crate::paint::side_row_rect(app, k));
    // The strip beside the row belongs to its chevron too.
    if x >= c.r() || *depth > 0 && x < c.x - 6.0 {
        return false;
    }
    let to = !*open;
    fold(app, k, to);
    true
}

/// Left and Right on row `h`: opens, closes, steps in and out; + − * on the number pad as in
/// Explorer: opens, closes, opens everything inside. True when it is a key of the tree.
pub fn keys(app: &mut App, h: Hit, vk: VIRTUAL_KEY) -> bool {
    let Hit::SideRow(k) = h else { return false };
    let Some(Row::Item { twig, .. }) = app.side_rows.get(k).filter(|_| app.prefs.side_tree) else { return false };
    let (open, depth) = (twig.open, twig.depth);
    match (vk, open) {
        (VK_MULTIPLY, Some(_)) => open_all(app, k),
        (VK_RIGHT | VK_ADD, Some(false)) => fold(app, k, true),
        (VK_LEFT | VK_SUBTRACT, Some(true)) => fold(app, k, false),
        (VK_RIGHT, Some(true)) => {
            if matches!(app.side_rows.get(k + 1), Some(Row::Item { twig, .. }) if twig.depth > depth) {
                crate::focus::to(app, Hit::SideRow(k + 1));
            }
        }
        (VK_LEFT, _) if depth > 0 => {
            if let Some(up) = app.side_rows[..k].iter().rposition(|r| matches!(r, Row::Item { twig, .. } if twig.depth < depth)) {
                crate::focus::to(app, Hit::SideRow(up));
            }
        }
        (VK_LEFT | VK_RIGHT | VK_ADD | VK_SUBTRACT | VK_MULTIPLY, _) => {}
        _ => return false,
    }
    app.kb = true;
    app.invalidate();
    true
}

/// A drag at the sidebar's upper or lower edge scrolls it: an open tree is longer than the window.
pub fn drag_scroll(app: &mut App, y: f32) {
    const EDGE: f32 = 24.0;
    let s = app.lay.sidebar;
    let d = (y - (s.b() - EDGE)).max(0.0) - (s.y + EDGE - y).max(0.0);
    if app.prefs.side_tree && d != 0.0 {
        crate::scroll::set(app, crate::scroll::Area::Side, app.side_scroll + d * 0.5);
        app.invalidate();
    }
}

/// The row opened or closed last, for the event that says so.
pub fn turned(app: &App) -> Option<(usize, bool)> {
    let (root, p, open) = app.tree.turned.as_ref()?;
    app.side_rows.iter().position(|r| key(r) == Some((root, p))).map(|k| (k, *open))
}

/// Steps of `--dev-keys` and `--render --tree`: `tree` writes the rows out, `fold:NAME` turns the
/// first row with that name, `drop:FILE>NAME` drops a file on it.
pub fn dev(app: &mut App, step: &str, log: &mut String) -> bool {
    if let Some(name) = step.strip_prefix("fold:") {
        let row = app.side_rows.iter().enumerate().find_map(|(k, r)| match r {
            Row::Item { label, twig: Twig { open: Some(open), .. }, .. } if label == name => Some((k, !open)),
            _ => None,
        });
        match row {
            Some((k, to)) => fold(app, k, to),
            None => *log += &format!("no chevron on {name}\n"),
        }
        return true;
    }
    if let Some((src, name)) = step.strip_prefix("drop:").and_then(|s| s.split_once('>')) {
        *log += &crate::droptarget::dev(app, &["--dev-drop", src, &format!("side:{name}"), "300", "drop"].map(String::from));
        return true;
    }
    if step != "tree" {
        return false;
    }
    *log += &format!("tree asked {} scroll {:.1} focus {:?} hover {:?} at {:?}\n", app.tree.asked, app.side_scroll, app.focus, app.hover, app.tab().loc);
    for (k, r) in app.side_rows.iter().enumerate() {
        let at = crate::paint::side_row_rect(app, k);
        match r {
            Row::Item { label, twig, .. } => {
                let sign = twig.open.map_or(' ', |o| if o { 'v' } else { '>' });
                *log += &format!("{k:3} y{:.0} {}{sign} {label}\n", at.y, "  ".repeat(twig.depth));
            }
            Row::Note { text, depth, .. } => *log += &format!("{k:3} y{:.0} {}({text})\n", at.y, "  ".repeat(*depth)),
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(label: &str, p: &str) -> Row {
        Row::Item { label: label.into(), ico: Ico::Folder, loc: Loc::Folder(p.into()), eject: false, usage: None, twig: Twig::default() }
    }

    fn put_kids(t: &mut Tree, dir: &str, names: &[&str]) {
        let kid = |n: &&str| Kid { label: n.to_string(), path: Path::new(dir).join(n), ico: Ico::Folder };
        t.kids.insert(dir.into(), Kids { dirs: Some(names.iter().map(kid).collect()), ..Default::default() });
    }

    fn open(t: &mut Tree, root: &str, p: &str) {
        t.open.entry(root.into()).or_default().insert(p.into());
    }

    /// "v Dům | > a" with two spaces a level.
    fn show(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Item { label, twig, .. } => format!("{}{}{label}", "  ".repeat(twig.depth), twig.open.map_or("", |o| if o { "v " } else { "> " })),
                Row::Note { text, depth, .. } => format!("{}({text})", "  ".repeat(*depth)),
                _ => "-".into(),
            })
            .collect()
    }

    #[test]
    fn open_folders_become_rows_under_their_place() {
        let mut t = Tree::default();
        let base = || vec![Row::Tag(0), folder("Dům", r"C:\dum"), Row::Divider, folder("Disk", r"C:\")];
        assert_eq!(show(&t.grow(base())), ["-", "> Dům", "-", "> Disk"]);
        put_kids(&mut t, r"C:\", &["dum", "x"]);
        put_kids(&mut t, r"C:\dum", &["a", "b"]);
        put_kids(&mut t, r"C:\dum\a", &[]);
        put_kids(&mut t, r"C:\dum\b", &["c"]);
        open(&mut t, r"C:\dum", r"C:\dum");
        open(&mut t, r"C:\dum", r"C:\dum\b");
        // The same folder under the drive is closed there; one with nothing inside has no chevron.
        open(&mut t, r"C:\", r"C:\");
        let rows = t.grow(base());
        assert_eq!(show(&rows), ["-", "v Dům", "  a", "  v b", "    > c", "-", "v Disk", "  > dum", "  > x"]);
        assert_eq!((end(&rows, 1), end(&rows, 6), end(&rows, 0)), (4, 8, 0));
        assert!(!same(&rows[1], &rows[7]), "one folder at two places is two rows");
        assert_eq!(rows.iter().filter(|r| grown(r)).count(), 5);
        // What is open inside a closed folder comes back with it.
        t.open.get_mut(Path::new(r"C:\dum")).unwrap().remove(Path::new(r"C:\dum"));
        assert_eq!(show(&t.grow(base()))[1..3], ["> Dům", "-"]);
        open(&mut t, r"C:\dum", r"C:\dum");
        assert_eq!(show(&t.grow(base())), show(&rows));
        // Why there is nothing to see is said there.
        t.kids.insert(r"C:\".into(), Kids { note: SILENT, ..Default::default() });
        assert_eq!(show(&t.grow(base()))[6..], ["v Disk", "  (Neodpovídá)"]);
    }

    /// An offscreen window (listings come at once) with `dir` among the favourites and the tree on.
    fn window(dir: &Path) -> App {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut app = App::new(Loc::Folder(dir.to_path_buf()));
        app.offscreen = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.prefs.favorites = vec![dir.to_path_buf()];
        app.prefs.side_tree = true;
        app.relayout();
        crate::sidebar::rebuild(&mut app);
        app
    }

    fn scratch(name: &str, dirs: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("fm-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        dirs.iter().for_each(|d| std::fs::create_dir_all(root.join(d)).unwrap());
        root
    }

    /// The rows under the favourite.
    fn under(app: &App) -> Vec<String> {
        let k = row(app, &app.prefs.favorites[0]);
        show(&app.side_rows[k + 1..=end(&app.side_rows, k)]).iter().map(|s| s[2..].to_string()).collect()
    }

    fn row(app: &App, p: &Path) -> usize {
        app.side_rows.iter().position(|r| key(r) == Some((&app.prefs.favorites[0], p))).unwrap()
    }

    #[test]
    fn keys_open_close_and_step_through_the_tree() {
        let d = scratch("keys", &[r"složka 10\in", "složka 2", r"b\c\d"]);
        std::fs::write(d.join("file.txt"), "x").unwrap();
        let mut app = window(&d);
        let fav = row(&app, &d);
        app.focus = Focus::Bar(Hit::SideRow(fav));
        let go = |app: &mut App, vk| {
            assert!(crate::focus::key(app, vk, false, false, false));
            let Focus::Bar(Hit::SideRow(k)) = app.focus else { panic!("{:?}", app.focus) };
            k - fav
        };
        assert_eq!(go(&mut app, VK_RIGHT), 0);
        // Folders only, in the order of the list, numbers by value.
        assert_eq!(under(&app), ["> b", "> složka 2", "> složka 10"]);
        assert_eq!(go(&mut app, VK_RIGHT), 1);
        assert_eq!(go(&mut app, VK_RIGHT), 1);
        assert_eq!(go(&mut app, VK_DOWN), 2);
        assert_eq!(under(&app), ["v b", "  > c", "> složka 2", "> složka 10"]);
        // Nothing inside: the chevron goes, and Right stays where it is.
        assert_eq!(go(&mut app, VK_DOWN), 3);
        go(&mut app, VK_RIGHT);
        assert_eq!(under(&app)[2], "složka 2");
        assert_eq!(go(&mut app, VK_RIGHT), 3);
        assert_eq!(go(&mut app, VK_LEFT), 0);
        // A place with nothing above it and nothing open.
        assert_eq!(go(&mut app, VK_LEFT), 0);
        assert!(under(&app).is_empty());
        assert_eq!(go(&mut app, VK_LEFT), 0);
        // Dots of tags are still walked sideways.
        let tag = app.side_rows.iter().position(|r| matches!(r, Row::Tag(0))).unwrap();
        app.focus = Focus::Bar(Hit::SideRow(tag));
        assert_eq!(go(&mut app, VK_RIGHT), tag + 1 - fav);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_click_on_the_chevron_turns_it_and_the_row_opens_the_folder() {
        let d = scratch("click", &[r"a\in", "b"]);
        let mut app = window(&d.join("b"));
        app.prefs.favorites = vec![d.clone()];
        crate::sidebar::rebuild(&mut app);
        let here = app.tab().loc.clone();
        let click = |app: &mut App, p: &Path, chevron: bool, ctrl: bool| {
            let k = row(app, p);
            let r = crate::paint::side_row_rect(app, k);
            let x = if chevron { chevron_rect(&app.side_rows[k], r).cx() } else { r.cx() };
            app.mouse_down(x, r.cy(), ctrl, false);
            app.mouse_up(x, r.cy(), ctrl, false);
        };
        click(&mut app, &d, true, false);
        assert_eq!((under(&app), &app.tab().loc), (vec!["> a".into(), "> b".to_string()], &here));
        click(&mut app, &d.join("a"), true, false);
        assert_eq!(under(&app), ["v a", "  > in", "> b"]);
        click(&mut app, &d.join("a"), false, false);
        assert_eq!(app.tab().loc, Loc::Folder(d.join("a")));
        assert_eq!(under(&app).len(), 3, "going somewhere opens nothing");
        click(&mut app, &d.join(r"a\in"), false, true);
        assert_eq!(app.tabs.len(), 2);
        assert!(app.tabs.iter().any(|t| t.loc == Loc::Folder(d.join(r"a\in"))));
        // Off again: the places as they were, and nothing kept.
        crate::prefs::change(&mut app, |p| p.side_tree = false);
        assert!(app.side_rows.iter().all(|r| !grown(r) && !matches!(r, Row::Item { twig, .. } if twig.open.is_some())));
        assert!(app.tree.kids.is_empty() && app.tree.open.is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The same for a place of the user's own: the row is called what the folder is called now, and stays
    /// open. A saved search looks there, too.
    #[test]
    fn a_favourite_goes_with_its_folder() {
        let d = scratch("favourite", &[r"zakázky\in\deep", "jiná"]);
        let mut app = window(&d.join("zakázky"));
        app.prefs.favorites.push(d.join("jiná"));
        app.prefs.saved = vec![("smlouva".into(), Some(d.join(r"zakázky\in"))), ("x".into(), None)];
        crate::sidebar::rebuild(&mut app);
        for p in [d.join("zakázky"), d.join(r"zakázky\in")] {
            let k = row(&app, &p);
            fold(&mut app, k, true);
        }
        app.focus = Focus::Bar(Hit::SideRow(row(&app, &d.join(r"zakázky\in"))));
        let was = app.prefs.clone();
        crate::shell::rename(&mut app, &d.join("zakázky"), "zakázky 2025", |_, _, _, r| assert_eq!(r, Ok(())));
        let now = d.join("zakázky 2025");
        assert_eq!(app.prefs.favorites, [now.clone(), d.join("jiná")]);
        assert_eq!(app.prefs.saved, [("smlouva".to_string(), Some(now.join("in"))), ("x".to_string(), None)]);
        assert_eq!(under(&app), ["v in", "  > deep"]);
        assert!(app.side_rows.iter().any(|r| matches!(r, Row::Item { label, .. } if label == "zakázky 2025")));
        assert_eq!(app.focus, Focus::Bar(Hit::SideRow(row(&app, &now.join("in")))));
        crate::undo::undo(&mut app);
        assert!(app.prefs == was);
        // Merged into the other one: there is one row for both.
        std::fs::write(d.join(r"zakázky\1"), "x").unwrap();
        crate::follow::done(Some(&mut app), &crate::shell::ops::Report::of(&[
            crate::shell::ops::Fact::Moved(d.join(r"zakázky\1"), d.join(r"jiná\1")),
            crate::shell::ops::Fact::DirGone(d.join("zakázky")),
        ]));
        assert_eq!(app.prefs.favorites, [d.join("jiná")]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A folder that fm renames stays open with all that is open in it, the row in focus too.
    #[test]
    fn a_renamed_folder_stays_open() {
        let d = scratch("renamed", &[r"m\in\deep", "z"]);
        let mut app = window(&d);
        for p in [d.clone(), d.join("m"), d.join(r"m\in")] {
            let k = row(&app, &p);
            fold(&mut app, k, true);
        }
        app.focus = Focus::Bar(Hit::SideRow(row(&app, &d.join(r"m\in"))));
        let rename = |app: &mut App, a: &str, b: &str| crate::shell::rename(app, &d.join(a), b, |_, _, _, r| assert_eq!(r, Ok(())));
        rename(&mut app, "m", "zz");
        assert_eq!(under(&app), ["> z", "v zz", "  v in", "    > deep"]);
        assert_eq!(app.focus, Focus::Bar(Hit::SideRow(row(&app, &d.join(r"zz\in")))));
        crate::undo::undo(&mut app);
        assert_eq!(under(&app), ["v m", "  v in", "    > deep", "> z"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn changes_on_disk_come_with_the_next_look_and_nothing_jumps() {
        let d = scratch("fresh", &["a", r"m\in", "z"]);
        let mut app = window(&d);
        let fav = row(&app, &d);
        fold(&mut app, fav, true);
        let m = row(&app, &d.join("m"));
        fold(&mut app, m, true);
        app.h = 300.0;
        app.relayout();
        let z = row(&app, &d.join("z"));
        app.focus = Focus::Bar(Hit::SideRow(z));
        app.pressed = Hit::SideRow(z);
        app.side_scroll = crate::layout::SIDE_ROW * z as f32 + 8.0;
        let y = crate::paint::side_row_rect(&app, z).y;
        std::fs::create_dir(d.join("b")).unwrap();
        std::fs::remove_dir(d.join("a")).unwrap();
        std::fs::create_dir(d.join("c")).unwrap();
        std::fs::create_dir(d.join(r"m\new")).unwrap();
        refresh(&mut app);
        assert_eq!(under(&app), ["> b", "> c", "v m", "  > in", "  > new", "> z"]);
        let z2 = row(&app, &d.join("z"));
        assert_eq!((app.focus, app.pressed), (Focus::Bar(Hit::SideRow(z2)), Hit::SideRow(z2)));
        assert!((crate::paint::side_row_rect(&app, z2).y - y).abs() < 0.01, "the rows in view stay in place");
        // The row in focus goes with its folder; the nearest one above has the focus then.
        app.focus = Focus::Bar(Hit::SideRow(row(&app, &d.join(r"m\new"))));
        std::fs::remove_dir_all(d.join("m")).unwrap();
        refresh(&mut app);
        assert_eq!((under(&app), app.focus), (vec!["> b".into(), "> c".into(), "> z".to_string()], Focus::Bar(Hit::SideRow(row(&app, &d)))));
        // The folder itself is gone.
        std::fs::remove_dir_all(&d).unwrap();
        refresh(&mut app);
        assert_eq!(under(&app), ["(Už tu není)"]);
    }

    #[test]
    fn an_older_answer_never_replaces_a_newer_one() {
        let d = scratch("late", &["a"]);
        let mut app = window(&d);
        let fav = row(&app, &d);
        fold(&mut app, fav, true);
        let n = app.tree.asked;
        let kids = |names: &[&str]| Ok(names.iter().map(|n| Kid { label: n.to_string(), path: d.join(n), ico: Ico::Folder }).collect());
        let silent = || Err(std::io::Error::from_raw_os_error(1460));
        arrived(&mut app, n - 1, vec![(kids(&["old"]), d.clone())]);
        assert_eq!(under(&app), ["> a"]);
        // A drive that only does not answer keeps what it said before.
        arrived(&mut app, n + 1, vec![(silent(), d.clone())]);
        assert_eq!(under(&app), ["> a"]);
        arrived(&mut app, n + 2, vec![(kids(&["new"]), d.clone())]);
        assert_eq!(under(&app), ["> new"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A folder of the tree is not one of the sidebar's places, whatever its path.
    #[test]
    fn favourites_are_told_from_folders_in_the_tree() {
        let d = scratch("fav", &["a", "b"]);
        let mut app = window(&d);
        let fav = row(&app, &d);
        fold(&mut app, fav, true);
        crate::prefs::change(&mut app, |p| p.favorites.push(d.join("a")));
        assert_eq!(under(&app), ["> a", "> b"]);
        let last = crate::sidebar::pin_edge(&app, 2);
        assert!((last.y + 1.0 - crate::paint::side_row_rect(&app, row(&app, &d) + 3).b()).abs() < 0.01);
        crate::prefs::change(&mut app, |p| {
            p.favorites.pop();
        });
        // Under the last favourite is under everything open in it.
        let last = crate::sidebar::pin_edge(&app, 1);
        assert!((last.y + 1.0 - crate::paint::side_row_rect(&app, row(&app, &d.join("b"))).b()).abs() < 0.01);
        crate::sidebar::pin(&mut app, 1, &[d.join("b")]);
        assert_eq!(app.prefs.favorites, [d.clone(), d.join("b")]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_name_cut_short_is_whole_in_the_tooltip() {
        let long = "Fotografie z dronu a ze země";
        let d = scratch("tip", &[&format!(r"a\{long}")]);
        let mut app = window(&d);
        for p in [d.clone(), d.join("a")] {
            let k = row(&app, &p);
            fold(&mut app, k, true);
        }
        let tip = |p: &Path| crate::tooltip::text(&app, Hit::SideRow(row(&app, p)), true);
        assert_eq!((tip(&d.join("a").join(long)), tip(&d.join("a"))), (Some(long.into()), None));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A drive that keeps its answer to itself: first on its way, then silent; an answer ends it.
    #[test]
    fn a_long_wait_is_said() {
        let d = scratch("wait", &[]);
        let mut app = window(&d);
        let fav = row(&app, &d);
        fold(&mut app, fav, true);
        let n = app.tree.asked + 1;
        app.tree.kids.insert(d.clone(), Kids { asked: n, ..Default::default() });
        late(&mut app, d.clone(), n, &[(1, "Načítání…")]);
        assert_eq!(under(&app), ["(Načítání…)"]);
        late(&mut app, d.clone(), n - 1, &[(1, "stará")]);
        late(&mut app, d.clone(), n, &[(1, "Načítání…"), (1, SILENT)]);
        assert_eq!(under(&app), ["(Neodpovídá)"]);
        arrived(&mut app, n, vec![(Ok(Vec::new()), d.clone())]);
        late(&mut app, d.clone(), n, &[(1, SILENT)]);
        assert!(under(&app).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn this_computer_opens_and_closes_over_its_drives() {
        let pc = || Row::Item { label: "Tento počítač".into(), ico: Ico::DesktopTower, loc: Loc::Computer, eject: false, usage: None, twig: Twig::default() };
        let base = || vec![folder("Dům", r"C:\dum"), pc(), folder("Disk", r"C:\"), folder("Data", r"Q:\"), folder("Linux", r"\\wsl.localhost\"), Row::Divider];
        let mut t = Tree::default();
        put_kids(&mut t, r"Q:\", &["a"]);
        open(&mut t, r"Q:\", r"Q:\");
        assert_eq!(show(&t.grow(base())), ["> Dům", "v Tento počítač", "  > Disk", "  v Data", "    > a", "> Linux", "-"]);
        t.shut = true;
        let rows = t.grow(base());
        assert_eq!(show(&rows[1..2]), ["> Tento počítač"]);
        assert_eq!(rows.iter().map(folded).collect::<Vec<_>>(), [false, false, true, true, false, false]);

        let d = scratch("pc", &[]);
        let mut app = window(&d);
        put(&mut app, base());
        app.focus = Focus::Bar(Hit::SideRow(3));
        assert!(keys(&mut app, Hit::SideRow(1), VK_SUBTRACT));
        assert_eq!(app.focus, Focus::Bar(Hit::SideRow(1)), "a drive that went leaves the keyboard to its parent");
        assert_eq!(turned(&app), Some((1, false)));
        assert!(!crate::focus::reaches(&app, Hit::SideRow(2)) && crate::focus::reaches(&app, Hit::SideRow(4)));
        let (pc, next) = (crate::paint::side_row_rect(&app, 1), crate::paint::side_row_rect(&app, 4));
        assert_eq!((pc.b(), crate::paint::side_row_at(&app, next.cx(), next.cy())), (next.y, Some(4)));
        // Its rows are still the window's places: „Domů“ and the palette name them.
        assert!(app.side_rows.iter().any(|r| matches!(r, Row::Item { label, .. } if label == "Data") && !grown(r)));
        assert!(keys(&mut app, Hit::SideRow(1), VK_ADD));
        assert!(!app.side_rows.iter().any(folded));

        // What was open under a drive is looked at again (this drive is gone meanwhile), also when
        // the way to the open folder opens it.
        for by_key in [true, false] {
            put_kids(&mut app.tree, r"Q:\", &["a"]);
            open(&mut app.tree, r"Q:\", r"Q:\");
            fold(&mut app, 1, false);
            app.tab_mut().loc = Loc::Folder(r"Q:\a".into());
            if by_key { fold(&mut app, 1, true) } else { assert!(expand(&mut app)) }
            assert_eq!(show(&app.side_rows[1..5])[2..], ["  v Data", "    (Není připojeno)"]);
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A folder with a dot at its end has its path written the other way.
    #[test]
    fn a_folder_is_within_another_however_either_is_written() {
        for (p, dir, is) in [(r"\\?\C:\x\D.", r"C:\", true), (r"\\?\C:\x\D.", r"c:\X", true), (r"\\?\C:\x\D.", r"C:\x\D", false), (r"\\?\UNC\nas\s\D.", r"\\nas\s", true)] {
            assert_eq!(within(Path::new(p), Path::new(dir)), is, "{p} {dir}");
        }
    }

    #[test]
    fn the_way_to_the_open_folder_opens() {
        let d = scratch("way", &[r"a\b\c", r"a\x", "z"]);
        let mut app = window(&d);
        app.tab_mut().loc = Loc::Folder(d.join("A").join("b"));
        crate::win::set_title(&mut app);
        assert!(under(&app).is_empty(), "only when switched on");
        crate::prefs::change(&mut app, |p| p.side_follow = true);
        assert_eq!(under(&app), ["v a", "  > b", "  > x", "> z"]);
        // Closed by the user it stays so, until another folder is open or the user asks.
        let k = row(&app, &d.join("a"));
        fold(&mut app, k, false);
        crate::win::set_title(&mut app);
        assert_eq!(under(&app), ["> a", "> z"]);
        app.key(VK_E, true, true, false);
        assert_eq!(under(&app), ["v a", "  > b", "  > x", "> z"]);
        // A folder made since the tree was read, and one that is hidden there.
        std::fs::create_dir_all(d.join(r"a\b\new\in")).unwrap();
        app.tab_mut().loc = Loc::Folder(d.join(r"a\b\new\in"));
        crate::win::set_title(&mut app);
        assert_eq!(under(&app)[..6], ["v a", "  v b", "    > c", "    v new", "      > in", "  > x"]);
        app.tab_mut().loc = Loc::Folder(d.join(r"z\gone\deep"));
        crate::win::set_title(&mut app);
        assert!(app.tree.way.is_none() && !under(&app).iter().any(|r| r.contains("gone")));
        // No place holds it.
        app.tab_mut().loc = Loc::Folder(r"\\?\nikde\x".into());
        assert!(!expand(&mut app));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn show_open_switches_the_tree_on() {
        let d = scratch("on", &["a"]);
        let mut app = window(&d);
        crate::prefs::change(&mut app, |p| p.side_tree = false);
        (app.tab_mut().loc, app.side_pref) = (Loc::Folder(d.join("a")), false);
        app.relayout();
        show_open(&mut app);
        assert!(app.sidebar_on && app.prefs.side_tree && !app.prefs.side_follow);
        assert_eq!(under(&app), ["> a"]);
        // Also where the place is not in it.
        crate::prefs::change(&mut app, |p| p.side_tree = false);
        app.tab_mut().loc = Loc::Home;
        show_open(&mut app);
        let note = app.status_note.take().unwrap().text;
        assert!(app.prefs.side_tree && note.contains("není") && note.contains("Nastavení"), "{note}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_number_pad_opens_closes_and_opens_everything() {
        let many: Vec<String> = (0..MANY + 5).map(|i| format!(r"b\{i:03}")).collect();
        let d = scratch("num", &many.iter().map(String::as_str).chain([r"a\b\c"]).collect::<Vec<_>>());
        let mut app = window(&d);
        let fav = Hit::SideRow(row(&app, &d));
        assert!(keys(&mut app, fav, VK_ADD));
        assert_eq!(under(&app), ["> a", "> b"]);
        assert!(keys(&mut app, fav, VK_SUBTRACT) && keys(&mut app, fav, VK_SUBTRACT));
        assert!(under(&app).is_empty());
        let a = |app: &App| Hit::SideRow(row(app, &d.join("a")));
        keys(&mut app, fav, VK_ADD);
        let h = a(&app);
        assert!(keys(&mut app, h, VK_MULTIPLY));
        assert_eq!(under(&app), ["v a", "  v b", "    c", "> b"]);
        assert!(app.tree.whole.is_none() && app.status_note.is_none());
        // Too many: it says so and stops.
        let h = Hit::SideRow(row(&app, &d.join("b")));
        keys(&mut app, h, VK_MULTIPLY);
        assert!(app.tree.whole.is_none() && app.status_note.is_some());
        assert_eq!(app.tree.open[&d].len(), MANY + 5);
        // Not the start of a name for the list.
        app.focus = Focus::Bar(fav);
        let sel = app.tab().sel.indices();
        app.char_typed('+');
        assert_eq!(app.tab().sel.indices(), sel);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn deep_names_keep_some_room() {
        let row = |depth| Row::Note { text: "", depth, dir: PathBuf::new() };
        assert_eq!((indent(&row(0), 192.0), indent(&row(2), 192.0)), (0.0, 24.0));
        assert_eq!(indent(&row(40), 192.0), 192.0 - 44.0 - NAME_MIN);
        assert_eq!(indent(&row(3), 80.0), 0.0);
    }
}
