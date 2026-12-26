//! What a search of the whole computer leaves out: the drives the index does not have (sticks, cards,
//! network drives) and the folders whose contents stay out of it (node_modules). The bar names them.
//! They are read only when the user asks for it, by the same walk as a chosen folder, each drive on a
//! thread of its own: one that does not answer keeps the others waiting for nothing.
use super::*;
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

pub const READ: &str = "Prohledat i zbytek";

#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    /// The bool: the index is to have it, it only does not have the whole of it yet.
    Drive(PathBuf, bool),
    /// Folders on indexed drives, known without what is in them, and what they are called.
    Folders(Vec<PathBuf>, String),
}

struct Part {
    place: Place,
    /// None: it is to be read (again).
    run: Option<Running>,
    /// Before its end: what it has found stays, and it is offered again.
    stopped: bool,
}

/// Beside a tab's search of the whole computer.
#[derive(Default)]
pub struct Elsewhere {
    /// What the index did not know when it answered last, and what of it was not read for this search.
    missing: Vec<Place>,
    offer: Vec<Place>,
    parts: Vec<Part>,
    /// The search they are read for, and whether hidden items count.
    of: Option<(Loc, bool)>,
    /// What the index has found, without what they find.
    pub(super) indexed: Vec<Entry>,
    /// The list still has what is here no more.
    pub(super) fresh: bool,
}

impl Elsewhere {
    pub(super) fn runs(&self) -> impl Iterator<Item = &Running> {
        self.parts.iter().filter_map(|p| p.run.as_ref())
    }

    pub(super) fn runs_mut(&mut self) -> impl Iterator<Item = &mut Running> {
        self.parts.iter_mut().filter_map(|p| p.run.as_mut())
    }

    pub(super) fn read(&self) -> bool {
        !self.parts.is_empty()
    }

    fn going(&self) -> impl Iterator<Item = &Part> {
        self.parts.iter().filter(|p| p.run.as_ref().and_then(|r| r.walk.as_ref()).is_none_or(|w| !w.progress.done))
    }

    /// Beside each walk that was not stopped: its token, the search and what it reads.
    pub(super) fn asks(&self) -> impl Iterator<Item = (u64, CancelToken, String, Vec<PathBuf>)> {
        let text = if let Some((Loc::Search { text, .. }, _)) = &self.of { text.clone() } else { String::new() };
        self.parts.iter().filter(|p| !p.stopped).filter_map(move |p| p.run.as_ref().map(|r| (r.generation, r.token.clone(), text.clone(), dirs(&p.place).to_vec())))
    }

    /// The tab goes elsewhere. What was read, and is being read, waits as long as Back or Forward lead to its search.
    pub(super) fn kept(self, t: &Tab) -> Elsewhere {
        let wanted = self.of.as_ref().is_some_and(|o| t.loc == o.0 || t.hist.entries().any(|h| h.loc == o.0));
        if wanted { self } else { Default::default() }
    }

    pub(super) fn set_missing(&mut self, v: Vec<Place>) {
        // A drive the index has by now is the index's, what was read there grows old; one that is not there any
        // more has nothing.
        self.parts.retain(|p| !matches!(&p.place, Place::Drive(d, _) if !v.iter().any(|m| matches!(m, Place::Drive(x, _) if x == d))));
        self.missing = v;
        self.settle();
    }

    fn settle(&mut self) {
        let read: HashSet<&PathBuf> = self.parts.iter().filter(|p| !p.stopped).flat_map(|p| dirs(&p.place)).collect();
        let left = |m: &Place| match m {
            Place::Drive(d, _) => (!read.contains(d)).then(|| m.clone()),
            Place::Folders(v, _) => folders(v.iter().filter(|d| !read.contains(d)).cloned().collect()),
        };
        self.offer = self.missing.iter().filter_map(left).collect();
    }

    /// The text or what counts changed: what was read was for another search.
    pub(super) fn keep_for(&mut self, loc: &Loc, hidden: bool) {
        if self.of.as_ref().is_some_and(|o| o.0 != *loc || o.1 != hidden) {
            (self.parts, self.indexed, self.of) = Default::default();
            self.settle();
        }
    }
}

fn dirs(p: &Place) -> &[PathBuf] {
    match p {
        Place::Drive(d, _) => std::slice::from_ref(d),
        Place::Folders(v, _) => v,
    }
}

/// What the index does not have now. On the search's own thread: Windows is asked which drives there are,
/// no drive is.
pub(super) fn missing(svc: Option<&Service>, hidden: bool) -> Vec<Place> {
    let (roots, in_index) = svc.map(|s| s.lacks(hidden)).unwrap_or_default();
    let known = |p: &Path| svc.is_some_and(|s| s.covers(&p.to_string_lossy()));
    let to_come = roots.into_iter().map(PathBuf::from).filter(|p| !fsys::gone(p)).map(|p| Place::Drive(p, true));
    let mut v: Vec<Place> = to_come.chain(drives().into_iter().filter(|p| !known(p)).map(|p| Place::Drive(p, false))).collect();
    v.extend(folders(in_index.into_iter().map(PathBuf::from).collect()));
    v
}

/// „obsah složek node_modules, WinSxS“: there may be thousands of them, of a few names.
fn folders(v: Vec<PathBuf>) -> Option<Place> {
    let mut names: Vec<String> = Vec::new();
    for n in v.iter().filter_map(|d| d.file_name()).map(|n| n.to_string_lossy()) {
        if !names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
            names.push(n.into_owned());
        }
    }
    names.sort_by_key(|s| s.to_lowercase());
    (!v.is_empty()).then(|| Place::Folders(v, format!("obsah složek {}", names.join(", "))))
}

/// The drives and network locations of „Tento počítač“. Debug builds: `FM_FAKE_UNINDEXED=DIR;DIR`, these
/// folders in their place.
fn drives() -> Vec<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(v) = std::env::var_os("FM_FAKE_UNINDEXED") {
        return std::env::split_paths(&v).collect();
    }
    let up = unsafe { GetLogicalDrives() };
    let letters = (0..26u8).filter(|i| up & (1 << i) != 0).map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)));
    // 0 and 1: nothing is known of it, or nothing is there.
    let letters = letters.filter(|p| unsafe { GetDriveTypeW(windows::core::PCWSTR(fsys::wide(&p.to_string_lossy()).as_ptr())) } > 1);
    let mut v: Vec<PathBuf> = letters.collect();
    let shares: Vec<String> = v.iter().filter(|p| fsys::is_remote(p)).filter_map(|p| crate::placebar::share(p)).collect();
    let places = crate::devices::found().into_iter().filter(|f| f.kind == crate::devices::Kind::Place).filter_map(|f| f.loc.folder().map(Path::to_path_buf));
    v.extend(places.filter(|p| !connected(p, &shares)));
    v.retain(|p| !fsys::gone(p));
    v
}

/// The network location `p` lies on one of these `shares`, which are drives as well: each file once.
fn connected(p: &Path, shares: &[String]) -> bool {
    shares.iter().any(|s| crate::usage::under(p, Path::new(s)))
}

fn names(places: &[Place]) -> String {
    let name = |p: &Place| match p {
        Place::Drive(d, _) => fsys::display_name(d),
        Place::Folders(_, n) => n.clone(),
    };
    places.iter().map(name).collect::<Vec<_>>().join(", ")
}

fn of(t: &Tab) -> Option<&Elsewhere> {
    matches!(t.loc, Loc::Search { scope: None, .. }).then_some(&t.find.elsewhere)
}

/// The button at the end of the bar.
pub fn button(t: &Tab) -> Option<&'static str> {
    let e = of(t)?;
    if e.going().next().is_some() { Some("Zastavit") } else { (!e.offer.is_empty()).then_some(READ) }
}

/// The bar has no room for the button: the ⋯ menu offers it.
pub fn folded(app: &App) -> Option<&'static str> {
    button(app.tab()).filter(|_| app.scope_rects.borrow().len() < pills(app).len())
}

/// What was not searched. None when that is nothing.
pub fn left_out(t: &Tab) -> Option<String> {
    let e = of(t).filter(|e| !e.offer.is_empty())?;
    let part = e.parts.iter().any(|p| p.stopped);
    Some(format!("{}: {}", if part { "Neprohledáno celé" } else { "Neprohledáno" }, names(&e.offer)))
}

/// The same for an empty list, but not of a drive that is only being indexed: its files come by themselves.
pub fn hint(t: &Tab) -> Option<String> {
    let waits = indexing().is_some() && of(t)?.offer.iter().all(|p| !matches!(p, Place::Drive(_, false)));
    left_out(t).filter(|_| !waits).map(|s| format!("{s}.\nPřidá to příkaz {READ}."))
}

/// What the bar says of it: how far the reading is, what is left out, and in the end how it went.
pub fn status(t: &Tab) -> Option<String> {
    let e = of(t)?;
    let mut sum = Progress { done: true, ..Default::default() };
    let mut mute = Vec::new();
    for p in &e.parts {
        let Some(w) = p.run.as_ref().and_then(|r| r.walk.as_ref()) else { continue };
        let w = &w.progress;
        (sum.dirs, sum.failed, sum.cut) = (sum.dirs + w.dirs, sum.failed + w.failed, sum.cut | w.cut);
        if w.done && w.dirs == 0 && w.failed > 0 {
            mute.push(p.place.clone());
        }
    }
    let going: Vec<Place> = e.going().map(|p| p.place.clone()).collect();
    if !going.is_empty() {
        return Some(format!("Prohledávám: {}… {}", names(&going), read_count(&sum)));
    }
    if let Some(s) = left_out(t) {
        return Some(indexing().map_or(s.clone(), |i| format!("{i}, {}{}", s[..1].to_lowercase(), &s[1..])));
    }
    if e.parts.is_empty() {
        return None;
    }
    let mut s = format!("Prohledáno i jinde: {}", read_count(&sum));
    if sum.cut {
        s += &format!(", jen prvních {} výsledků", thousands(walk::LIMIT));
    }
    if !mute.is_empty() {
        s += &format!(", nejde přečíst: {}", names(&mute));
    } else if sum.failed > 0 {
        s += &format!(", nepřečteno: {}", thousands(sum.failed));
    }
    Some(s)
}

/// The button, in the bar, the menu or the palette.
pub fn press(app: &mut App) {
    // It is another button now: the second click of a double one would stop what the first began.
    app.eat_dblclk = true;
    let t = app.tab_mut();
    if of(t).is_none_or(|e| e.going().next().is_none()) {
        return read(app);
    }
    let e = &mut t.find.elsewhere;
    e.parts.iter_mut().for_each(stop);
    e.settle();
    app.invalidate();
}

fn stop(p: &mut Part) {
    if let Some(r) = &mut p.run {
        p.stopped |= halt(r);
    }
}

/// The drive goes away: nothing is read on it any more.
pub(super) fn leave_drive(t: &mut Tab, root: &str) {
    let e = &mut t.find.elsewhere;
    e.parts.iter_mut().filter(|p| dirs(&p.place).iter().any(|d| crate::links::on(d, root))).for_each(stop);
    e.settle();
}

/// What was read where `out` says so is dropped with its rows, and offered again. Gives those places.
pub(super) fn leave(e: &mut Elsewhere, out: &impl Fn(&Disks, &Path) -> bool) -> HashSet<PathBuf> {
    let mut gone = HashSet::new();
    e.parts.retain_mut(|p| {
        let mut walk = p.run.as_mut().and_then(|r| r.walk.as_mut());
        let disks = walk.as_ref().map(|w| w.disks.clone()).unwrap_or_default();
        let (left, stay): (Vec<PathBuf>, Vec<PathBuf>) = dirs(&p.place).iter().cloned().partition(|d| out(&disks, d));
        if left.is_empty() {
            return true;
        }
        gone.extend(left);
        if let Some(w) = &mut walk {
            w.found.retain(|x| x.full.as_ref().is_none_or(|f| !f.ancestors().any(|d| gone.contains(d))));
        }
        let some = folders(stay);
        some.map(|s| p.place = s).is_some()
    });
    if !gone.is_empty() {
        e.fresh = true;
        e.settle();
    }
    gone
}

fn read(app: &mut App) {
    let hidden = app.prefs.show_hidden;
    let t = app.tab_mut();
    if button(t).is_none() {
        return;
    }
    let all = crate::sieve::whole(t).clone();
    let e = &mut t.find.elsewhere;
    if e.parts.is_empty() {
        e.indexed = all;
    }
    e.of = Some((t.loc.clone(), hidden));
    e.parts.retain(|p| !p.stopped);
    e.parts.extend(std::mem::take(&mut e.offer).into_iter().map(|place| Part { place, run: None, stopped: false }));
    start(app);
    app.invalidate();
}

/// F5: everything is read once more.
pub fn ask_again(t: &mut Tab) {
    if of(t).is_none() {
        return;
    }
    t.find.elsewhere.parts.iter_mut().filter(|p| !p.stopped).for_each(|p| p.run = None);
}

/// Begins to read what is to be read.
pub(super) fn start(app: &mut App) {
    if app.hwnd.is_invalid() {
        return;
    }
    let (q, hidden) = (parse_query(text_of(app.tab())), app.prefs.show_hidden);
    for p in app.tab_mut().find.elsewhere.parts.iter_mut().filter(|p| p.run.is_none()) {
        let dirs = dirs(&p.place).to_vec();
        // The user asks for it: a drive that failed a moment ago gets another try.
        dirs.first().into_iter().for_each(|d| fsys::retry(d));
        let (token, generation, q) = (CancelToken::new(), next_gen(), q.clone());
        p.run = Some(Running { token: token.clone(), generation, walk: Some(Walk::default()) });
        let hub = crate::win::hub().0 as isize;
        std::thread::spawn(move || {
            reply(hub, generation, Results::Disks(crate::undo::disks_of(dirs.iter().map(|d| &**d))));
            walk::run(&dirs, &q, hidden, &token, |v, p| reply(hub, generation, Results::Walk(v, p.clone())));
        });
    }
}

/// What the index has found and what was found elsewhere, everything once: a drive may have been indexed
/// while it was read, and two places may lead to one.
pub(super) fn listed(e: &Elsewhere) -> Vec<Entry> {
    let mut v = e.indexed.clone();
    let mut have: HashSet<&PathBuf> = e.indexed.iter().filter_map(|x| x.full.as_ref()).collect();
    let found = e.runs().filter_map(|r| r.walk.as_ref()).flat_map(|w| &w.found);
    v.extend(found.filter(|x| x.full.as_ref().is_none_or(|p| have.insert(p))).cloned());
    v
}

/// [`super::follow`] for what was read elsewhere. True: a folder it had yet to go through moved, it is read
/// again.
pub(super) fn follow(e: &mut Elsewhere, ways: &crate::follow::Ways) -> bool {
    let mut again = false;
    e.indexed.iter_mut().for_each(|x| _ = led(x, ways));
    for p in &mut e.parts {
        let Some(w) = p.run.as_mut().and_then(|r| r.walk.as_mut()) else { continue };
        if !p.stopped && dirs(&p.place).iter().any(|d| ways.spoils(d, w.ended)) {
            p.run = None;
            again = true;
        } else {
            w.fresh |= w.found.iter_mut().fold(false, |any, x| led(x, ways) | any);
        }
    }
    // Under its new name a folder that was read is no other one (and one that is read again is found there).
    let places = e.parts.iter_mut().map(|p| &mut p.place).chain(&mut e.missing);
    if places.fold(false, |any, p| lead(p, ways) | any) {
        e.settle();
    }
    again
}

fn lead(p: &mut Place, ways: &crate::follow::Ways) -> bool {
    let to: Vec<PathBuf> = dirs(p).iter().map(|d| ways.path(d).unwrap_or_else(|| d.clone())).collect();
    if to == dirs(p) {
        return false;
    }
    match p {
        Place::Drive(d, _) => to.into_iter().for_each(|n| *d = n),
        Place::Folders(..) => folders(to).into_iter().for_each(|n| *p = n),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::ops::{Fact, Report};

    fn hit(p: &Path) -> fm_index::win::service::Hit {
        fm_index::win::service::Hit { path: p.to_string_lossy().into_owned(), name: crate::shell::ops::name(p), is_dir: false, size: 1, mtime: 1, attrs: 0x20 }
    }

    /// The index answers: `hits`, and that it does not have `missing`.
    fn index_says(app: &mut App, hits: &[PathBuf], missing: &[Place]) {
        app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: u64::MAX, walk: None });
        let found = Found { hits: hits.iter().map(|p| hit(p)).collect(), total: hits.len(), covered: true };
        take(app, &mut Some(Reply { generation: u64::MAX, kind: Results::Index(found, Vec::new(), Default::default(), missing.to_vec()) }));
    }

    /// The button, and then what its threads would do, here: `read` with what they found is told as they do.
    fn press_and_begin(app: &mut App) -> Vec<(u64, Vec<PathBuf>, CancelToken)> {
        press(app);
        let mut v = Vec::new();
        for p in app.tab_mut().find.elsewhere.parts.iter_mut().filter(|p| p.run.is_none()) {
            let (token, generation) = (CancelToken::new(), next_gen());
            v.push((generation, dirs(&p.place).to_vec(), token.clone()));
            p.run = Some(Running { token, generation, walk: Some(Walk::default()) });
        }
        v
    }

    fn walk_all(app: &mut App, (generation, dirs, token): &(u64, Vec<PathBuf>, CancelToken)) {
        take(app, &mut Some(Reply { generation: *generation, kind: Results::Disks(crate::undo::disks_of(dirs.iter().map(|d| &**d))) }));
        let (q, mut told) = (parse_query(text_of(app.tab())), Vec::new());
        walk::run(dirs, &q, false, token, |v, p| { told.push((v, p.clone())); true });
        for (v, p) in told {
            take(app, &mut Some(Reply { generation: *generation, kind: Results::Walk(v, p) }));
        }
    }

    fn names_of(app: &App) -> Vec<&str> {
        app.tab().entries.iter().map(|e| e.name.as_str()).collect()
    }

    fn disk(tag: &str) -> (App, PathBuf) {
        let (mut app, d) = crate::panes::tests::real(tag);
        for (f, n) in [("usb", "faktura-usb.txt"), (r"card\sub", "faktura-karta.txt"), (r"c\web\node_modules", "faktura-modul.txt"), ("c", "faktura.txt")] {
            std::fs::create_dir_all(d.join(f)).unwrap();
            std::fs::write(d.join(f).join(n), "x").unwrap();
        }
        let t = app.tab_mut();
        t.loc = Loc::Search { text: "faktura".into(), scope: None };
        (t.entries, t.sel, t.by_rank) = (Vec::new(), crate::sel::Selection::new(0), false);
        app.relayout();
        (app, d)
    }

    #[test]
    fn what_the_index_lacks_is_said_and_read_when_asked() {
        let (mut app, d) = disk("find-rest");
        let (usb, card, web) = (d.join("usb"), d.join("card"), d.join(r"c\web\node_modules"));
        let missing = [Place::Drive(usb.clone(), false), Place::Drive(card.clone(), false), folders(vec![web.clone()]).unwrap()];
        // Nothing found: never without a word of what was not searched.
        index_says(&mut app, &[], &missing);
        assert_eq!(status(app.tab()).unwrap(), "Neprohledáno: usb, card, obsah složek node_modules");
        assert!(hint(app.tab()).unwrap().starts_with("Neprohledáno: usb, card, obsah složek node_modules.\n"));
        assert_eq!(pills(&app).last().unwrap().1, READ);
        index_says(&mut app, &[d.join(r"c\faktura.txt")], &missing);
        app.tab_mut().sel.select_only(0);
        // Each drive on a thread of its own, the folders of the index together.
        let runs = press_and_begin(&mut app);
        assert_eq!(runs.iter().map(|r| r.1.clone()).collect::<Vec<_>>(), [vec![usb.clone()], vec![card.clone()], vec![web]]);
        assert_eq!((button(app.tab()), walking(app.tab())), (Some("Zastavit"), true));
        walk_all(&mut app, &runs[1]);
        assert_eq!(names_of(&app), ["faktura.txt", "faktura-karta.txt"]);
        assert_eq!(app.tab().focused_name().as_deref(), Some("faktura.txt"), "the selection stays on its file");
        assert_eq!(status(app.tab()).unwrap(), "Prohledávám: usb, obsah složek node_modules… 2 složky");
        // The index goes on answering, and nothing of it is read or offered a second time.
        index_says(&mut app, &[d.join(r"c\faktura.txt"), d.join(r"card\sub\faktura-karta.txt")], &missing);
        assert_eq!(names_of(&app), ["faktura.txt", "faktura-karta.txt"], "each once");
        walk_all(&mut app, &runs[0]);
        walk_all(&mut app, &runs[2]);
        assert_eq!(names_of(&app).len(), 4);
        assert_eq!((button(app.tab()), status(app.tab()).unwrap()), (None, "Prohledáno i jinde: 4 složky".into()));
        // A stick that came meanwhile.
        index_says(&mut app, &[], &[missing.to_vec(), vec![Place::Drive(d.join("nova"), false)]].concat());
        assert_eq!((names_of(&app).len(), left_out(app.tab()).unwrap()), (3, "Neprohledáno: nova".into()));
        // Another text: all of it again, and only when asked.
        app.tab_mut().loc = Loc::Search { text: "faktur".into(), scope: None };
        run(&mut app);
        assert!(runs.iter().all(|r| r.2.is_cancelled()) && !walking(app.tab()));
        assert_eq!(left_out(app.tab()).unwrap(), "Neprohledáno: usb, card, obsah složek node_modules, nova");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn reading_elsewhere_stops_and_says_what_it_could_not_read() {
        let (mut app, d) = disk("find-rest-stop");
        let missing = [Place::Drive(d.join("usb"), false), Place::Drive(d.join("neni"), false)];
        index_says(&mut app, &[], &missing);
        let runs = press_and_begin(&mut app);
        walk_all(&mut app, &runs[1]);
        press(&mut app);
        assert!(runs[0].2.is_cancelled() && !walking(app.tab()));
        // Its last report comes too late.
        walk_all(&mut app, &(runs[0].0, runs[0].1.clone(), CancelToken::new()));
        assert_eq!((names_of(&app).len(), status(app.tab()).unwrap()), (0, "Neprohledáno celé: usb".into()));
        let again = press_and_begin(&mut app);
        assert_eq!(again.len(), 1);
        walk_all(&mut app, &again[0]);
        assert_eq!((names_of(&app), status(app.tab()).unwrap()), (vec!["faktura-usb.txt"], "Prohledáno i jinde: 1 složka, nejde přečíst: neni".into()));
        // F5 reads once more, and an ejected drive is read no more.
        ask_again(app.tab_mut());
        assert!(walking(app.tab()) || app.tab().find.elsewhere.going().count() == 2);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn read_all(app: &mut App) {
        let runs = press_and_begin(app);
        runs.iter().for_each(|r| walk_all(app, r));
    }

    /// `drive` stands for a drive with this disk in it.
    fn stick(drive: &Path, serial: u32) {
        let mut v = crate::undo::DISKS.lock().unwrap();
        v.retain(|d| d.0 != drive);
        v.push((drive.to_path_buf(), serial));
    }

    /// Its rows would be those of the next disk under that letter, and that one would count as searched.
    #[test]
    fn what_was_read_on_a_drive_goes_with_it() {
        let (mut app, d) = disk("find-rest-pulled");
        let (usb, web) = (d.join("usb"), d.join(r"c\web\node_modules"));
        let missing = [Place::Drive(usb.clone(), false), Place::Drive(d.join("card"), false), folders(vec![web]).unwrap()];
        index_says(&mut app, &[d.join(r"c\faktura.txt")], &missing);
        read_all(&mut app);
        assert_eq!((names_of(&app).len(), button(app.tab())), (4, None));
        // In a tab nobody sees as well.
        app.new_tab(Loc::Folder(d.join("a")));
        let k = app.tabs.iter().position(|t| matches!(t.loc, Loc::Search { .. })).unwrap();
        let cur = app.cur;
        crate::win::follow_drives_in(&mut app, |p| p.starts_with(&usb));
        let rows = |app: &App| app.tabs[k].entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!((rows(&app), app.cur), (["faktura.txt", "faktura-karta.txt", "faktura-modul.txt"].map(String::from).to_vec(), cur));
        assert_eq!(left_out(&app.tabs[k]).unwrap(), "Neprohledáno: usb");
        // A folder left out on that drive goes with it, those on the others stay.
        crate::win::follow_drives_in(&mut app, |p| p.starts_with(d.join("c")));
        assert_eq!(rows(&app), ["faktura.txt", "faktura-karta.txt"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A card reader keeps its letter whatever is in it.
    #[test]
    fn another_disk_under_the_same_letter_is_not_the_one_that_was_read() {
        let (mut app, d) = disk("find-rest-swap");
        let usb = d.join("usb");
        stick(&usb, 1);
        index_says(&mut app, &[], &[Place::Drive(usb.clone(), false), Place::Drive(d.join("card"), false)]);
        read_all(&mut app);
        app.tab_mut().sel.select_all();
        check_disks(&mut app);
        assert_eq!((names_of(&app).len(), button(app.tab())), (2, None), "the same disks");
        stick(&usb, 2);
        check_disks(&mut app);
        assert_eq!((names_of(&app), app.tab().sel.count(), left_out(app.tab()).as_deref()), (vec!["faktura-karta.txt"], 1, Some("Neprohledáno: usb")));
        // A search of that drive alone.
        let find = |app: &mut App| {
            app.tab_mut().loc = Loc::Search { text: "faktura".into(), scope: Some(d.join("usb")) };
            app.tab_mut().find.running = Some(Running { token: CancelToken::new(), generation: 7, walk: Some(Walk::default()) });
            walk_all(app, &(7, vec![d.join("usb")], CancelToken::new()));
        };
        find(&mut app);
        app.offscreen = false;
        check_disks(&mut app);
        assert_eq!(names_of(&app), ["faktura-usb.txt"]);
        stick(&usb, 3);
        check_disks(&mut app);
        assert!(names_of(&app).is_empty());
        app.offscreen = true;
        find(&mut app);
        app.offscreen = false;
        crate::win::follow_drives_in(&mut app, |p| p.starts_with(&usb));
        assert!(names_of(&app).is_empty());
        crate::undo::DISKS.lock().unwrap().retain(|x| x.0 != usb);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What was read is a copy nobody keeps up to date: not beside the index, once that has the drive.
    #[test]
    fn a_drive_the_index_has_by_now_is_the_index_s() {
        let (mut app, d) = disk("find-rest-ready");
        index_says(&mut app, &[], &[Place::Drive(d.join("c"), true)]);
        read_all(&mut app);
        assert_eq!(names_of(&app).len(), 2);
        index_says(&mut app, &[d.join(r"c\faktura 1.txt")], &[]);
        assert_eq!((names_of(&app), status(app.tab())), (vec!["faktura 1.txt"], None));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_share_that_is_a_drive_too_is_read_once() {
        let shares = [r"\\nas\Data".to_string()];
        assert_eq!([r"\\NAS\data", r"\\nas\data\faktury", r"\\nas\data2", r"\\nas"].map(|p| connected(Path::new(p), &shares)), [true, true, false, false]);
    }

    #[test]
    fn a_folder_that_was_read_is_not_read_again_under_its_new_name() {
        let (mut app, d) = disk("find-rest-renamed");
        let at = |web: &str| [folders(vec![d.join("c").join(web).join("node_modules")]).unwrap()];
        index_says(&mut app, &[], &at("web"));
        read_all(&mut app);
        std::fs::rename(d.join(r"c\web"), d.join(r"c\web2")).unwrap();
        crate::follow::done(Some(&mut app), &Report::of(&[Fact::Moved(d.join(r"c\web"), d.join(r"c\web2"))]));
        index_says(&mut app, &[], &at("web2"));
        assert_eq!((names_of(&app), button(app.tab())), (vec!["faktura-modul.txt"], None));
        // Two places that lead to one: each file once all the same.
        let twice = [Place::Drive(d.join("usb"), false), Place::Drive(d.join("usb"), false)];
        index_says(&mut app, &[], &[at("web2").to_vec(), twice.to_vec()].concat());
        read_all(&mut app);
        assert_eq!(names_of(&app), ["faktura-modul.txt", "faktura-usb.txt"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Minutes of reading, and the folder that was found: both are there after a look into it.
    #[test]
    fn what_was_read_waits_while_a_found_folder_is_open() {
        let (mut app, d) = disk("find-rest-back");
        std::fs::create_dir(d.join(r"usb\faktura 2")).unwrap();
        let missing = [Place::Drive(d.join("usb"), false), Place::Drive(d.join("card"), false)];
        let hits = [d.join(r"c\faktura.txt")];
        index_says(&mut app, &hits, &missing);
        let runs = press_and_begin(&mut app);
        walk_all(&mut app, &runs[0]);
        // (A window: what is not in it is listed later.)
        app.offscreen = false;
        let look = |app: &mut App| {
            let k = app.tab().entries.iter().position(|e| e.name == "faktura 2").unwrap();
            app.tab_mut().sel.select_only(k);
            app.go(Loc::Folder(d.join(r"usb\faktura 2")));
        };
        look(&mut app);
        assert!(!runs[1].2.is_cancelled(), "it is read on");
        let (rows, q) = (app.tab().entries.len(), parse_query("faktura"));
        walk::run(&runs[1].1, &q, false, &runs[1].2, |v, p| {
            take(&mut app, &mut Some(Reply { generation: runs[1].0, kind: Results::Walk(v, p.clone()) }));
            true
        });
        assert_eq!(app.tab().entries.len(), rows, "the open folder keeps its rows");
        // Deleted meanwhile, and F5 is about the folder that is open.
        std::fs::remove_file(d.join(r"card\sub\faktura-karta.txt")).unwrap();
        ask_again(app.tab_mut());
        app.back();
        index_says(&mut app, &hits, &missing);
        let mut names = names_of(&app);
        names.sort();
        assert_eq!((names, app.tab().focused_name().as_deref(), button(app.tab())), (vec!["faktura 2", "faktura-usb.txt", "faktura.txt"], Some("faktura 2"), None));
        // Another search is about something else.
        look(&mut app);
        typed(&mut app, "x");
        assert!(!app.tab().find.elsewhere.read());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// No index tells of what comes to a place that was read.
    #[test]
    fn what_comes_to_a_place_that_was_read_is_listed_too() {
        let (mut app, d) = disk("find-rest-came");
        index_says(&mut app, &[], &[Place::Drive(d.join("usb"), false), folders(vec![d.join(r"c\web\node_modules")]).unwrap()]);
        read_all(&mut app);
        let all = names_of(&app).into_iter().map(String::from).collect::<Vec<_>>();
        let hit = d.join(r"c\web\node_modules\faktura-modul.txt");
        let k = app.tab().entries.iter().position(|e| e.full.as_ref() == Some(&hit)).unwrap();
        app.tab_mut().sel.select_only(k);
        // Into the Bin and out of it.
        std::fs::remove_file(&hit).unwrap();
        after_operation(&mut app);
        assert_eq!(names_of(&app), ["faktura-usb.txt"]);
        std::fs::write(&hit, "x").unwrap();
        let was = chosen(app.tab());
        crate::undo::select_back(Some(&mut app), &Report::of(&[Fact::Moved(d.join("bin"), hit.clone())]), std::time::Instant::now(), was);
        came(&mut app, std::slice::from_ref(&hit));
        assert_eq!((names_of(&app), app.tab().selected_paths()), (all.iter().map(|s| &**s).collect(), vec![hit]));
        // A folder with what is in it. Not what does not match, is hidden or lies elsewhere.
        std::fs::create_dir(d.join(r"usb\nova")).unwrap();
        for f in [r"usb\nova\faktura-2.txt", r"usb\jine.txt", r"b\faktura-b.txt"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        came(&mut app, &[d.join(r"usb\nova"), d.join(r"usb\nova\faktura-2.txt"), d.join(r"usb\jine.txt"), d.join(r"b\faktura-b.txt")]);
        assert_eq!(names_of(&app).len(), 3);
        assert!(names_of(&app).contains(&"faktura-2.txt"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What was found on a drive goes with its file, and a folder that moves under a walk begins it anew.
    #[test]
    fn what_was_found_elsewhere_goes_along() {
        let (mut app, d) = disk("find-rest-follow");
        index_says(&mut app, &[], &[Place::Drive(d.join("card"), false)]);
        let runs = press_and_begin(&mut app);
        walk_all(&mut app, &runs[0]);
        let to = d.join(r"card\sub\faktura-2.txt");
        std::fs::rename(d.join(r"card\sub\faktura-karta.txt"), &to).unwrap();
        crate::follow::done(Some(&mut app), &Report::of(&[Fact::Moved(d.join(r"card\sub\faktura-karta.txt"), to)]));
        crate::undo::refresh(&mut app);
        assert_eq!(names_of(&app), ["faktura-2.txt"]);
        ask_again(app.tab_mut());
        let e = &mut app.tab_mut().find.elsewhere;
        let token = CancelToken::new();
        e.parts[0].run = Some(Running { token: token.clone(), generation: next_gen(), walk: Some(Walk::default()) });
        crate::follow::done(Some(&mut app), &Report { folders: [d.join(r"card\s2")].into(), ..Report::of(&[Fact::Moved(d.join(r"card\sub"), d.join(r"card\s2"))]) });
        assert!(token.is_cancelled(), "its way was through the old name");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The mixed places of a real computer, by what the service says.
    #[test]
    fn a_drive_without_a_whole_index_is_named_once() {
        assert_eq!(names(&[Place::Drive(r"Q:\".into(), true)]), fsys::display_name(Path::new(r"Q:\")));
        assert_eq!(folders(vec![r"C:\a\node_modules".into(), r"C:\b\Node_Modules".into(), r"C:\Windows\WinSxS".into()]).map(|p| names(&[p])).unwrap(), "obsah složek node_modules, WinSxS");
        assert_eq!(folders(Vec::new()), None);
    }
}
