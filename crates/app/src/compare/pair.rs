//! The comparison in a window: which two panes, its start and end, the marks of their rows, going
//! through both folders together, and the bar above each of the lists.
use super::*;
use crate::app::{App, Hit, Loc, Step, Tab, View};
use crate::fsys::SortKey;
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::groups::GroupKey;
use crate::panes;
use crate::search::thousands;
use crate::shell::{append, ops, sep, track};
use crate::theme::{Color, Mode, Theme};
use crate::viewstore::Look;

/// What a compared tab knows. Until the comparison ends it shows as a list with a column of marks.
pub struct Part {
    pub side: usize,
    /// How the place looks without the comparison; nothing else is remembered about it.
    pub plain: Look,
    /// Where its list was, as long as the tab is in the folder it began in.
    scroll: Option<f32>,
    root: PathBuf,
    found: Arc<Mutex<Found>>,
    pub marks: Arc<Marks>,
    /// The folder is not as the walk saw it, going by the list that was loaded then.
    changed: (Option<Instant>, bool),
}

/// The two panes of a window that are compared. Dropped, it ends the walk.
pub struct Pair {
    roots: [PathBuf; 2],
    tabs: [u64; 2],
    /// The folders both panes are in, as far as one was sent after the other.
    at: [PathBuf; 2],
    /// Whose finds are shown, and the one that will take its place once it is over.
    walk: Walk,
    next: Option<Walk>,
    /// When the newest of the two began.
    since: Instant,
    state: State,
    counts: [Counts; 2],
    /// Something changed while fm copied or the contents were read: the folders are walked again after it.
    due: bool,
    /// What a screen reader heard last.
    said: String,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    /// So many folders so far.
    Walking(usize),
    /// So many bytes of so many.
    Reading(u64, u64),
    Silent,
    /// The folder of this side is not there.
    Gone(usize),
    /// The drive goes away.
    Stopped,
    Much,
    Done,
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.halt();
    }
}

impl State {
    fn of(f: &Found) -> State {
        match f.reading {
            _ if f.much => State::Much,
            _ if f.gone.is_some() => State::Gone(f.gone.unwrap_or_default()),
            _ if f.done => State::Done,
            _ if f.silent => State::Silent,
            Some((done, all)) => State::Reading(done, all),
            None => State::Walking(f.dirs),
        }
    }
}

impl Pair {
    fn halt(&mut self) {
        self.walk.token.cancel();
        self.next.take().into_iter().for_each(|w| w.token.cancel());
    }

    /// The contents are being compared.
    fn reads(&self) -> bool {
        self.next.as_ref().is_some_and(|w| w.content)
    }

    /// fm copies differences into one of these folders or out of it, for this pair or another one, also in
    /// another window: the marks stand still until that is over.
    fn copying(&self) -> bool {
        copy::runs_in(&self.roots)
    }

    /// Everything is known and nothing is being done about it.
    fn ready(&self) -> bool {
        self.state == State::Done && self.next.is_none() && !self.copying()
    }

    /// What copying from `side` would take, once that is known. (An old number stays while the folders
    /// are walked again.)
    fn takes(&self, side: usize) -> usize {
        let known = self.state == State::Done || self.next.is_some();
        if known { self.counts[side].only + self.counts[side].newer } else { 0 }
    }
}

/// The folder `loc` under `root`.
fn rel(root: &Path, loc: &Loc) -> Option<PathBuf> {
    let mut p = loc.folder()?.components();
    root.components().all(|r| p.next().is_some_and(|c| low(&c.as_os_str().to_string_lossy()) == low(&r.as_os_str().to_string_lossy()))).then(|| p.as_path().to_path_buf())
}

impl Part {
    fn remark(&mut self, loc: &Loc) {
        let found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        self.marks = Arc::new(rel(&self.root, loc).map_or_else(Marks::default, |r| found.marks(&r, self.side)));
        self.changed = (None, false);
    }
}

/// A compared tab came to another place, which would look like `look` (viewstore.rs).
pub fn placed(t: &mut Tab, look: Look) {
    if let Some(c) = &mut t.compare {
        (c.plain, c.scroll) = (look, None);
        c.remark(&t.loc);
    }
}

/// The folder as it was listed, with what a filter hides.
fn listed(t: &Tab) -> &[Entry] {
    if t.find.filter.is_empty() { &t.entries } else { &t.find.all }
}

/// What the column says about `e`.
pub fn mark(t: &Tab, e: &Entry) -> Mark {
    t.compare.as_ref().map_or(Mark::Unknown, |c| c.marks.of(&e.name))
}

/// The marks a list is sorted by. New ones make no other order: they put it right themselves.
#[derive(Clone)]
pub struct By(Option<Arc<Marks>>);

impl PartialEq for By {
    fn eq(&self, _: &By) -> bool {
        true
    }
}

impl By {
    pub fn of(t: &Tab) -> By {
        By(t.compare.as_ref().map(|c| c.marks.clone()))
    }

    /// Puts a list sorted by name in the order of its marks.
    pub fn sort(&self, v: &mut [Entry], asc: bool) {
        let rank = |e: &Entry| self.0.as_ref().map_or(0, |m| m.of(&e.name).rank());
        v.sort_by_cached_key(|e| if asc { rank(e) } else { u64::MAX - rank(e) });
    }
}

// ---- start and end --------------------------------------------------------------------------------

pub const ONLY_LIST: &str = "Porovnané složky se zobrazují jen jako seznam.";
const ENDED: &str = "Porovnávání skončilo.";

/// „Porovnat panely“. One pair in a window: in another tab it begins anew there.
pub fn toggle(app: &mut App) {
    if app.tab().compare.is_some() { end(app) } else { start(app) }
}

pub fn start(app: &mut App) {
    if app.pick.is_some() {
        return;
    }
    let Some(k) = panes::other(app) else { return app.fail(panes::NO_OTHER) };
    let tabs = if app.tab().right { [k, app.cur] } else { [app.cur, k] };
    let [Some(l), Some(r)] = tabs.map(|k| app.tabs[k].loc.folder().map(Path::to_path_buf)) else { return app.fail("Porovnat jdou jen dvě složky.") };
    if let Some(why) = refusal(&l, &r) {
        return app.fail(why);
    }
    crate::win::end_rename(app);
    if app.compare.take().is_some() {
        undress(app, NOBODY);
    }
    let roots = [l, r];
    let walk = Walk::new(roots.clone());
    for (side, k) in tabs.into_iter().enumerate() {
        let t = &mut app.tabs[k];
        if t.view == View::Columns {
            t.chain = crate::views::left_dirs(t);
        }
        t.compare = Some(Box::new(Part { side, plain: Look::of(t), scroll: Some(t.scroll), root: roots[side].clone(), found: walk.found.clone(), marks: Default::default(), changed: (None, false) }));
        (t.view, t.group, t.group_asc, t.cols) = (View::List, GroupKey::None, None, Vec::new());
        (t.scroll, t.scroll_x) = (0.0, 0.0);
    }
    app.compare = Some(Box::new(Pair { roots, tabs: tabs.map(|k| app.tabs[k].id), at: Default::default(), walk: walk.clone(), next: None, since: Instant::now(), state: State::Walking(0), counts: Default::default(), due: false, said: String::new() }));
    relist(app, &tabs);
    let Some(p) = app.compare.as_mut().filter(|p| p.copying()) else { return run(app, walk) };
    // What a copy has only half done is no difference.
    p.due = true;
}

/// The menu of two selected folders: the first opens here, the second in the other pane.
pub fn two(app: &mut App, [a, b]: [PathBuf; 2]) {
    if let Some(why) = refusal(&a, &b) {
        return app.fail(why);
    }
    let there = Loc::Folder(b);
    app.go(Loc::Folder(a));
    panes::open(app, there.clone());
    // Without room for two panes it says so itself.
    if panes::other(app).is_some_and(|k| app.tabs[k].loc == there) {
        start(app);
    }
}

pub fn end(app: &mut App) {
    if app.compare.take().is_some() {
        undress(app, NOBODY);
        app.note(ENDED);
    }
}

/// No tab has this number.
const NOBODY: [u64; 2] = [0; 2];

/// The tabs but those of `pair` look as they would without a comparison.
fn undress(app: &mut App, pair: [u64; 2]) {
    let mut was = Vec::new();
    for (k, t) in app.tabs.iter_mut().enumerate().filter(|t| !pair.contains(&t.1.id)) {
        let Some(c) = t.compare.take() else { continue };
        c.plain.put(t);
        (t.scroll, t.scroll_x) = (c.scroll.unwrap_or(t.scroll), 0.0);
        was.push(k);
    }
    relist(app, &was);
}

/// The look of these tabs changed.
fn relist(app: &mut App, tabs: &[usize]) {
    app.relayout();
    let shown: Vec<usize> = panes::shown(app).collect();
    for &k in tabs {
        if !shown.contains(&k) {
            app.tabs[k].stale = true;
            continue;
        }
        panes::with_pane(app, k, |a| {
            crate::views::reset_columns(a);
            a.reload(None);
        });
    }
    app.invalidate();
}

// ---- the walk's news ------------------------------------------------------------------------------

/// The way back for news, there again once the last ones were shown.
type Way = Arc<Mutex<Option<crate::bg::Reply<()>>>>;

fn run(app: &mut App, walk: Walk) {
    let (way, found) = (Way::default(), walk.found.clone());
    arm(app, &way, &found);
    let tell = move || {
        if let Some(r) = way.lock().unwrap().take() {
            r.send(());
        }
    };
    crate::bg::run(app, move || walk.run(tell), move |app, ()| arrived(app, &found));
}

fn arm(app: &App, way: &Way, found: &Arc<Mutex<Found>>) {
    // Without a message loop only the end of the walk comes back.
    if app.offscreen || crate::win::hub().is_invalid() {
        return;
    }
    let (w, f) = (way.clone(), found.clone());
    let reply = crate::bg::reply(app, move |app, ()| {
        arrived(app, &f);
        arm(app, &w, &f);
    });
    *way.lock().unwrap() = Some(reply);
}

fn arrived(app: &mut App, found: &Arc<Mutex<Found>>) {
    let Some(p) = &mut app.compare else { return };
    // Only the newest walk counts.
    if p.state == State::Stopped || !Arc::ptr_eq(&p.next.as_ref().unwrap_or(&p.walk).found, found) {
        return;
    }
    let (done, refused) = {
        let f = found.lock().unwrap_or_else(|e| e.into_inner());
        p.state = State::of(&f);
        if f.done || p.next.is_none() {
            p.counts = [f.counts(LEFT), f.counts(RIGHT)];
        }
        (f.done, f.refused)
    };
    if let Some(why) = refused {
        end(app);
        return app.fail(why);
    }
    // The old marks stay until the new ones are whole.
    if !done && p.next.is_some() {
        return app.invalidate();
    }
    if let Some(w) = p.next.take() {
        p.walk = w;
    }
    let (ids, due, read) = (p.tabs, p.due && done, p.walk.content);
    for t in app.tabs.iter_mut().filter(|t| ids.contains(&t.id)) {
        let Some(c) = &mut t.compare else { continue };
        c.found = found.clone();
        c.remark(&t.loc);
        // Sorting a big folder every second would be felt.
        t.resort_pending |= t.sort == SortKey::Compare && (done || t.entries.len() < crate::listsort::BIG);
    }
    let folders_first = app.prefs.folders_first;
    panes::each_shown(app, |a| {
        let t = a.tab_mut();
        // The walk may be newer than the list.
        if done && !t.loading && t.compare.as_ref().is_some_and(|c| c.marks.changed(listed(t))) {
            a.reload(None);
        } else if std::mem::take(&mut t.resort_pending) {
            t.resort(folders_first);
        }
    });
    if done && app.tab().compare.is_some() {
        // Not after every rename again.
        let text = text(app);
        if let Some(p) = app.compare.as_mut().filter(|p| read || p.said != text) {
            p.said = text.clone();
            crate::uia::say(app.hwnd, &text);
        }
    }
    app.invalidate();
    if due {
        again(app);
    }
}

/// F5, and after every operation: everything is compared anew. What is shown stays until then.
pub fn again(app: &mut App) {
    let Some(p) = &mut app.compare else { return };
    // The end of the copy comes here too, and long reading is not begun anew.
    p.due = p.copying() || p.reads();
    if !p.due {
        walk(app, false);
    }
}

fn walk(app: &mut App, content: bool) {
    let Some(p) = &mut app.compare else { return };
    p.halt();
    let w = p.walk.anew(content);
    (p.next, p.since, p.state) = (Some(w.clone()), Instant::now(), State::Walking(0));
    run(app, w);
    app.invalidate();
}

/// „Porovnat obsah“: files of one size are read to the end.
pub fn read(app: &mut App) {
    match &app.compare {
        Some(p) if p.ready() => walk(app, true),
        Some(_) => app.note("Počkejte, až porovnávání skončí."),
        None => {}
    }
}

/// „Zastavit“: what was known before the reading stays.
fn stop(app: &mut App) {
    let Some(p) = app.compare.as_mut().filter(|p| p.reads()) else { return };
    p.next.take().into_iter().for_each(|w| w.token.cancel());
    p.state = State::of(&p.walk.found());
    app.invalidate();
    if app.compare.as_ref().is_some_and(|p| p.due) {
        again(app);
    }
}

/// The drive `root` is about to be removed: nothing here holds it any more.
pub fn leave_drive(app: &mut App, root: &str) {
    leave(app, |r| crate::links::on(r, root));
}

/// The same for any drive that `left`.
pub fn leave(app: &mut App, left: impl Fn(&Path) -> bool) {
    if let Some(p) = app.compare.as_mut().filter(|p| p.roots.iter().any(|r| left(r))) {
        p.halt();
        p.state = State::Stopped;
    }
}

/// fm renamed or moved a compared folder (follow.rs): the comparison goes along, as its panes do. One that
/// was merged into another is that one now, and [`follow`] ends there.
pub fn moved(app: &mut App, ways: &crate::follow::Ways) {
    let Some(p) = &mut app.compare else { return };
    let to = p.roots.each_ref().map(|r| ways.to(r));
    if to.iter().all(Option::is_none) || to.iter().flatten().any(|t| t.1) {
        return;
    }
    for (root, (to, _)) in p.roots.iter_mut().zip(to).filter_map(|(r, t)| Some((r, t?))) {
        *root = to;
    }
    p.walk.roots = p.roots.clone();
    for c in app.tabs.iter_mut().filter(|t| p.tabs.contains(&t.id)).filter_map(|t| t.compare.as_mut()) {
        c.root = p.roots[c.side].clone();
    }
    // (Without the contents the operation has it walked again, `again`.)
    if p.reads() {
        walk(app, true);
    }
}

// ---- going through both folders together ----------------------------------------------------------

/// Before every painting (panes::catch_up), never inside a pane: a pane that went to another folder
/// of the pair takes the other one along, and the comparison ends when one of them left.
pub fn follow(app: &mut App) {
    if app.guest || app.busy() {
        return;
    }
    // A tab that came from another window is out of its pair.
    let pair = app.compare.as_ref().map_or(NOBODY, |p| p.tabs);
    if app.tabs.iter().any(|t| t.compare.is_some() && !pair.contains(&t.id)) {
        undress(app, pair);
    }
    let Some(p) = &app.compare else { return };
    let tabs = p.tabs.map(|id| app.tabs.iter().position(|t| t.id == id));
    let together = matches!(tabs, [Some(l), Some(r)] if r == l + 1 && app.tabs[r].right);
    let place = |s: usize| rel(&p.roots[s], &app.tabs[tabs[s]?].loc).filter(|_| together);
    let (Some(l), Some(r)) = (place(LEFT), place(RIGHT)) else { return end(app) };
    // A folder went away since then, or is back: nothing is right any more.
    let news = app.tabs.iter().any(|t| {
        let away = t.compare.as_ref().filter(|_| !t.loading && t.loaded_at > Some(p.since)).map(|c| (c.side, t.error.is_some()));
        away.is_some_and(|(side, away)| if away { p.state == State::Done } else { p.state == State::Gone(side) })
    });
    for t in app.tabs.iter_mut() {
        if let Some(c) = t.compare.as_mut().filter(|c| c.changed.0 != t.loaded_at && !t.loading) {
            // (`listed`, but the marks are borrowed.)
            let list = if t.find.filter.is_empty() { &t.entries } else { &t.find.all };
            c.changed = (t.loaded_at, t.error.is_none() && c.marks.changed(list));
        }
    }
    if news {
        again(app);
    }
    if !panes::both(app) || panes::other(app).is_none_or(|k| app.tabs[k].compare.is_none()) {
        return;
    }
    let Some(p) = &mut app.compare else { return };
    let now = [l, r];
    let moved = [LEFT, RIGHT].map(|s| key(&now[s]) != key(&p.at[s]));
    p.at = now;
    if moved[LEFT] != moved[RIGHT] && key(&p.at[LEFT]) != key(&p.at[RIGHT]) {
        let side = moved[LEFT] as usize;
        let to = p.at[1 - side].clone();
        lead(app, side, to);
    }
}

/// `rel` under `root` as the disk names it; None when it is not there, or behind a link.
fn real(root: &Path, rel: &Path) -> Option<PathBuf> {
    rel.components().try_fold(root.to_path_buf(), |dir, c| {
        let p = dir.join(c);
        fsys::entry_of(&p).filter(|e| e.is_dir && !crate::walk::is_link(&dir, e))?;
        Some(dir.join(real_name(&p)?))
    })
}

/// The pane of `side` goes to `to` as well, when it has such a folder.
fn lead(app: &mut App, side: usize, to: PathBuf) {
    let Some(p) = &app.compare else { return };
    let (root, id, from) = (p.roots[side].clone(), p.tabs[side], p.at[side].clone());
    if fsys::hung(&root) {
        return;
    }
    let rel = to.clone();
    crate::bg::run(app, move || real(&root, &rel), move |app, there| led(app, side, id, from, to, there));
}

/// The folder for the pane of `side` (tab `id`) was looked for, from `from`.
fn led(app: &mut App, side: usize, id: u64, from: PathBuf, to: PathBuf, there: Option<PathBuf>) {
    // One of them may have gone on meanwhile.
    let shown = panes::shown(app).find(|&k| app.tabs[k].id == id);
    let still = app.compare.as_mut().filter(|p| p.tabs[side] == id && p.at[side] == from && p.at[1 - side] == to);
    let (Some(dir), Some(p)) = (there, still) else { return };
    let Some(k) = shown else {
        // Its tab is not in view: `follow` sends it there once it is.
        p.at[1 - side] = from;
        return;
    };
    // Coming there is no news that would send the first one anywhere.
    p.at[side] = to;
    panes::with_pane(app, k, |a| step(a, Loc::Folder(dir)));
    app.invalidate();
}

/// Back and Forward stay the same in both panes: a step the history has is taken, not added.
fn step(app: &mut App, loc: Loc) {
    let t = app.tab();
    let is = |s: Option<&Step>| s.is_some_and(|s| s.loc == loc);
    if is(t.hist.entries_back().next()) {
        app.back();
    } else if is(t.hist.entries_fwd().next()) {
        app.forward();
    } else {
        let here = t.loc.folder().filter(|p| crate::fsys::parent(p).as_deref() == loc.folder()).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
        app.go_select(loc, here);
    }
}

// ---- commands -------------------------------------------------------------------------------------

/// „Vybrat rozdíly“ in the pane in use.
pub fn pick(app: &mut App) {
    let t = app.tab();
    let v: Vec<usize> = (0..t.entries.len()).filter(|&i| mark(t, &t.entries[i]).differs()).collect();
    if t.compare.is_none() || v.is_empty() {
        return app.note("V této složce není žádný rozdíl.");
    }
    app.tab_mut().sel.set_many(v, &[]);
    app.deselect_folded();
    app.reveal_focus();
    app.invalidate();
}

/// The button of the pane in use: copies what is missing on the other side or newer here.
fn send(app: &mut App) {
    let Some((p, side)) = of_tab(app) else { return };
    if !p.ready() || p.takes(side) == 0 {
        return;
    }
    let plan = p.walk.found().plan(side);
    let (head, text) = question(side, &plan);
    crate::win::end_rename(app);
    if ops::task_dialog(app.hwnd, &head, &text, &[(100, ops::COPY)], windows::core::PCWSTR::null()) == 100 {
        copy(app, side, plan);
    }
}

fn copy(app: &mut App, side: usize, plan: Vec<Diff>) {
    let Some(p) = &app.compare else { return };
    // (The walk that follows every operation shows what came of it.)
    copy::start(app, p.roots.clone(), side, plan);
    app.invalidate();
}

/// „Kopírovat doprava 12 chybějících a 3 novější položky (1,2 GB)?“, and what else happens.
fn question(side: usize, plan: &[Diff]) -> (String, String) {
    let missing = plan.iter().filter(|d| matches!(d.kind, Kind::Only(_))).count();
    let newer = plan.len() - missing;
    let some = |n: usize, few: &str, many: &str| (n > 0).then(|| format!("{} {}", thousands(n), if n < 5 { few } else { many }));
    let what: Vec<String> = [some(missing, "chybějící", "chybějících"), some(newer, "novější", "novějších")].into_iter().flatten().collect();
    // The noun goes with the number next to it.
    let items = match if newer > 0 { newer } else { missing } {
        1 => "položku",
        2..=4 => "položky",
        _ => "položek",
    };
    let size = fsys::format_size(plan.iter().map(|d| d.size).sum());
    let head = format!("Kopírovat {} {} {items} ({size})?", if side == LEFT { "doprava" } else { "doleva" }, what.join(" a "));
    let old = match newer {
        0 => None,
        1 => Some("Starší verze se přesune do koše.".to_string()),
        _ => Some("Starší verze se přesunou do koše.".to_string()),
    };
    let cloud = match plan.iter().map(|d| d.online).sum::<usize>() {
        0 => None,
        1 => Some("1 soubor se nejdřív stáhne z cloudu.".to_string()),
        n @ 2..=4 => Some(format!("{n} soubory se nejdřív stáhnou z cloudu.")),
        n => Some(format!("{} souborů se nejdřív stáhne z cloudu.", thousands(n))),
    };
    let unknown = plan.iter().any(|d| d.cloud).then(|| "Některé složky jsou jen v cloudu: také se nejdřív stáhnou a v uvedené velikosti nejsou.".to_string());
    (head, old.into_iter().chain(cloud).chain(unknown).collect::<Vec<_>>().join(" "))
}

/// The menu of the bar.
fn menu(app: &mut App) {
    use crate::shell::{C_COMPARE, C_COMPARE_CONTENT, C_COMPARE_PICK, run_command};
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu};
    let Some(r) = app.scope_rects.borrow().last().copied() else { return };
    let ready = app.compare.as_ref().is_some_and(|p| p.ready());
    let pt = crate::win::to_screen(app, r.x, r.b() + 4.0);
    let cmd = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        append(m, C_COMPARE_PICK, "Vybrat rozdíly", false, true);
        append(m, C_COMPARE_CONTENT, "Porovnat obsah", false, ready);
        sep(m);
        append(m, C_COMPARE, "Ukončit porovnání\tShift+F2", false, true);
        let cmd = track(app, m, pt);
        let _ = DestroyMenu(m);
        cmd
    };
    run_command(app, cmd);
}

// ---- the bar --------------------------------------------------------------------------------------

/// What the bar of the pane in use says, the longest wording first.
fn texts(app: &App) -> Vec<String> {
    let Some((p, side)) = of_tab(app) else { return Vec::new() };
    match p.state {
        State::Stopped => vec!["Zastaveno, F5 porovná znovu".into()],
        State::Silent => vec!["Jednotka neodpovídá.".into()],
        State::Gone(s) => vec![format!("Složka {} neexistuje nebo byla přesunuta.", if s == LEFT { "vlevo" } else { "vpravo" }), "Složka neexistuje.".into()],
        State::Walking(_) if p.copying() => vec!["Porovná se po skončení kopírování".into(), "Čeká na kopírování".into()],
        State::Walking(n) => vec![format!("Porovnává se… {}", folders(n)), "Porovnává se…".into()],
        State::Reading(done, all) => vec![format!("Porovnává se obsah: {}", amount(done, all)), "Porovnává se obsah…".into()],
        State::Much => vec!["Rozdílů je příliš mnoho. Porovnejte jednotlivé podsložky.".into(), "Rozdílů je příliš mnoho.".into()],
        State::Done => {
            let all = summary(&p.counts[side], app.prefs.show_hidden);
            // While fm itself changes files, the folders are compared again afterwards anyway.
            if !app.tabs.iter().any(|t| t.compare.as_ref().is_some_and(|c| c.changed.1)) || crate::progress::running() {
                return vec![all];
            }
            vec![format!("{all} · změněno, F5 porovná znovu"), "Změněno, F5 porovná znovu".into()]
        }
    }
}

/// The whole of it: for tooltips and screen readers.
pub fn text(app: &App) -> String {
    texts(app).into_iter().next().unwrap_or_default()
}

/// „2,1 z 8,4 GB“
fn amount(done: u64, all: u64) -> String {
    let (unit, by) = match all {
        ..0x10_0000 => ("kB", 10),
        ..0x4000_0000 => ("MB", 20),
        _ => ("GB", 30),
    };
    let of = |n: u64| fsys::decimal(format!("{:.1}", n as f64 / (1u64 << by) as f64));
    format!("{} z {} {unit}", of(done), of(all))
}

fn folders(n: usize) -> String {
    format!("{} {}", thousands(n), match n {
        1 => "složka",
        2..=4 => "složky",
        _ => "složek",
    })
}

/// „Jen tady 12, novější 3, jiné 1“.
fn summary(c: &Counts, shows_hidden: bool) -> String {
    if c.all + c.unsure == 0 {
        return "Složky jsou stejné".into();
    }
    let mut v: Vec<String> = [("jen tady", c.only), ("novější", c.newer), ("jiné", c.other)].into_iter().filter(|x| x.1 > 0).map(|(s, n)| format!("{s} {}", thousands(n))).collect();
    if v.is_empty() {
        v.push(if c.all == 0 { "žádný rozdíl" } else { "nic navíc ani novějšího" }.into());
    }
    if c.unsure > 0 {
        v.push(format!("neporovnáno {}", thousands(c.unsure)));
    }
    if c.unseen(shows_hidden) > 0 {
        v.push(format!("{} ve skrytých", differences(c.unseen(shows_hidden))));
    }
    let s = v.join(", ");
    let first = s.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    first + &s[s.chars().next().map_or(0, char::len_utf8)..]
}

/// The pair that the pane in use belongs to, and its side. (A tab that has just come from another window
/// is still dressed for another one.)
fn of_tab(app: &App) -> Option<(&Pair, usize)> {
    let (p, side) = (app.compare.as_deref()?, app.tab().compare.as_ref()?.side);
    (p.tabs[side] == app.tab().id).then_some((p, side))
}

/// How the button reads in full and where there is little room, and whether it does something now.
fn button(app: &App) -> Option<([String; 2], bool)> {
    let (p, side) = of_tab(app)?;
    if p.reads() {
        return Some((["Zastavit".into(), "Zastavit".into()], true));
    }
    let n = p.takes(side);
    let count = if n > 0 { format!(" ({})", thousands(n)) } else { String::new() };
    let way = if side == LEFT { ["Kopírovat doprava", "Doprava"] } else { ["Kopírovat doleva", "Doleva"] };
    Some((way.map(|s| format!("{s}{count}")), n > 0 && p.ready()))
}

/// The buttons: how they read, whether they do something now. The last one is the menu.
pub fn labels(app: &App) -> Vec<(String, bool)> {
    button(app).map(|([s, _], on)| (s, on)).into_iter().chain([(MORE.into(), true)]).collect()
}

const MORE: &str = "Další možnosti porovnání";

pub fn tip(app: &App, k: usize) -> Option<String> {
    let (name, _) = labels(app).into_iter().nth(k)?;
    Some(if name == MORE { name } else { format!("{name}\n{}", text(app)) })
}

pub fn click(app: &mut App, k: usize) {
    match k {
        0 if app.compare.as_ref().is_some_and(|p| p.reads()) => stop(app),
        0 => send(app),
        _ => menu(app),
    }
}

/// The signs stand under one another, and so do the words, also where there is no sign.
const SIGN: f32 = 16.0;

/// How wide a row's mark is.
pub fn width(t: &Tab, e: &Entry, measure: impl Fn(&str, Font) -> f32) -> f32 {
    let s = mark(t, e).text();
    SIGN + measure(s.split_once(' ').map_or(&*s, |s| s.1), Font::Body)
}

/// A row's mark; `quiet` is the ink of what is the same.
pub fn cell(app: &App, c: &mut Canvas, e: &Entry, r: Rect, ink: Color, quiet: Color) {
    let m = mark(app.tab(), e);
    let r = r.inset(8.0, 0.0);
    let (at, room) = (Rect::new(r.x, r.y, SIGN, r.h), Rect::new(r.x + SIGN, r.y, r.w - SIGN, r.h));
    let s = m.text();
    let (sign, word) = s.split_once(' ').unwrap_or(("", &s));
    let mut word = word.to_string();
    // In the narrowest window the column reaches a little past the pane.
    if let Mark::Inside(n) = m
        && c.measure(&word, Font::Body) > room.w.min(app.lay.body.r() - 8.0 - room.x)
    {
        word = format!("uvnitř {}", thousands(n));
    }
    let ink = if m == Mark::Same { quiet } else { ink };
    c.text(sign, at, Font::Body, ink, Align::Start);
    c.text(&word, room, Font::Body, ink, Align::Start);
}

/// Where the parts of the bar are.
#[derive(Default, Debug, PartialEq)]
struct Laid {
    button: Rect,
    /// It has its short name.
    short: bool,
    more: Rect,
    /// Which wording fits, and where.
    text: Option<(usize, Rect)>,
}

/// `button`: how wide its long and its short name are; `on`: it can be pressed. The text goes first
/// where there is no room for both, but beside a button that does nothing now it says why, so that
/// one gets shorter first.
fn lay(bar: Rect, button: [f32; 2], texts: &[f32], on: bool) -> Laid {
    const MORE: f32 = 32.0;
    let bare = |k: usize| 16.0 + button[k] + 24.0 + 8.0 + MORE + 16.0;
    let with = |k: usize| texts.iter().position(|w| bare(k) + 16.0 + w + 1.0 <= bar.w).map(|i| (k, Some(i)));
    let alone = || Some(((bare(0) > bar.w) as usize, None));
    let (k, text) = with(0).or_else(|| if on { alone() } else { with(1).or_else(alone) }).unwrap_or_default();
    let (edge, gap, pad) = if bare(k) <= bar.w { (16.0, 8.0, 24.0) } else { (8.0, 6.0, 12.0) };
    let (y, h) = (bar.cy() - 12.0, 24.0);
    let button = Rect::new(bar.x + edge, y, (button[k] + pad).min(bar.w - 2.0 * edge - gap - MORE), h);
    let more = Rect::new(button.r() + gap, y, MORE, h);
    let room = Rect::new(more.r() + edge, bar.y, bar.r() - more.r() - 2.0 * edge, bar.h);
    Laid { button, short: k == 1, more, text: text.map(|i| (i, room)) }
}

pub fn draw(app: &App, c: &mut Canvas, t: &Theme, bar: Rect) {
    let Some((names, on)) = button(app) else { return };
    let texts = texts(app);
    let l = lay(bar, [0, 1].map(|k| c.measure(&names[k], Font::Small)), &texts.iter().map(|s| c.measure(s, Font::Caption)).collect::<Vec<_>>(), on);
    crate::placebar::draw_button(app, c, t, Hit::Scope(0), l.button, &names[l.short as usize], on);
    let h = Hit::Scope(1);
    crate::placebar::draw_button(app, c, t, h, l.more, "", true);
    let ink = if app.hover == h && t.mode == Mode::HighContrast { t.on_accent } else { t.ink };
    c.icon(crate::phosphor::Ico::DotsThree, crate::phosphor::Weight::Bold, l.more, 16.0, ink);
    if let Some((k, r)) = l.text {
        c.text(&texts[k], r, Font::Caption, t.ink3, Align::End);
    }
    *app.scope_rects.borrow_mut() = vec![l.button, l.more];
    c.hline(bar.x, bar.r(), bar.b() - 0.5, t.edge);
}

/// `--render --compare done|walk|read|hang|gone|much`: the two panes compared, in this state.
pub fn demo(app: &mut App, stage: &str) {
    start(app);
    let Some(p) = &mut app.compare else { return };
    match stage {
        "walk" => p.state = State::Walking(1240),
        "read" => (p.next, p.state) = (Some(p.walk.anew(true)), State::Reading(2_254_857_830, 9_019_431_321)),
        "hang" => p.state = State::Silent,
        "gone" => p.state = State::Gone(RIGHT),
        "much" => p.state = State::Much,
        _ => {}
    }
}

/// What a pane shows, for the dev step `compare?`.
pub fn dev(app: &App) -> String {
    let buttons: Vec<String> = labels(app).iter().map(|b| format!("[{}{}]", b.0, if b.1 { "" } else { " –" })).collect();
    let rows: Vec<String> = app.tab().entries.iter().take(12).map(|e| format!("{}: {}", e.name, mark(app.tab(), e).text())).collect();
    format!("compare {} | {} {} | {} | note {:?}\n", app.tab().loc.title(), buttons.join(" "), text(app), rows.join(" ; "), app.status_note.as_ref().map(|n| n.text.clone()))
}

#[cfg(test)]
#[path = "pair_tests.rs"]
mod tests;
