//! How each place was last shown: view, icon size, sorting, grouping and columns, in
//! `%LOCALAPPDATA%\fm\views.txt`. A place without a line opens with the default: the user's own
//! ("Použít pro všechny složky"), or fm's: pictures are icons, and where the newest is what
//! people come for (Stažené, screenshots, the camera, recordings, the Recycle Bin) it is on top.
//! Pickers and test runs read but never write.
use crate::app::{App, Loc, Tab, View};
use crate::columns;
use crate::fsys::{self, SortKey};
use crate::groups::GroupKey;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{FOLDERID_AppCaptures, FOLDERID_CameraRoll, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Screenshots, FOLDERID_Videos};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

/// Places remembered; the ones not used for the longest time go first.
const MOST: usize = 4000;
/// Writes the file half a second after the last change (a window's timer).
pub const TIMER_VIEWS: usize = 0xC4;

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub view: View,
    pub icon: f32,
    pub sort: SortKey,
    pub asc: bool,
    pub group: GroupKey,
    /// The groups' own direction, when the user picked one.
    pub group_asc: Option<bool>,
    pub cols: columns::Set,
}

impl Default for Look {
    fn default() -> Self {
        Look { view: View::List, icon: 64.0, sort: SortKey::Name, asc: true, group: GroupKey::None, group_asc: None, cols: Vec::new() }
    }
}

const VIEWS: [(View, &str); 6] = [(View::Icons, "icons"), (View::List, "list"), (View::Columns, "columns"), (View::Gallery, "gallery"), (View::Tiles, "tiles"), (View::Names, "names")];

pub fn view_id(v: View) -> &'static str {
    VIEWS.iter().find(|x| x.0 == v).map_or("list", |x| x.1)
}

pub fn view_from(s: &str) -> View {
    VIEWS.iter().find(|x| x.1 == s).map_or(View::List, |x| x.0)
}

impl Look {
    pub fn of(t: &Tab) -> Look {
        // What a comparison makes of a list is not the place's look.
        if let Some(c) = &t.compare {
            return c.plain.clone();
        }
        // The groups of a place that makes its own are not a look others could take.
        let group = if t.group == GroupKey::Given { GroupKey::None } else { t.group };
        Look { view: t.view, icon: t.icon, sort: t.sort, asc: t.asc, group, group_asc: t.group_asc, cols: t.cols.clone() }
    }

    pub fn put(self, t: &mut Tab) {
        if t.compare.is_some() {
            return crate::compare::placed(t, self);
        }
        let group = if t.loc.gives_groups() { GroupKey::Given } else { self.group };
        (t.view, t.icon, t.sort, t.asc, t.group, t.group_asc, t.cols) = (self.view, self.icon, self.sort, self.asc, group, self.group_asc, self.cols);
    }

    pub fn write(&self) -> String {
        let dir = |b: bool| if b { "asc" } else { "desc" };
        let cols: Vec<String> = self.cols.iter().map(|(c, w)| format!("{}:{w}", columns::id(*c))).collect();
        format!("{}|{}|{}|{}|{}|{}|{}", view_id(self.view), self.icon, columns::id(self.sort), dir(self.asc), self.group.pref(), self.group_asc.map_or("", dir), cols.join(","))
    }

    /// Unknown words (a newer version's, a damaged line) fall back one by one.
    pub fn read(s: &str) -> Option<Look> {
        let f: Vec<&str> = s.split('|').collect();
        let [view, icon, sort, asc, group, group_asc, cols] = f[..] else { return None };
        let mut set: columns::Set = Vec::new();
        for (c, w) in cols.split(',').filter_map(|c| c.split_once(':')) {
            if let (Some(c), Ok(w)) = (columns::from_id(c), w.parse::<f32>()) {
                if w.is_finite() && !set.iter().any(|x| x.0 == c) {
                    set.push((c, w.clamp(0.0, 1200.0)));
                }
            }
        }
        if set.first().is_none_or(|c| c.0 != SortKey::Name) {
            set.clear();
        }
        Some(Look {
            view: view_from(view),
            icon: icon.parse().ok().filter(|i: &f32| i.is_finite()).unwrap_or(64.0).clamp(32.0, 256.0),
            sort: columns::from_id(sort).unwrap_or(SortKey::Name),
            asc: asc != "desc",
            group: GroupKey::from_pref(group),
            group_asc: match group_asc {
                "asc" => Some(true),
                "desc" => Some(false),
                _ => None,
            },
            cols: set,
        })
    }
}

#[derive(Default)]
struct Store {
    /// By place, with when it was last used (a running number).
    places: HashMap<String, (Look, u64)>,
    clock: u64,
    /// The user's default for every folder; without it fm's own rules apply.
    all: Option<Look>,
    /// What prefs.txt of earlier versions held (one view for everything), or fm's own.
    base: Look,
    /// None: kept in memory only (test runs, an unreadable file).
    file: Option<PathBuf>,
    changed: bool,
}

/// The user's default is this line of the file.
const ALL: &str = "*";

impl Store {
    fn parse(&mut self, text: &str) {
        for line in text.trim_start_matches('\u{feff}').lines() {
            let Some((look, key)) = line.split_once('\t') else { continue };
            let Some(look) = Look::read(look) else { continue };
            if key == ALL {
                self.all = Some(look);
            } else {
                self.clock += 1;
                self.places.insert(key.to_string(), (look, self.clock));
            }
        }
    }

    /// Least recently used first, so reading it back keeps the order.
    fn text(&mut self) -> String {
        let mut v: Vec<(&String, &(Look, u64))> = self.places.iter().collect();
        v.sort_by_key(|x| x.1.1);
        let mut s = String::new();
        if let Some(a) = &self.all {
            s.push_str(&format!("{}\t{ALL}\n", a.write()));
        }
        for (k, (l, _)) in v.iter().skip(v.len().saturating_sub(MOST)) {
            s.push_str(&format!("{}\t{k}\n", l.write()));
        }
        s
    }

    fn set(&mut self, key: String, look: Look) {
        self.clock += 1;
        self.places.insert(key, (look, self.clock));
        // A tenth at once, so a full store is not searched on every change.
        if self.places.len() > MOST + MOST / 10 {
            let mut ages: Vec<u64> = self.places.values().map(|x| x.1).collect();
            ages.sort_unstable();
            let from = ages[ages.len() - MOST];
            self.places.retain(|_, x| x.1 >= from);
        }
        self.changed = true;
    }

    fn get(&mut self, key: &str, kind: Kind) -> Look {
        self.clock += 1;
        let clock = self.clock;
        if let Some(x) = self.places.get_mut(key) {
            x.1 = clock;
            return x.0.clone();
        }
        let base = self.all.clone().unwrap_or_else(|| self.base.clone());
        let newest = |base: Look| Look { sort: SortKey::Modified, asc: false, group: GroupKey::None, group_asc: None, ..base };
        let pictures = |base: Look| Look { view: View::Icons, icon: base.icon.max(128.0), ..base };
        match kind {
            // Relevance order; how one search was shown says nothing about folders.
            Kind::Search => Look { view: View::List, group: GroupKey::None, sort: SortKey::Name, asc: true, cols: Vec::new(), ..base },
            Kind::Usage => Look { view: View::List, group: GroupKey::None, group_asc: None, sort: SortKey::Size, asc: false, cols: Vec::new(), ..base },
            Kind::Computer => Look { view: View::Tiles, group: GroupKey::None, sort: SortKey::Name, asc: true, cols: Vec::new(), ..base },
            Kind::Home => Look { view: View::Tiles, group: GroupKey::None, sort: OWN_ORDER, asc: true, cols: Vec::new(), ..base },
            Kind::Recents => Look { sort: SortKey::Opened, asc: false, cols: Vec::new(), ..base },
            _ if self.all.is_some() => base,
            Kind::Downloads => Look { group: GroupKey::Modified, ..newest(base) },
            Kind::Shots => newest(pictures(base)),
            // Its items' date is that of their deletion.
            Kind::Bin => newest(base),
            Kind::Pictures => pictures(base),
            Kind::Other => base,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Downloads,
    /// Screenshots, the camera roll, recordings of games and of the screen. Not the folders in
    /// them: people name those.
    Shots,
    /// The Pictures and Videos folders and everything else in them.
    Pictures,
    Bin,
    Search,
    Computer,
    Home,
    Recents,
    Usage,
    Other,
}

/// The folders fm has its own look for, in lower case as the keys are: a typed path counts too.
struct Known {
    downloads: Vec<PathBuf>,
    shots: Vec<PathBuf>,
    pictures: Vec<PathBuf>,
}

/// The Snipping Tool's folder in Videos, which Windows itself does not know: in English, and as
/// its Czech texts call it.
const RECORDINGS: [&str; 3] = ["screen recordings", "záznamy obrazovky", "nahrávky obrazovky"];

impl Known {
    fn new(place: impl Fn(&windows::core::GUID) -> Option<PathBuf>) -> Known {
        let at = |ids: &[&windows::core::GUID]| -> Vec<PathBuf> { ids.iter().filter_map(|id| place(id)).map(|p| lower(&p)).collect() };
        let mut shots = at(&[&FOLDERID_Screenshots, &FOLDERID_CameraRoll, &FOLDERID_AppCaptures]);
        shots.extend(at(&[&FOLDERID_Videos]).iter().flat_map(|v| RECORDINGS.map(|r| v.join(r))));
        Known { downloads: at(&[&FOLDERID_Downloads]), shots, pictures: at(&[&FOLDERID_Pictures, &FOLDERID_Videos]) }
    }

    fn kind(&self, p: &Path) -> Kind {
        let p = lower(p);
        if self.downloads.contains(&p) {
            Kind::Downloads
        } else if self.shots.contains(&p) {
            Kind::Shots
        } else if self.pictures.iter().any(|x| p.starts_with(x)) {
            Kind::Pictures
        } else {
            Kind::Other
        }
    }
}

fn lower(p: &Path) -> PathBuf {
    p.to_string_lossy().to_lowercase().into()
}

/// Debug builds: `FM_FAKE_PLACES=DIR` has these folders in DIR, so tests leave the real ones alone.
fn place(id: &windows::core::GUID) -> Option<PathBuf> {
    #[cfg(test)]
    let fake = FAKE.with(|f| f.borrow().clone());
    #[cfg(all(debug_assertions, not(test)))]
    let fake = std::env::var_os("FM_FAKE_PLACES").map(PathBuf::from);
    #[cfg(debug_assertions)]
    if let Some(d) = fake {
        let names = [(FOLDERID_Downloads, "Downloads"), (FOLDERID_Pictures, "Pictures"), (FOLDERID_Videos, "Videos"), (FOLDERID_Screenshots, r"Pictures\Screenshots"), (FOLDERID_CameraRoll, r"Pictures\Camera Roll"), (FOLDERID_AppCaptures, r"Videos\Captures")];
        return names.iter().find(|n| n.0 == *id).map(|n| d.join(n.1));
    }
    fsys::known_place(id)
}

#[cfg(test)]
thread_local!(static FAKE: RefCell<Option<PathBuf>> = const { RefCell::new(None) });

/// The same for this thread's test; before anything asks for a place.
#[cfg(test)]
pub fn fake_places(dir: &Path) {
    FAKE.with(|f| *f.borrow_mut() = Some(dir.to_path_buf()));
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(open(file()));
    static KNOWN: Known = Known::new(place);
}

/// Only the running app has a file; `--dev-views FILE` names one for a test run.
fn file() -> Option<PathBuf> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(f) = args.iter().position(|a| a == "--dev-views").and_then(|i| args.get(i + 1)) {
        return Some(PathBuf::from(f));
    }
    if cfg!(test) || crate::win::dev_run() || args.iter().any(|a| a == "--render") {
        return None;
    }
    Some(crate::prefs::data_dir().join("views.txt"))
}

fn open(file: Option<PathBuf>) -> Store {
    let mut s = Store::default();
    if let Some(f) = &file {
        match std::fs::read(f) {
            Ok(b) => s.parse(&String::from_utf8_lossy(&b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Held by a backup or damaged: not replaced by an empty one in this run.
            Err(e) => {
                crate::prefs::log(&format!("views.txt cannot be read ({e}); views are not saved in this run"));
                return s;
            }
        }
    }
    s.file = file;
    s
}

fn key(loc: &Loc) -> (String, Kind) {
    match loc {
        Loc::Folder(p) => (p.to_string_lossy().to_lowercase(), KNOWN.with(|k| k.kind(p))),
        Loc::Computer => (":computer".into(), Kind::Computer),
        Loc::Recents => (":recents".into(), Kind::Recents),
        Loc::Tag(i) => (format!(":tag{i}"), Kind::Other),
        Loc::Search { .. } => (":search".into(), Kind::Search),
        Loc::Usage { .. } => (":usage".into(), Kind::Usage),
        // A list in its own order, as a search.
        Loc::Duplicates(_) => (":duplicates".into(), Kind::Search),
        Loc::Shelf => (":shelf".into(), Kind::Other),
        Loc::Home => (":home".into(), Kind::Home),
        // The ID list itself may be long; a phone's folder is told apart by its hash.
        Loc::Shell { id, .. } => (format!(":shell{:016x}", id.0.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3))), if crate::shellns::is_recycle_bin(id) { Kind::Bin } else { Kind::Other }),
    }
}

/// Where downloads go: Windows' folder and those browsers use. In lower case.
pub fn downloads() -> Vec<PathBuf> {
    KNOWN.with(|k| k.downloads.clone())
}

/// „Domů“ remembers a sorting, unlike the other places with an order of their own. That order is
/// kept as this key, which the place has no column for.
const OWN_ORDER: SortKey = SortKey::Opened;

/// How a place opens.
pub fn look(loc: &Loc) -> Look {
    kept(loc).0
}

/// The same, and whether it opens in the order it has itself (Tab::ranked).
fn kept(loc: &Loc) -> (Look, bool) {
    let (k, kind) = key(loc);
    let l = STORE.with(|s| s.borrow_mut().get(&k, kind));
    match l.sort {
        OWN_ORDER if *loc == Loc::Home => (Look { sort: SortKey::Name, asc: true, ..l }, true),
        _ => (l, *loc != Loc::Home),
    }
}

/// Shows the tab's new place as it was last shown. A tab in Columns stays in them.
pub fn enter(t: &mut Tab, columns: bool) {
    let columns = columns && Look::of(t).view == View::Columns && matches!(t.loc, Loc::Folder(_));
    let (look, own) = kept(&t.loc);
    look.put(t);
    if columns {
        *t.compare.as_mut().map_or(&mut t.view, |c| &mut c.plain.view) = View::Columns;
    }
    t.by_rank = own;
    t.sieve = Default::default();
    crate::cloudstate::anew();
    t.closed.clear();
    t.chain.clear();
    // Folders opened from Stažené do not take its order over.
    t.shared = t.loc.folder().and_then(own_order).map(|_| STORE.with(|s| s.borrow_mut().get("", Kind::Other))).map(|l| (l.sort, l.asc));
}

/// The columns share one order, but a folder people open for its newest files keeps its own.
pub fn own_order(dir: &Path) -> Option<(SortKey, bool)> {
    let loc = Loc::Folder(dir.to_path_buf());
    matches!(key(&loc).1, Kind::Downloads | Kind::Shots).then(|| look(&loc)).map(|l| (l.sort, l.asc))
}

/// The newest item is on top here, even above folders (which are otherwise first): an old folder
/// is not what people come for. Stažené has folders first inside each group of dates.
pub fn newest_first(loc: &Loc, by: (SortKey, bool), grouped: bool) -> bool {
    // Folders and files together, by what they take.
    if matches!(loc, Loc::Usage { .. }) && matches!(by.0, SortKey::Size | SortKey::Share) {
        return true;
    }
    // Every difference before everything that is the same.
    if by.0 == SortKey::Compare {
        return true;
    }
    by == (SortKey::Modified, false)
        && match key(loc).1 {
            Kind::Shots | Kind::Bin => true,
            Kind::Downloads => !grouped,
            _ => false,
        }
}

/// The user changed how the current place is shown.
pub fn record(app: &App) {
    // An overview always opens the same way, and so do duplicates.
    if app.pick.is_some() || app.tab().compare.is_some() || matches!(app.tab().loc, Loc::Usage { .. } | Loc::Duplicates(_)) {
        return;
    }
    let t = app.tab();
    let mut look = Look::of(t);
    if matches!(t.loc, Loc::Search { .. } | Loc::Shelf) {
        // Every search starts by relevance, the shelf in the order things were put there.
        (look.sort, look.asc) = (SortKey::Name, true);
    }
    if t.loc == Loc::Home && t.by_rank {
        look.sort = OWN_ORDER;
    }
    STORE.with(|s| s.borrow_mut().set(key(&t.loc).0, look));
    later(app.hwnd);
}

/// Folders are somewhere else now (follow.rs) and are shown there as they were; one they were merged into
/// is shown as it was itself. A picker does not save it.
pub fn moved(ways: &crate::follow::Ways, save: bool) {
    let window = crate::win::windows().first().copied();
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        let to = |k: &String| ways.to(Path::new(k)).filter(|t| !t.1).map(|(p, _)| (k.clone(), p.to_string_lossy().to_lowercase()));
        let hits: Vec<(String, String)> = s.places.keys().filter(|k| !k.starts_with(':')).filter_map(to).filter(|(a, b)| a != b).collect();
        let looks: Vec<_> = hits.into_iter().filter_map(|(a, b)| Some((b, s.places.remove(&a)?))).collect();
        s.changed |= save && !looks.is_empty();
        if s.changed
            && let Some(h) = window
        {
            later(h);
        }
        s.places.extend(looks);
    });
    // Nobody has a timer for it any more.
    if window.is_none() {
        flush(HWND::default());
    }
}

fn later(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe {
            SetTimer(Some(hwnd), TIMER_VIEWS, 500, None);
        }
    }
}

/// TIMER_VIEWS, and a closing window.
pub fn flush(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_VIEWS);
        }
    }
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(f) = s.file.clone().filter(|_| s.changed) else { return };
        s.changed = false;
        crate::prefs::write(&f, s.text());
    });
}

/// "Použít pro všechny složky": this look is the default and no folder keeps its own.
pub fn use_for_all(app: &mut App) {
    let look = Look::of(app.tab());
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        s.places.retain(|k, _| k.starts_with(':'));
        s.all = Some(look);
        s.changed = true;
    });
    everywhere(app);
}

/// "Obnovit výchozí zobrazení": every place as fm shows it on its own.
pub fn reset(app: &mut App) {
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        s.places.clear();
        s.all = None;
        s.base = Look::default();
        s.changed = true;
    });
    everywhere(app);
}

/// Every open tab follows a changed default.
fn everywhere(app: &mut App) {
    crate::prefs::save(app);
    follow(app);
    crate::win::for_each_other_app(app.hwnd, follow);
}

fn follow(app: &mut App) {
    let cur = app.cur;
    for (k, t) in app.tabs.iter_mut().enumerate() {
        enter(t, false);
        t.stale |= k != cur;
    }
    crate::panes::each_shown(app, |app| {
        crate::views::reset_columns(app);
        app.tab_mut().scroll = 0.0;
    });
    app.reload(None);
    app.invalidate();
}

/// One view for every folder, from the prefs.txt of earlier versions: what places without a line
/// of their own start from.
pub fn legacy(k: &str, v: &str) {
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        match k {
            "view" => s.base.view = view_from(v),
            "group" => s.base.group = GroupKey::from_pref(v),
            _ => s.base.icon = v.parse().unwrap_or(64.0f32).clamp(32.0, 256.0),
        }
    });
}

/// The same lines for prefs.txt, which keeps them.
pub fn legacy_lines() -> String {
    STORE.with(|s| {
        let b = &s.borrow().base;
        format!("icon_size={}\nview={}\ngroup={}\n", b.icon, view_id(b.view), b.group.pref())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(p: &str) -> Loc {
        Loc::Folder(PathBuf::from(p))
    }

    #[test]
    fn a_line_reads_back() {
        let l = Look {
            view: View::Tiles,
            icon: 96.0,
            sort: SortKey::Ext,
            asc: false,
            group: GroupKey::Size,
            group_asc: Some(true),
            cols: vec![(SortKey::Name, 0.0), (SortKey::Created, 150.0), (SortKey::Size, 92.0)],
        };
        assert_eq!(Look::read(&l.write()), Some(l));
        assert_eq!(Look::read(&Look::default().write()), Some(Look::default()));
        // Damaged or from another version: what is known stays.
        assert_eq!(Look::read("tiles|1e9|colour|desc|x|?|name:0,hue:3,size:9e9"), Some(Look { view: View::Tiles, icon: 256.0, asc: false, cols: vec![(SortKey::Name, 0.0), (SortKey::Size, 1200.0)], ..Look::default() }));
        assert_eq!(Look::read("list|NaN|name|asc|none||size:90"), Some(Look::default()), "the name is always there, first");
        assert_eq!(Look::read("list|64"), None);
    }

    /// Nobody's timer writes it once the last window is closed.
    #[test]
    fn a_folder_moved_without_a_window_is_written_at_once() {
        let f = std::env::temp_dir().join(format!("fm-views-{}.txt", std::process::id()));
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.file = Some(f.clone());
            s.set(r"x:\a".into(), Look { view: View::Tiles, ..Look::default() });
            s.changed = false;
        });
        moved(&crate::follow::Ways::of(&[crate::shell::ops::Fact::Moved(r"X:\a".into(), r"Y:\b".into())]), true);
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        assert!(text.contains(r"y:\b") && !text.contains(r"x:\a"), "{text}");
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn a_slow_disk_holds_nobody_while_the_views_are_saved() {
        crate::win::stand_in_hub();
        let f = std::env::temp_dir().join(format!("fm-views-slow-{}.txt", std::process::id()));
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.file = Some(f.clone());
            s.set(r"x:\a".into(), Look { view: View::Tiles, ..Look::default() });
            s.changed = true;
        });
        let slow = crate::bg::slow_disk();
        flush(HWND::default());
        assert!(!f.exists());
        drop(slow);
        assert!(crate::bg::saved(crate::bg::LONG));
        assert!(std::fs::read_to_string(&f).unwrap().contains(r"x:\a"));
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn the_file_keeps_the_most_recently_used() {
        let mut s = Store::default();
        for i in 0..MOST + MOST / 10 {
            s.set(format!("c:\\{i}"), Look::default());
        }
        s.get("c:\\0", Kind::Other);
        s.set("c:\\new".into(), Look { view: View::Icons, ..Look::default() });
        assert_eq!(s.places.len(), MOST);
        assert!(s.places.contains_key("c:\\0") && s.places.contains_key("c:\\new") && !s.places.contains_key("c:\\1"));
        s.all = Some(Look { view: View::Gallery, ..Look::default() });
        let text = s.text();
        let mut r = Store::default();
        r.parse(&text);
        assert_eq!((r.places.len(), r.all.as_ref().map(|l| l.view)), (MOST, Some(View::Gallery)));
        assert_eq!(r.text(), text, "the order of use survives");
    }

    #[test]
    fn the_newest_is_on_top_where_people_look_for_it() {
        let place = |id: &windows::core::GUID| {
            let names = [(FOLDERID_Downloads, r"D:\Stažené"), (FOLDERID_Pictures, r"C:\Já\Obrázky"), (FOLDERID_Videos, r"C:\Já\Videa"), (FOLDERID_Screenshots, r"C:\Já\Obrázky\Screenshots"), (FOLDERID_CameraRoll, r"C:\Já\Obrázky\Camera Roll"), (FOLDERID_AppCaptures, r"E:\Hry\Captures")];
            names.iter().find(|n| n.0 == *id).map(|n| PathBuf::from(n.1))
        };
        let known = Known::new(place);
        for (p, kind) in [
            (r"d:\stažené\", Kind::Downloads),
            (r"D:\Stažené\faktury", Kind::Other),
            (r"C:\JÁ\obrázky\SCREENSHOTS", Kind::Shots),
            (r"C:\Já\Obrázky\Camera Roll", Kind::Shots),
            (r"E:\Hry\Captures", Kind::Shots),
            (r"C:\Já\Videa\Screen Recordings", Kind::Shots),
            (r"C:\Já\Videa\Nahrávky obrazovky", Kind::Shots),
            (r"C:\Já\Videa\Screen Recordings\2026", Kind::Pictures),
            (r"C:\Já\Obrázky\Dovolená", Kind::Pictures),
            (r"C:\Já\Videa", Kind::Pictures),
            (r"C:\Já\Dokumenty", Kind::Other),
            (r"C:\Já\Hudba", Kind::Other),
            (r"C:\Já\projekty\Screenshots", Kind::Other),
        ] {
            assert_eq!(known.kind(Path::new(p)), kind, "{p}");
        }
        // Also over the one view an earlier version kept for everything.
        let mut s = Store { base: Look { view: View::Tiles, icon: 96.0, group: GroupKey::Kind, ..Look::default() }, ..Store::default() };
        let how = |l: Look| (l.view, l.icon, l.sort, l.asc, l.group);
        assert_eq!(how(s.get("d", Kind::Downloads)), (View::Tiles, 96.0, SortKey::Modified, false, GroupKey::Modified));
        assert_eq!(how(s.get("s", Kind::Shots)), (View::Icons, 128.0, SortKey::Modified, false, GroupKey::None));
        assert_eq!(how(s.get("b", Kind::Bin)), (View::Tiles, 96.0, SortKey::Modified, false, GroupKey::None));
        assert_eq!(how(s.get("p", Kind::Pictures)), (View::Icons, 128.0, SortKey::Name, true, GroupKey::Kind));
        assert_eq!(how(s.get("o", Kind::Other)), (View::Tiles, 96.0, SortKey::Name, true, GroupKey::Kind));
        // The user's own choice wins, for one folder and for all of them.
        let own = Look { sort: SortKey::Size, ..Look::default() };
        for (k, kind) in [("d", Kind::Downloads), ("s", Kind::Shots), ("b", Kind::Bin)] {
            s.set(k.into(), own.clone());
            assert_eq!(s.get(k, kind), own, "{kind:?}");
        }
        s.places.clear();
        s.all = Some(own.clone());
        for kind in [Kind::Downloads, Kind::Shots, Kind::Bin, Kind::Pictures] {
            assert_eq!(s.get("x", kind), own, "{kind:?}");
        }
    }

    #[test]
    fn the_bin_is_by_the_date_of_deletion() {
        let Some(bin) = crate::shellns::recycle_bin() else { return };
        assert_eq!(key(&bin).1, Kind::Bin);
        assert_eq!((columns::title(&bin, SortKey::Modified), columns::menu_title(&bin, SortKey::Modified)), ("Odstraněno", "Datum odstranění"));
        assert_eq!(columns::title(&folder(r"C:\"), SortKey::Modified), "Změněno");
    }

    #[test]
    fn places_open_as_they_were() {
        let mut t = Tab::new(folder(r"Q:\a"), View::List);
        enter(&mut t, false);
        assert_eq!((t.view, t.sort, t.asc), (View::List, SortKey::Name, true));
        let put = |loc: Loc, look: Look| STORE.with(|s| s.borrow_mut().set(key(&loc).0, look));
        put(folder(r"Q:\B"), Look { view: View::Icons, sort: SortKey::Size, asc: false, ..Look::default() });
        t.loc = folder(r"q:\b");
        enter(&mut t, true);
        assert_eq!((t.view, t.sort, t.asc), (View::Icons, SortKey::Size, false), "paths ignore case");
        t.loc = folder(r"Q:\c");
        enter(&mut t, true);
        assert_eq!((t.view, t.sort), (View::List, SortKey::Name), "the next folder has its own");
        // Walking in Columns stays in them, a new tab does not.
        t.view = View::Columns;
        t.loc = folder(r"Q:\B");
        enter(&mut t, true);
        assert_eq!(t.view, View::Columns);
        enter(&mut t, false);
        assert_eq!(t.view, View::Icons);
        // fm's own rules, until the user wants one look everywhere.
        let pictures = fsys::known_folder(&FOLDERID_Pictures).unwrap();
        t.loc = Loc::Folder(fsys::known_folder(&FOLDERID_Downloads).unwrap());
        enter(&mut t, false);
        assert_eq!((t.sort, t.asc, t.group), (SortKey::Modified, false, GroupKey::Modified));
        t.loc = Loc::Folder(pictures.join("2026"));
        enter(&mut t, false);
        assert_eq!((t.view, t.icon), (View::Icons, 128.0));
        STORE.with(|s| s.borrow_mut().all = Some(Look { view: View::Tiles, ..Look::default() }));
        enter(&mut t, false);
        assert_eq!((t.view, t.icon), (View::Tiles, 64.0));
        t.loc = Loc::Search { text: "x".into(), scope: None };
        enter(&mut t, false);
        assert!(t.view == View::List && t.by_rank);
    }
}
