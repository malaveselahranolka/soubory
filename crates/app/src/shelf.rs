//! The shelf („Polička“): paths the user puts aside anywhere and copies or moves later, one list for
//! all windows. It never holds copies of files, and taking something off never touches the file.
//! The UI thread keeps the list. It follows what fm moves and renames, and each item remembers what every
//! operation did to it, so that Ctrl+Z and Ctrl+Y do just that with it (`Item::follow`).
//!
//! `%LOCALAPPDATA%\fm\shelf.txt` has one path on a line, one that is no valid text by its units. It is read once, when the process starts.
//! A second process (a window run as administrator) has a list of its own, and whoever writes last
//! wins; only the list can suffer by that, never a file. The process of a picker, pictures, tests
//! and `--dev-*` runs have no file at all (`--dev-shelf FILE` gives a run one).
use crate::app::{App, Focus, Hit, Loc};
use crate::panes;
use crate::shell::items_text;
use crate::shell::ops::{Fact, Report, key, same};
use crate::tags::{at, binned, doubtful_bin, real_bin};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering::SeqCst},
    time::Duration,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Com::IDataObject,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

/// Something for the shelf from another thread (hub): lparam = the boxed `News`.
pub const WM_APP_SHELF: u32 = WM_APP + 70;

pub enum News {
    /// Windows took these out of the bin (from, to).
    Restored(Vec<(PathBuf, PathBuf)>),
    /// Another program moved these away, dragged from the shelf.
    Gone(Vec<PathBuf>),
    NotSaved,
}

/// Where an item is and whether it is on the shelf. A folder whose items were merged into another one is
/// nowhere.
#[derive(Clone, Debug)]
struct Place {
    on: bool,
    at: Option<PathBuf>,
}

/// What an operation did to an item.
#[derive(Clone, Debug)]
struct Did {
    /// The number of its step of undo.
    op: u64,
    was: Place,
    /// It only brought another file to where the item is, whose own one was replaced or had been gone.
    other: bool,
}

/// A thing that was put on the shelf. One that has left it with an operation is kept: it may come back.
#[derive(Clone, Debug)]
struct Item {
    now: Place,
    /// Where it was when it left.
    home: PathBuf,
    /// What was done to it, the last at the end, and what of that undo has taken back.
    done: Vec<Did>,
    undone: Vec<Did>,
}

#[derive(Default, Debug)]
struct Shelf {
    /// In the order of adding.
    items: Vec<Item>,
    /// Their paths, each once: one item may have come to where another one is.
    rows: Vec<PathBuf>,
    /// The operation that ends now moves these off the shelf.
    leaving: HashSet<String>,
}

/// One way of an operation. What is new comes from nowhere, what is gone goes nowhere.
struct Way<'a> {
    from: Option<&'a Path>,
    to: Option<&'a Path>,
    /// With what is in it. (A folder that is made or taken away by itself is empty.)
    whole: bool,
}

/// The ways of an operation in their order, found by where they start and end.
struct Ways<'a> {
    list: Vec<Way<'a>>,
    ends: HashMap<String, Vec<usize>>,
}

impl<'a> Ways<'a> {
    fn of(facts: &'a [Fact], restored: &'a [(PathBuf, PathBuf)], gone: &'a [PathBuf]) -> Ways<'a> {
        let way = |from: Option<&'a PathBuf>, to: Option<&'a PathBuf>, whole| Way { from: from.map(|p| &**p), to: to.map(|p| &**p), whole };
        let facts = facts.iter().filter_map(|f| match f {
            Fact::Moved(a, b) | Fact::Recycled(a, b) => Some(way(Some(a), Some(b), true)),
            Fact::Created(p) => Some(way(None, Some(p), true)),
            Fact::NewDir(p) => Some(way(None, Some(p), false)),
            Fact::DirGone(p) => Some(way(Some(p), None, false)),
            // It stays the same file where it is.
            Fact::Turned { .. } => None,
        });
        let list: Vec<Way> = facts.chain(restored.iter().map(|(a, b)| way(Some(a), Some(b), true))).chain(gone.iter().map(|p| way(Some(p), None, true))).collect();
        let mut ends: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, w) in list.iter().enumerate() {
            w.from.into_iter().chain(w.to).for_each(|p| ends.entry(key(p)).or_default().push(i));
        }
        Ways { list, ends }
    }

    /// The first one from number `i` on that takes `p` along or brings something there.
    fn next(&self, p: &Path, i: usize) -> Option<usize> {
        p.ancestors().enumerate().filter_map(|(up, d)| self.ends.get(&key(d))?.iter().copied().find(|&j| j >= i && (up == 0 || self.list[j].whole))).min()
    }
}

/// The way from the folder `d` (or the item itself) to `p`.
fn below<'a>(p: &'a Path, d: &Path) -> Option<&'a Path> {
    let d = key(d);
    p.strip_prefix(p.ancestors().find(|a| key(a) == d)?).ok()
}

fn keys<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> HashSet<String> {
    paths.into_iter().map(|p| key(p)).collect()
}

fn same_folder(a: &Path, b: &Path) -> bool {
    a.parent().map(key) == b.parent().map(key)
}

/// How long the UI thread waits for a disk. (The machine that runs the tests may be busy for minutes.)
const ANSWER: Duration = Duration::from_millis(if cfg!(test) { 60_000 } else { 300 });

/// Which bins are Windows' own. A copy of one, in the backup of an old disk, is a folder like any
/// other. Each is asked for once; where the disk does not answer it is what its name says.
#[derive(Default)]
struct Bins(HashMap<String, bool>);

impl Bins {
    fn have(&mut self, p: &Path) -> bool {
        let Some(bin) = doubtful_bin(p) else { return binned(p) };
        *self.0.entry(key(&bin)).or_insert_with(|| crate::fsys::hung(&bin) || crate::bg::within(ANSWER, move || real_bin(&bin)).unwrap_or(true))
    }
}

impl Item {
    fn new(p: &Path) -> Item {
        Item { now: Place { on: true, at: Some(p.into()) }, home: p.into(), done: Vec::new(), undone: Vec::new() }
    }

    fn is_at(&self, paths: &HashSet<String>) -> bool {
        self.now.at.as_ref().is_some_and(|p| paths.contains(&key(p)))
    }

    /// What the operation did to it that is taken back now, or done again. What came after it belongs to
    /// operations that nobody takes back any more. `other`: only if that is another file that came.
    fn known(&mut self, op: u64, back: Option<bool>, other: bool) -> Option<Did> {
        let list = if back? { &mut self.done } else { &mut self.undone };
        let n = list.iter().rposition(|d| d.op == op).filter(|&n| list[n].other || !other)?;
        list.drain(n..).next()
    }

    /// Puts down what happens to it now.
    fn put_down(&mut self, op: u64, back: Option<bool>, now: Place, other: bool) {
        if let (true, false, Some(p)) = (self.now.on, now.on, &self.now.at) {
            self.home = p.clone();
        }
        let was = std::mem::replace(&mut self.now, now);
        let list = if back == Some(true) { &mut self.undone } else { &mut self.done };
        if list.len() == crate::undo::DEPTH {
            list.remove(0);
        }
        list.push(Did { op, was, other });
    }

    /// Goes along with operation number `op`, its undo (`back`: true) or its redo (false). An undo and a
    /// redo do with an item just what the operation did to it, and the undo that takes away another file
    /// leaves the item where it is, as not there. Else it goes where the file at its place is moved: into
    /// the bin, and with a move from the shelf (`leaves`), it leaves, and out of the bin it comes back when
    /// it returns to its folder. False: it is gone for good.
    fn follow(&mut self, op: u64, back: Option<bool>, ways: &Ways, leaves: bool, bins: &mut Bins) -> bool {
        let mut i = 0;
        while let Some(here) = self.now.at.clone() {
            let Some(j) = ways.next(&here, i) else { return true };
            i = j + 1;
            let w = &ways.list[j];
            let Some((from, tail)) = w.from.and_then(|d| Some((d, below(&here, d)?))) else {
                self.known(op, back, true);
                self.put_down(op, back, self.now.clone(), true);
                continue;
            };
            let did = self.known(op, back, false);
            if did.as_ref().is_some_and(|d| d.other) {
                self.put_down(op, back, self.now.clone(), true);
                continue;
            }
            let on = match (&did, w.to) {
                (_, None) if w.whole => return false,
                (Some(d), _) => d.was.on,
                // A folder that was merged goes with a move from the shelf. By another command its row stays, as
                // not there; but one that undo takes away because fm had made it leaves.
                (None, None) if self.now.on && (leaves || back == Some(true)) => false,
                (None, None) => continue,
                (None, Some(to)) if self.now.on => !leaves && !bins.have(to),
                // It may have got another name, the old one being taken. (Of what moved, not of the item
                // somewhere inside.)
                (None, Some(to)) => bins.have(from) && self.home.ancestors().nth(tail.components().count()).is_some_and(|home| same_folder(to, home)),
            };
            self.put_down(op, back, Place { on, at: w.to.map(|to| at(to, tail)) }, false);
        }
        // It is nowhere, and what had done that is taken back. (No fact says so when somebody has made its
        // folder again meanwhile.)
        if !ways.list.is_empty() && let Some(d) = self.known(op, back, false) {
            self.put_down(op, back, d.was, false);
        }
        true
    }
}

impl Shelf {
    /// Adds what is not there yet; how many. One added again has nothing to do any more with what was
    /// done to it before: it is the file that is there now.
    fn put(&mut self, paths: &[PathBuf]) -> usize {
        let (new, mut has, before) = (keys(paths), HashSet::new(), self.rows.len());
        self.items.retain_mut(|i| {
            let Some(k) = i.now.at.as_ref().map(|p| key(p)).filter(|k| new.contains(k)) else { return true };
            (i.done, i.undone) = Default::default();
            i.now.on && has.insert(k)
        });
        self.items.extend(paths.iter().filter(|p| has.insert(key(p))).map(|p| Item::new(p)));
        self.settle();
        self.rows.len() - before
    }

    fn take(&mut self, paths: &[PathBuf]) {
        let off = keys(paths);
        self.items.retain(|i| !i.now.on || !i.is_at(&off));
        self.settle();
    }

    /// What operation number `op` did, or its undo (`back`: true) or redo (false). `restored`: what Windows
    /// took out of the bin (from, to), `gone`: what was deleted for good, which no facts say.
    fn follow(&mut self, op: u64, back: Option<bool>, facts: &[Fact], restored: &[(PathBuf, PathBuf)], gone: &[PathBuf]) {
        let (ways, leaving, mut bins) = (Ways::of(facts, restored, gone), std::mem::take(&mut self.leaving), Bins::default());
        self.items.retain_mut(|i| i.follow(op, back, &ways, i.now.on && i.is_at(&leaving), &mut bins));
        self.settle();
    }

    fn settle(&mut self) {
        let mut has = HashSet::new();
        self.rows = self.items.iter().filter(|i| i.now.on).filter_map(|i| i.now.at.clone()).filter(|p| has.insert(key(p))).collect();
    }
}

// ---- the file ------------------------------------------------------------------------------------

/// Where the list is kept, and what waits to be written: the newest text, and whether a thread is at it.
struct Disk {
    file: PathBuf,
    todo: Arc<Mutex<(Option<String>, bool)>>,
}

thread_local! {
    static SHELF: RefCell<Shelf> = RefCell::new(Shelf::default());
    static DISK: RefCell<Option<Disk>> = const { RefCell::new(None) };
    static RUNNING: Arc<()> = Arc::default();
    static DRAG: Cell<Drag> = const { Cell::new(Drag::No) };
    /// What went wrong with the file at the start, for the first window.
    static SAY: RefCell<Option<&'static str>> = const { RefCell::new(None) };
}

/// Before a name that is no valid text, its UTF-16 units in hexadecimal digits.
const UNITS: &str = "utf16:";

fn units(hex: &[u8]) -> Option<PathBuf> {
    let unit = |c: &[u8]| u16::from_str_radix(std::str::from_utf8(c).ok().filter(|c| c.len() == 4)?, 16).ok().filter(|u| *u != 0);
    Some(OsString::from_wide(&hex.chunks(4).map(unit).collect::<Option<Vec<_>>>()?).into())
}

/// The paths in the file, and whether something in it was no path.
fn parse(bytes: &[u8]) -> (Vec<PathBuf>, bool) {
    let mut bad = false;
    let lines = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes).split(|b| *b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).filter(|l| !l.is_empty());
    let paths = lines.filter_map(|l| {
        let p = match l.strip_prefix(UNITS.as_bytes()) {
            Some(hex) => units(hex),
            None => std::str::from_utf8(l).ok().filter(|s| !s.contains('\0')).map(PathBuf::from),
        };
        let p = p.filter(|p| p.is_absolute());
        bad |= p.is_none();
        p
    });
    (paths.collect(), bad)
}

fn text(rows: &[PathBuf]) -> String {
    let line = |p: &Path| match p.to_str() {
        Some(p) => format!("{p}\n"),
        None => format!("{UNITS}{}\n", p.as_os_str().encode_wide().map(|u| format!("{u:04x}")).collect::<String>()),
    };
    rows.iter().map(|p| line(p)).collect()
}

fn write(file: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, file)
}

/// The process begins, before its first window: the list from the last time. Not in a picker's.
pub fn start() {
    let args: Vec<String> = std::env::args().collect();
    let given = args.iter().position(|a| a == "--dev-shelf").and_then(|i| args.get(i + 1)).map(PathBuf::from);
    if let Some(file) = given.or_else(|| (!crate::win::dev_run()).then(|| crate::prefs::data_dir().join("shelf.txt"))) {
        open(file);
    }
}

/// The first window is there: it says what went wrong with the list, if anything.
pub fn opened(app: &mut App) {
    if app.pick.is_none() && let Some(text) = SAY.take() {
        app.fail(text);
    }
}

fn open(file: PathBuf) {
    let mut tries = 0;
    let read = loop {
        match std::fs::read(&file) {
            // A virus scan or a sync has it for a moment.
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && tries < 3 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            r => break r,
        }
    };
    let bak = file.with_extension("bak");
    let (paths, say) = match read {
        Ok(b) => {
            let (paths, bad) = parse(&b);
            // What could not be read stays in the copy.
            let kept = bad && std::fs::copy(&file, &bak).is_ok();
            (paths, bad.then_some(if kept { "Seznam položek na poličce byl poškozený. Je na ní to, co z něj šlo přečíst; původní soubor je uložený jako shelf.bak." } else { "Seznam položek na poličce byl poškozený. Je na ní to, co z něj šlo přečíst." }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
        Err(e) => {
            crate::prefs::log(&format!("shelf not read: {e}"));
            if std::fs::rename(&file, &bak).is_err() {
                // Nothing is written over a list nobody could read.
                SAY.set(Some("Seznam položek na poličce nelze přečíst. Co na ni teď dáte, zůstane jen do ukončení aplikace."));
                return;
            }
            (Vec::new(), Some("Seznam položek na poličce nebylo možné přečíst, polička začíná prázdná. Původní soubor je uložený jako shelf.bak."))
        }
    };
    SAY.set(say);
    SHELF.with_borrow_mut(|s| s.put(&paths));
    DISK.set(Some(Disk { file, todo: Default::default() }));
}

/// Writes the list as it is now, on a thread of its own; of several changes at once the last one.
fn save() {
    DISK.with_borrow(|d| {
        let Some(d) = d else { return };
        let mut todo = d.todo.lock().unwrap_or_else(|e| e.into_inner());
        todo.0 = Some(SHELF.with_borrow(|s| text(&s.rows)));
        if std::mem::replace(&mut todo.1, true) {
            return;
        }
        // The process stays until it is written.
        let (guard, file, todo) = (crate::win::OpGuard::new(), d.file.clone(), d.todo.clone());
        std::thread::spawn(move || {
            let _guard = guard;
            loop {
                let mut t = todo.lock().unwrap_or_else(|e| e.into_inner());
                let Some(text) = t.0.take() else {
                    t.1 = false;
                    return;
                };
                drop(t);
                if let Err(e) = write(&file, &text) {
                    crate::prefs::log(&format!("shelf not saved: {e}"));
                    news(News::NotSaved);
                }
            }
        });
    });
}

/// To the UI thread.
pub fn news(n: News) {
    let hub = HWND(crate::win::HUB_ANY.load(SeqCst) as *mut _);
    if hub.is_invalid() {
        // Tests have no message loop, and their work runs on their own thread.
        return arrived(n);
    }
    let b = Box::into_raw(Box::new(n));
    unsafe {
        if PostMessageW(Some(hub), WM_APP_SHELF, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
    }
}

/// WM_APP_SHELF in the hub.
pub fn arrived(n: News) {
    match n {
        News::Restored(pairs) => change(None, |s| s.follow(0, None, &[], &pairs, &[])),
        News::Gone(paths) => change(None, |s| s.take(&paths)),
        News::NotSaved => {
            let said = std::cell::Cell::new(false);
            crate::win::for_each_app(|a| {
                if a.pick.is_none() && !said.replace(true) {
                    a.fail("Seznam položek na poličce se nepodařilo uložit. Zůstanou na ní jen do ukončení aplikace.");
                }
            });
        }
    }
}

// ---- what the windows use ------------------------------------------------------------------------

/// Said where there is nothing on the shelf.
const EMPTY: &str = "Polička je prázdná. Soubory sem přidáte příkazem Odložit na poličku (Ctrl+Shift+O).";

pub fn count() -> usize {
    SHELF.with_borrow(|s| s.rows.len())
}

pub fn paths() -> Vec<PathBuf> {
    SHELF.with_borrow(|s| s.rows.clone())
}

/// Changes the list, and every window with it. `app`: the one whose code is running, None from the
/// hub.
fn change<R>(app: Option<&mut App>, f: impl FnOnce(&mut Shelf) -> R) -> R {
    let before = paths();
    let r = SHELF.with_borrow_mut(f);
    if paths() != before {
        save();
        let me = app.as_ref().map_or(HWND::default(), |a| a.hwnd);
        if let Some(a) = app {
            changed(a);
        }
        crate::win::for_each_other_app(me, changed);
    }
    r
}

/// Where „Polička“ is open it lists again: hidden tabs when they are shown, a window in the middle
/// of a press, a drag or a rename after it (App::flush_deferred).
fn changed(app: &mut App) {
    lay_out(app);
    let shown: Vec<usize> = panes::shown(app).collect();
    for (k, t) in app.tabs.iter_mut().enumerate() {
        t.stale |= t.loc == Loc::Shelf && !shown.contains(&k);
        t.cols_left.iter_mut().filter(|p| p.place == Some(Loc::Shelf)).for_each(|p| p.due = true);
    }
    panes::each_shown(app, |a| {
        if a.tab().loc != Loc::Shelf {
        } else if a.busy() {
            a.tab_mut().stale = true;
        } else {
            a.reload(None);
        }
    });
    app.invalidate();
}

/// The bar comes with the first item and goes with the last one: the lists get shorter or longer,
/// and what the keyboard was on in them stays in sight. A busy window does it afterwards
/// (App::flush_deferred).
pub fn lay_out(app: &mut App) {
    if app.lay.shelf.is_some() == crate::shelfbar::wanted(app) || app.busy() {
        return;
    }
    let mut seen = Vec::new();
    panes::each_shown(app, |a| {
        let f = a.tab().sel.focus.filter(|&f| f < a.tab().entries.len());
        seen.push(f.filter(|&f| a.item_rect(f).intersects(&a.lay.body)));
    });
    app.relayout();
    if app.lay.shelf.is_none() && matches!(app.focus, Focus::Bar(Hit::Shelf(_))) {
        app.focus = Focus::Content;
    }
    let mut seen = seen.into_iter();
    panes::each_shown(app, |a| {
        if let Some(f) = seen.next().flatten() {
            a.reveal(f);
        }
    });
    app.invalidate();
}

/// What the shelf takes: a file or a folder at a path. No drive, nothing in the Bin, in an archive
/// or on a phone. This is asked while files are dragged, so where only the disk knows [`add`] asks it.
fn fits(p: &Path) -> bool {
    p.is_absolute() && p.parent().is_some() && (!binned(p) || doubtful_bin(p).is_some())
}

/// Whether any of these can be put on the shelf.
pub fn takes(paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| fits(p))
}

/// Whether „Odložit na poličku“ does something with what is selected.
pub fn takes_selection(app: &App) -> bool {
    app.pick.is_none() && takes(&app.tab().selected_paths())
}

/// „Odložit na poličku“.
pub fn add_selection(app: &mut App) {
    let (n, paths) = (app.tab().sel.count(), app.tab().selected_paths());
    if app.pick.is_none() && n > 0 && !crate::search::declines_part(app) {
        add(app, paths, n);
    }
}

/// Puts these on the shelf and says how it went; `asked`: how many things that was to be.
pub fn add(app: &mut App, mut paths: Vec<PathBuf>, asked: usize) {
    paths.retain(|p| fits(p));
    // What fm moves is told by its real name, never by a short one (`SLOKA-~1`).
    if paths.iter().any(|p| p.to_string_lossy().contains('~')) {
        let given = paths.clone();
        let real = crate::bg::within(crate::shell::DRAG_WAIT, move || given.iter().map(|p| crate::shell::long_form(p)).collect());
        paths = real.unwrap_or(paths);
    }
    let mut bins = Bins::default();
    paths.retain(|p| !bins.have(p));
    let (n, not) = (paths.len(), asked - paths.len());
    if n == 0 {
        return app.fail("Na poličku lze dát jen soubory a složky na disku.");
    }
    let new = change(Some(app), |s| s.put(&paths));
    app.note(&match (new, not) {
        (_, 1..) => format!("{} {}, {not} na poličku dát nelze.", many(n, ["Odložena", "Odloženy", "Odloženo"]), items_text(n)),
        (0, _) => many(n, ["Na poličce už je.", "Na poličce už jsou.", "Na poličce už jsou."]).into(),
        _ => format!("Na poličce {} {}.", many(count(), ["je", "jsou", "je"]), items_text(count())),
    });
}

/// The word for one, for two to four, and for more.
fn many(n: usize, words: [&'static str; 3]) -> &'static str {
    words[match n {
        1 => 0,
        2..=4 => 1,
        _ => 2,
    }]
}

/// „Odebrat z poličky“: the selected rows of „Polička“. The files stay where they are.
pub fn remove_selection(app: &mut App) {
    let paths = app.tab().selected_paths();
    app.pass_note();
    change(Some(app), |s| s.take(&paths));
}

/// „Přesunout do koše“ in „Polička“, the one command there that deletes files. They leave the shelf
/// when they are in the Bin.
pub fn recycle_selection(app: &mut App) {
    let paths = app.tab().selected_paths();
    if !paths.is_empty() && (!app.prefs.ask_delete || crate::shell::sure(app, &paths)) {
        crate::shell::discard(app.hwnd, paths, false, crate::shell::nothing_after());
    }
}

pub fn show(app: &mut App) {
    app.go(Loc::Shelf);
}

pub const PUT: &str = "Odložit na poličku";
pub const NO_FOLDER: &str = "Nejdřív otevřete složku, kam se to má dát.";

/// Whether a copy or a move from the shelf is under way: each has one of these until its `after` is
/// gone, whether that ran or not.
pub fn running() -> bool {
    RUNNING.with(|r| Arc::strong_count(r) > 1)
}

/// „Kopírovat sem“ and „Přesunout sem“: everything on the shelf goes to the folder of the pane in
/// use.
pub fn put_here(app: &mut App, moving: bool) {
    let paths = paths();
    if app.pick.is_some() {
        return;
    }
    if paths.is_empty() {
        return app.note(EMPTY);
    }
    let Some(dir) = crate::shelfbar::here(app) else { return app.fail(NO_FOLDER) };
    if running() {
        return app.fail("Položky z poličky se ještě kopírují nebo přesouvají.");
    }
    if crate::fsys::hung(&dir) {
        return app.fail(crate::shell::HUNG);
    }
    if moving && paths.iter().all(|p| p.parent().is_some_and(|d| same(d, &dir))) {
        return app.note("Položky z poličky už v této složce jsou.");
    }
    transfer(app.hwnd, paths, dir, moving);
    app.invalidate();
    crate::win::for_each_other_app(app.hwnd, |a| a.invalidate());
}

/// Copies or moves these things of the shelf's.
fn transfer(owner: HWND, paths: Vec<PathBuf>, dir: PathBuf, moving: bool) {
    let (ended, select) = (at_work(paths.clone(), moving), crate::shell::select_made(dir.clone(), std::time::Instant::now()));
    crate::shell::transfer(owner, paths, dir, moving, Box::new(move |mut app, r| {
        ended(app.as_deref_mut(), r);
        select(app, r);
    }));
}

/// An operation on these things of the shelf's begins. Its end goes into what is returned: what was
/// moved leaves the shelf (`follow` comes right after it).
pub(crate) fn at_work(paths: Vec<PathBuf>, moving: bool) -> impl FnOnce(Option<&mut App>, &Report) + Send + use<> {
    let run = RUNNING.with(Arc::clone);
    move |app, _| {
        drop(run);
        if moving {
            SHELF.with_borrow_mut(|s| s.leaving = keys(&paths));
        }
        // The buttons are there again.
        let me = app.as_ref().map_or(HWND::default(), |a| a.hwnd);
        crate::win::for_each_other_app(me, |a| a.invalidate());
        if let Some(a) = app {
            a.invalidate();
        }
    }
}

// ---- dragging ------------------------------------------------------------------------------------

/// A drag of things from the shelf, by its bar or from „Polička“.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    No,
    Under,
    /// Dropped, and an operation of fm's own does it: its report says what was moved.
    Ours,
}

/// `from`: whether the drag that begins is one of the shelf's things.
pub fn drag_begins(from: bool) {
    DRAG.set(if from { Drag::Under } else { Drag::No });
}

pub fn dragging() -> bool {
    DRAG.get() != Drag::No
}

/// An operation of fm's own begins with what was dropped.
pub fn dropped_here() {
    if dragging() {
        DRAG.set(Drag::Ours);
    }
}

/// What a drop of `files` into a folder has to do for the shelf at its end, if they come from it.
pub fn dropped(files: &[PathBuf], moving: bool) -> Option<impl FnOnce(Option<&mut App>, &Report) + Send + use<>> {
    dragging().then(|| at_work(files.to_vec(), moving))
}

/// The drag is over. `moved`: whoever took the files said that they were moved. Nobody but the disk
/// knows which of them, and when: Explorer may be at it for a while yet.
pub fn drag_ends(d: &IDataObject, moved: bool) {
    if DRAG.replace(Drag::No) == Drag::Under && moved {
        let mut left = crate::droptarget::hdrop_paths(d);
        std::thread::spawn(move || {
            for wait in [0, 1, 2, 5, 15, 60] {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                let (gone, there) = left.into_iter().partition(|p| moved_off(p));
                left = there;
                news(News::Gone(gone));
                if left.is_empty() {
                    return;
                }
            }
        });
    }
}

/// Not there any more, while the drive its folder is on is, also one a link leads to: an unplugged one
/// takes nothing off the shelf. Where the item itself led, if it was a link, does not matter.
fn moved_off(p: &Path) -> bool {
    let lost = |p: &Path| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let Some(dir) = p.parent() else { return false };
    !crate::fsys::hung(dir) && lost(p) && p.ancestors().last().is_some_and(|root| root.exists()) && crate::links::place(dir).is_none_or(|k| Path::new(&k).exists())
}

/// „Vyprázdnit poličku“.
pub fn empty(app: &mut App) {
    if count() < 2 || crate::win::confirm(app, "Vyprázdnit poličku? Soubory zůstanou, kde jsou.") {
        app.pass_note();
        change(Some(app), |s| *s = Shelf::default());
    }
}

/// An operation ended: number `op`, or its undo (`back`: true) or redo (false).
pub fn follow(app: Option<&mut App>, op: u64, back: Option<bool>, done: &Report) {
    let (facts, nuked) = without_exchanged(done);
    change(app, |s| s.follow(op, back, &facts, &[], &nuked));
}

/// What `done` binned and deleted, but for the files whose place another version of them has now
/// (comparing two folders, and the undo of that): the row is that one's.
fn without_exchanged(done: &Report) -> (Vec<Fact>, Vec<PathBuf>) {
    let came = done.facts.iter().filter_map(|f| match f {
        Fact::Created(p) => Some(p),
        Fact::Moved(a, p) if binned(a) => Some(p),
        _ => None,
    });
    let came = keys(came.chain(&done.made));
    let stays = |p: &PathBuf| !came.contains(&key(p));
    let facts = done.facts.iter().filter(|f| !matches!(f, Fact::Recycled(p, _) if !stays(p))).cloned().collect();
    (facts, done.nuked.iter().filter(|p| stays(p)).cloned().collect())
}

#[cfg(test)]
#[path = "shelf_model.rs"]
mod model;

#[cfg(test)]
mod tests {
    use super::*;

    fn v(p: &[&str]) -> Vec<PathBuf> {
        p.iter().map(PathBuf::from).collect()
    }
    /// A shelf that numbers the operations as undo does.
    #[derive(Default)]
    struct Steps {
        s: Shelf,
        last: u64,
        undo: Vec<u64>,
        redo: Vec<u64>,
    }
    impl std::ops::Deref for Steps {
        type Target = Shelf;
        fn deref(&self) -> &Shelf {
            &self.s
        }
    }
    impl std::ops::DerefMut for Steps {
        fn deref_mut(&mut self) -> &mut Shelf {
            &mut self.s
        }
    }
    impl Steps {
        fn follow(&mut self, facts: &[Fact], restored: &[(PathBuf, PathBuf)], back: Option<bool>) {
            let op = match back {
                None if facts.is_empty() => 0,
                None => {
                    self.redo.clear();
                    self.last += 1;
                    self.last
                }
                Some(true) => self.undo.pop().unwrap(),
                Some(false) => self.redo.pop().unwrap(),
            };
            if op != 0 {
                if back == Some(true) { &mut self.redo } else { &mut self.undo }.push(op);
            }
            self.s.follow(op, back, facts, restored, &[]);
        }
        /// A move from the shelf of all these.
        fn sent(&mut self, facts: &[Fact], paths: &[PathBuf]) {
            self.s.leaving = keys(paths);
            self.follow(facts, &[], NEW);
        }
    }
    fn shelf(p: &[&str]) -> Steps {
        let mut s = Steps::default();
        s.put(&v(p));
        s
    }
    fn on(s: &Shelf) -> Vec<&str> {
        s.rows.iter().map(|p| p.to_str().unwrap()).collect()
    }
    fn moved(a: &str, b: &str) -> Fact {
        Fact::Moved(a.into(), b.into())
    }
    const NEW: Option<bool> = None;
    const UNDO: Option<bool> = Some(true);
    const REDO: Option<bool> = Some(false);

    #[test]
    fn keeps_the_order_and_has_everything_once() {
        let mut s = shelf(&[r"C:\x\b.txt", r"C:\x\a.txt"]);
        assert_eq!(s.put(&v(&[r"c:\X\B.TXT", r"C:\x\Složka", r"C:\x\složka\"])), 1);
        assert_eq!(on(&s), [r"C:\x\b.txt", r"C:\x\a.txt", r"C:\x\Složka"]);
        s.take(&v(&[r"C:\X\b.txt", r"C:\x"]));
        assert_eq!(on(&s), [r"C:\x\a.txt", r"C:\x\Složka"]);
    }

    /// After a drag into another program. A drive that is not there tells nothing about its files.
    #[test]
    fn only_a_file_gone_from_a_drive_that_is_there_was_moved() {
        let dir = std::env::temp_dir();
        assert!(moved_off(&dir.join("fm-neni").join("a.txt")) && !moved_off(&dir));
        let free = (b'A'..=b'Z').map(|c| PathBuf::from(format!(r"{}:\", c as char))).find(|r| !r.exists()).unwrap();
        assert!(!moved_off(&free.join("a.txt")));
        // Nor does one behind a link that is.
        let (_d, link) = crate::links::tests::elsewhere("shelf");
        assert!(!moved_off(&link.join("a.txt")));
        // The link itself was on a drive that is there.
        std::fs::remove_dir(&link).unwrap();
        assert!(moved_off(&link));
    }

    /// Nor does it matter to a link itself that what it leads to does not answer.
    #[test]
    fn a_link_to_a_silent_drive_can_be_moved() {
        let d = crate::links::tests::Dir::new("shelf-silent");
        let (link, far) = (d.0.join("odkaz"), crate::fsys::free_drive(8));
        crate::links::tests::junction(&link, &far.to_string_lossy());
        assert!(crate::links::leaves(&link));
        std::fs::remove_dir(&link).unwrap();
        crate::fsys::hangs(&far, true);
        let off = [&link, &link.join("a.txt")].map(|p| moved_off(p));
        crate::fsys::hangs(&far, false);
        assert_eq!(off, [true, false]);
    }

    #[test]
    fn follows_renames_swaps_and_what_is_below_a_moved_folder() {
        let mut s = shelf(&[r"C:\a", r"C:\ab", r"C:\a\sub\n.txt", r"C:\x\1", r"C:\x\2"]);
        let swap = [moved(r"C:\x\1", r"C:\x\t"), moved(r"C:\X\2", r"C:\x\1"), moved(r"C:\x\t", r"C:\x\2")];
        s.follow(&swap, &[], NEW);
        s.follow(&[moved(r"C:\A", r"D:\b")], &[], NEW);
        assert_eq!(on(&s), [r"D:\b", r"C:\ab", r"D:\b\sub\n.txt", r"C:\x\2", r"C:\x\1"]);
        // Onto another one of the shelf, which it replaced.
        s.follow(&[moved(r"C:\x\2", r"C:\x\1")], &[], NEW);
        assert_eq!(on(&s), [r"D:\b", r"C:\ab", r"D:\b\sub\n.txt", r"C:\x\1"]);
        s.s.follow(9, NEW, &[], &[], &v(&[r"D:\b"]));
        assert_eq!(on(&s), [r"C:\ab", r"C:\x\1"]);
    }

    /// Items that make room for each other are not covered by what comes to their old places.
    #[test]
    fn a_swap_covers_nobody() {
        let mut s = shelf(&[r"C:\x\0", r"C:\x\2", r"C:\y\a.txt"]);
        let does = |s: &mut Steps, facts: &[Fact], back| s.follow(facts, &[], back);
        does(&mut s, &[moved(r"C:\x\0", r"C:\x\1")], NEW);
        does(&mut s, &[moved(r"C:\x\1", r"C:\x\t"), moved(r"C:\x\2", r"C:\x\1"), moved(r"C:\x\t", r"C:\x\2")], NEW);
        does(&mut s, &[moved(r"C:\y\a.txt", r"C:\y\A.TXT")], NEW);
        assert!(!s.items.iter().any(|i| i.done.iter().any(|d| d.other)), "{:?}", s.items);
        assert_eq!(on(&s), [r"C:\x\2", r"C:\x\1", r"C:\y\A.TXT"]);
        does(&mut s, &[moved(r"C:\y\A.TXT", r"C:\y\a.txt")], UNDO);
        does(&mut s, &[moved(r"C:\x\2", r"C:\x\t"), moved(r"C:\x\1", r"C:\x\2"), moved(r"C:\x\t", r"C:\x\1")], UNDO);
        does(&mut s, &[moved(r"C:\x\1", r"C:\x\0")], UNDO);
        assert_eq!(on(&s), [r"C:\x\0", r"C:\x\2", r"C:\y\a.txt"]);
    }

    #[test]
    fn a_move_from_the_shelf_its_undo_and_its_redo() {
        let mut s = shelf(&[r"C:\a\1.txt", r"C:\a\2.txt", r"C:\a\S", r"C:\a\S\in.txt", r"C:\a\3.txt"]);
        let all = v(&[r"C:\a\1.txt", r"C:\a\2.txt", r"C:\a\S", r"C:\a\S\in.txt", r"C:\a\3.txt"]);
        // 2.txt was skipped; what lies in the folder went with it.
        let there = [moved(r"C:\a\1.txt", r"C:\t\1.txt"), moved(r"C:\a\S", r"C:\t\S"), moved(r"C:\a\3.txt", r"C:\t\3 (2).txt")];
        s.sent(&there, &all);
        assert_eq!(on(&s), [r"C:\a\2.txt"]);
        let back = [moved(r"C:\t\3 (2).txt", r"C:\a\3.txt"), moved(r"C:\t\S", r"C:\a\S"), moved(r"C:\t\1.txt", r"C:\a\1.txt")];
        let whole: Vec<&str> = all.iter().map(|p| p.to_str().unwrap()).collect();
        for _ in 0..2 {
            s.follow(&back, &[], UNDO);
            assert_eq!(on(&s), whole);
            s.follow(&there, &[], REDO);
            assert_eq!(on(&s), [r"C:\a\2.txt"]);
        }
        // Its old name was taken meanwhile.
        s.follow(&[moved(r"C:\t\1.txt", r"C:\a\1 (2).txt")], &[], UNDO);
        assert_eq!(on(&s), [r"C:\a\1 (2).txt", r"C:\a\2.txt"]);
        s.follow(&[moved(r"C:\a\1 (2).txt", r"C:\t\1.txt")], &[], REDO);
        assert_eq!(on(&s), [r"C:\a\2.txt"]);
    }

    /// The items of a folder that is in the target already go into it one by one.
    #[test]
    fn a_folder_that_was_merged_comes_back_whole() {
        let mut s = shelf(&[r"C:\a\S", r"C:\a\S\in.txt", r"C:\a\Z"]);
        let there = [moved(r"C:\a\S\in.txt", r"C:\t\S\in.txt"), Fact::DirGone(r"C:\a\S".into())];
        let all = v(&[r"C:\a\S", r"C:\a\S\in.txt", r"C:\a\Z"]);
        s.sent(&there, &all);
        assert_eq!(on(&s), [r"C:\a\Z"]);
        for _ in 0..2 {
            s.follow(&[Fact::NewDir(r"C:\a\S".into()), moved(r"C:\t\S\in.txt", r"C:\a\S\in.txt")], &[], UNDO);
            assert_eq!(on(&s), [r"C:\a\S", r"C:\a\S\in.txt", r"C:\a\Z"]);
            s.follow(&there, &[], REDO);
            assert_eq!(on(&s), [r"C:\a\Z"]);
        }
        // Merged by another command it is not moved: the row stays, and says that nothing is there.
        s.follow(&[moved(r"C:\a\Z\n", r"C:\t\Z\n"), Fact::DirGone(r"C:\a\Z".into())], &[], NEW);
        assert_eq!(on(&s), [r"C:\a\Z"]);
    }

    #[test]
    fn into_the_bin_and_out_again() {
        let mut s = shelf(&[r"C:\a\1.txt", r"C:\a\S\in.txt", r"C:\a\2.txt"]);
        let bin = |n: &str| PathBuf::from(format!(r"C:\$Recycle.Bin\S-1\$R{n}"));
        s.follow(&[Fact::Recycled(r"C:\a\1.txt".into(), bin("x1.txt")), Fact::Recycled(r"C:\a\S".into(), bin("xS"))], &[], NEW);
        assert_eq!(on(&s), [r"C:\a\2.txt"]);
        for (was, x) in [("x", "y"), ("y", "z")] {
            s.follow(&[Fact::Moved(bin(&format!("{was}S")), r"C:\a\S".into()), Fact::Moved(bin(&format!("{was}1.txt")), r"C:\a\1 (2).txt".into())], &[], UNDO);
            assert_eq!(on(&s), [r"C:\a\1 (2).txt", r"C:\a\S\in.txt", r"C:\a\2.txt"]);
            s.follow(&[Fact::Recycled(r"C:\a\1 (2).txt".into(), bin(&format!("{x}1.txt"))), Fact::Recycled(r"C:\a\S".into(), bin(&format!("{x}S")))], &[], REDO);
            assert_eq!(on(&s), [r"C:\a\2.txt"]);
        }
        // „Obnovit“ in the Bin, and one that somebody takes elsewhere from there.
        s.follow(&[], &[(bin("zS"), r"C:\a\S".into())], NEW);
        assert_eq!(on(&s), [r"C:\a\S\in.txt", r"C:\a\2.txt"]);
        s.follow(&[Fact::Moved(bin("z1.txt"), r"D:\1.txt".into())], &[], NEW);
        assert_eq!(on(&s), [r"C:\a\S\in.txt", r"C:\a\2.txt"]);
    }

    #[test]
    fn only_its_own_undo_and_redo_move_an_item_on_or_off() {
        let (a, b) = (r"C:\a\1.txt", r"C:\t\1.txt");
        let went = |s: &mut Steps| s.sent(&[moved(a, b)], &v(&[a]));
        // Added again where it lay before: the old mark is over, the redo is an ordinary move.
        let mut s = shelf(&[a]);
        went(&mut s);
        s.follow(&[moved(b, a)], &[], UNDO);
        assert_eq!((s.put(&v(&[a])), on(&s)), (0, vec![a]));
        s.follow(&[moved(a, b)], &[], REDO);
        assert_eq!(on(&s), [b]);
        // Added where it lies now: undo and redo take it with them, there is only one of it.
        let mut s = shelf(&[a]);
        went(&mut s);
        s.put(&v(&[b]));
        s.follow(&[moved(b, a)], &[], UNDO);
        assert_eq!(on(&s), [a]);
        s.follow(&[moved(a, b)], &[], REDO);
        assert_eq!(on(&s), [b]);
        // Renamed after it came back: that is a new operation, and the item goes along.
        let mut s = shelf(&[a]);
        went(&mut s);
        s.follow(&[moved(b, a)], &[], UNDO);
        s.follow(&[moved(a, r"C:\t\x.txt")], &[], NEW);
        assert_eq!(on(&s), [r"C:\t\x.txt"]);
        s.follow(&[moved(r"C:\t\x.txt", a)], &[], UNDO);
        s.follow(&[moved(a, r"C:\t\x.txt")], &[], REDO);
        assert_eq!(on(&s), [r"C:\t\x.txt"]);
        // Another file at the old path is nobody's undo.
        let mut s = shelf(&[a]);
        went(&mut s);
        s.follow(&[moved(r"C:\q\1.txt", a)], &[], NEW);
        assert!(on(&s).is_empty());
        // Renamed there, and all of it taken back step by step.
        s.follow(&[moved(b, r"C:\t\9.txt")], &[], NEW);
        s.follow(&[moved(r"C:\t\9.txt", b)], &[], UNDO);
        assert!(on(&s).is_empty());
        s.follow(&[moved(a, r"C:\q\1.txt")], &[], UNDO);
        s.follow(&[moved(b, a)], &[], UNDO);
        assert_eq!(on(&s), [a]);
        // Taken off by hand before the redo: the next undo does not bring it.
        s.take(&v(&[a]));
        s.follow(&[moved(a, b)], &[], REDO);
        s.follow(&[moved(b, a)], &[], UNDO);
        assert!(on(&s).is_empty());
    }

    /// Moved back by hand, and then all of it taken back step by step.
    #[test]
    fn what_went_home_by_itself_still_belongs_to_its_undo() {
        let (a, b) = (r"C:\a\1.txt", r"C:\t\1.txt");
        let mut s = shelf(&[a]);
        s.sent(&[moved(a, b)], &v(&[a]));
        s.follow(&[moved(b, a)], &[], NEW);
        assert!(on(&s).is_empty());
        s.follow(&[moved(a, b)], &[], UNDO);
        s.follow(&[moved(b, a)], &[], UNDO);
        assert_eq!(on(&s), [a]);
        // A folder made at its place meanwhile is no way back.
        let mut s = shelf(&[a]);
        s.sent(&[moved(a, b)], &v(&[a]));
        s.follow(&[moved(b, a)], &[], NEW);
        s.follow(&[Fact::NewDir(a.into())], &[], NEW);
        assert!(on(&s).is_empty());
    }

    /// Two names that differ only in what is no valid text, and their folder.
    #[test]
    fn a_name_that_is_no_valid_text_is_written_down_whole() {
        let odd = |half: u16| PathBuf::from(std::ffi::OsString::from_wide(&r"C:\Žlutá\🙂 a".encode_utf16().chain([half, 0x2E, 0x74]).collect::<Vec<_>>()));
        let mut s = Shelf::default();
        let all = [odd(0xD83D), r"C:\x\b.txt".into(), odd(0xDC00), odd(0xD83D).join("in.txt")];
        assert_eq!(s.put(&all), 4);
        assert_eq!(parse(text(&s.rows).as_bytes()), (all.to_vec(), false));
        // An older fm calls such a line damaged and keeps the rest.
        assert_eq!(parse(b"utf16:0043zz\nutf16:\nutf16:0041\nC:\\b\n"), (v(&[r"C:\b"]), true));
    }

    #[test]
    fn a_damaged_file_gives_what_it_can() {
        let good = "C:\\x\\Ž.txt\r\n\n\\\\nas\\data\\f\n";
        assert_eq!(parse(good.as_bytes()), (v(&[r"C:\x\Ž.txt", r"\\nas\data\f"]), false));
        assert_eq!(parse(&[b"\xEF\xBB\xBFC:\\a\n".as_slice(), b"\xFF\xFE\n", b"x.txt\n", b"C:\\b"].concat()), (v(&[r"C:\a", r"C:\b"]), true));
        assert_eq!(parse(b""), (Vec::new(), false));
    }

    fn settled() {
        let todo = DISK.with_borrow(|d| d.as_ref().unwrap().todo.clone());
        while todo.lock().unwrap().1 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_file_is_written_whole_and_one_that_cannot_be_read_is_put_aside() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("fm-shelf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let file = d.join("fm").join("shelf.txt");
        // Nothing there yet, not even the folder.
        open(file.clone());
        assert_eq!((count(), SAY.take()), (0, None));
        for i in 0..50 {
            change(None, |s| s.put(&v(&[&format!(r"C:\x\{i}.txt")])));
        }
        settled();
        let again = |file: &Path| {
            SHELF.set(Shelf::default());
            open(file.to_path_buf());
            (count(), SAY.take())
        };
        assert_eq!(again(&file), (50, None));
        assert!(!file.with_extension("tmp").exists());
        // Damaged: the good lines stay, the file is kept.
        std::fs::write(&file, b"C:\\a\n\xFF\xFF\nC:\\b\n").unwrap();
        let (n, say) = again(&file);
        assert!(n == 2 && say.unwrap().contains("poškozený"));
        assert_eq!(std::fs::read(file.with_extension("bak")).unwrap(), b"C:\\a\n\xFF\xFF\nC:\\b\n");
        // Held by another program: nothing is written over it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
        DISK.set(None);
        let (n, say) = again(&file);
        assert!(n == 0 && say.unwrap().contains("nelze přečíst"));
        change(None, |s| s.put(&v(&[r"C:\new"])));
        drop(held);
        assert_eq!(std::fs::read(&file).unwrap(), b"C:\\a\n\xFF\xFF\nC:\\b\n");
        DISK.set(None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Tests and pictures have no file of the shelf, whatever they do with it.
    #[test]
    fn without_a_start_nothing_is_read_or_written() {
        change(None, |s| s.put(&v(&[r"C:\x"])));
        assert!(DISK.with_borrow(|d| d.is_none()));
    }
}
