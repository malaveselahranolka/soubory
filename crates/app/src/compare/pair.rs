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
use crate::shell::{append, sep, track};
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
    state: State,
    counts: [Counts; 2],
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    /// So many folders so far.
    Walking(usize),
    Silent,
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

impl Pair {
    fn halt(&mut self) {
        self.walk.token.cancel();
        self.next.take().into_iter().for_each(|w| w.token.cancel());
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

/// „Porovnat panely“.
pub fn toggle(app: &mut App) {
    if app.compare.is_some() { end(app) } else { start(app) }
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
        undress(app);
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
    app.compare = Some(Box::new(Pair { roots, tabs: tabs.map(|k| app.tabs[k].id), at: Default::default(), walk: walk.clone(), next: None, state: State::Walking(0), counts: Default::default() }));
    relist(app, &tabs);
    run(app, walk);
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
        undress(app);
        app.note(ENDED);
    }
}

/// The tabs look as they would without a comparison.
fn undress(app: &mut App) {
    let mut was = Vec::new();
    for (k, t) in app.tabs.iter_mut().enumerate() {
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
        p.state = if f.much {
            State::Much
        } else if f.done {
            State::Done
        } else if f.silent {
            State::Silent
        } else {
            State::Walking(f.dirs)
        };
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
    let ids = p.tabs;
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
        if done && !t.loading && t.compare.as_ref().is_some_and(|c| c.marks.changed(&t.entries)) {
            a.reload(None);
        } else if std::mem::take(&mut t.resort_pending) {
            t.resort(folders_first);
        }
    });
    if done && app.tab().compare.is_some() {
        crate::uia::say(app.hwnd, &text(app));
    }
    app.invalidate();
}

/// F5, and after every operation: everything is compared anew. What is shown stays until then.
pub fn again(app: &mut App) {
    let Some(p) = &mut app.compare else { return };
    p.halt();
    let w = Walk::new(p.roots.clone());
    (p.next, p.state) = (Some(w.clone()), State::Walking(0));
    run(app, w);
    app.invalidate();
}

/// The drive `root` is about to be removed: nothing here holds it any more.
pub fn leave_drive(app: &mut App, root: &str) {
    if let Some(p) = app.compare.as_mut().filter(|p| p.roots.iter().any(|r| fsys::root_key(r).as_deref() == Some(root))) {
        p.halt();
        p.state = State::Stopped;
    }
}

// ---- going through both folders together ----------------------------------------------------------

/// Before every painting (panes::catch_up), never inside a pane: a pane that went to another folder
/// of the pair takes the other one along, and the comparison ends when one of them left.
pub fn follow(app: &mut App) {
    if app.guest || app.busy() {
        return;
    }
    let Some(p) = &app.compare else {
        // A tab that came from another window is out of its pair.
        if app.tabs.iter().any(|t| t.compare.is_some()) {
            undress(app);
        }
        return;
    };
    let tabs = p.tabs.map(|id| app.tabs.iter().position(|t| t.id == id));
    let together = matches!(tabs, [Some(l), Some(r)] if r == l + 1 && app.tabs[r].right);
    let place = |s: usize| rel(&p.roots[s], &app.tabs[tabs[s]?].loc).filter(|_| together);
    let (Some(l), Some(r)) = (place(LEFT), place(RIGHT)) else { return end(app) };
    for t in app.tabs.iter_mut() {
        if let Some(c) = t.compare.as_mut().filter(|c| c.changed.0 != t.loaded_at && !t.loading) {
            c.changed = (t.loaded_at, t.error.is_none() && c.marks.changed(&t.entries));
        }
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
        let e = fsys::entry_of(&dir.join(c)).filter(|e| e.is_dir && !crate::walk::is_link(&dir, e))?;
        Some(dir.join(&e.name))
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
    crate::bg::run(app, move || real(&root, &rel), move |app, there| {
        // One of them may have gone on meanwhile.
        let shown = panes::shown(app).find(|&k| app.tabs[k].id == id);
        let still = app.compare.as_mut().filter(|p| p.tabs[side] == id && p.at[side] == from && p.at[1 - side] == to);
        let (Some(dir), Some(k), Some(p)) = (there, shown, still) else { return };
        // Coming there is no news that would send the first one anywhere.
        p.at[side] = to;
        panes::with_pane(app, k, |a| step(a, Loc::Folder(dir)));
        app.invalidate();
    });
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
        let here = t.loc.folder().filter(|p| p.parent() == loc.folder()).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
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

/// The menu of the bar.
fn menu(app: &mut App) {
    use crate::shell::{C_COMPARE, C_COMPARE_PICK, run_command};
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu};
    let Some(r) = app.scope_rects.borrow().last().copied() else { return };
    let pt = crate::win::to_screen(app, r.x, r.b() + 4.0);
    let cmd = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        append(m, C_COMPARE_PICK, "Vybrat rozdíly", false, true);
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
    let (Some(p), Some(c)) = (&app.compare, &app.tab().compare) else { return Vec::new() };
    match p.state {
        State::Stopped => vec!["Zastaveno, F5 porovná znovu".into()],
        State::Silent => vec!["Jednotka neodpovídá.".into()],
        State::Walking(n) => vec![format!("Porovnává se… {}", folders(n)), "Porovnává se…".into()],
        State::Much => vec!["Rozdílů je příliš mnoho. Porovnejte jednotlivé podsložky.".into(), "Rozdílů je příliš mnoho.".into()],
        State::Done => {
            let all = summary(&p.counts[c.side], app.prefs.show_hidden);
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
    if c.hidden > 0 && !shows_hidden {
        v.push(format!("{} ve skrytých", differences(c.hidden)));
    }
    let s = v.join(", ");
    let first = s.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    first + &s[s.chars().next().map_or(0, char::len_utf8)..]
}

/// The buttons: how they read, whether they do something now. The last one is the menu.
pub fn labels(_app: &App) -> Vec<(String, bool)> {
    vec![(MORE.into(), true)]
}

const MORE: &str = "Další možnosti porovnání";

pub fn tip(app: &App, k: usize) -> Option<String> {
    let (name, _) = labels(app).into_iter().nth(k)?;
    Some(if name == MORE { name } else { format!("{name}\n{}", text(app)) })
}

pub fn click(app: &mut App, _k: usize) {
    menu(app);
}

/// A row's mark; `quiet` is the ink of what is the same.
pub fn cell(app: &App, c: &mut Canvas, e: &Entry, r: Rect, ink: Color, quiet: Color) {
    let m = mark(app.tab(), e);
    let r = r.inset(8.0, 0.0);
    let mut s = m.text();
    if let Mark::Inside(n) = m
        && c.measure(&s, Font::Body) > r.w
    {
        s = format!("≠ uvnitř {}", thousands(n));
    }
    c.text(&s, r, Font::Body, if m == Mark::Same { quiet } else { ink }, Align::Start);
}

/// Where the parts of the bar are.
#[derive(Default, Debug, PartialEq)]
struct Laid {
    more: Rect,
    /// Which wording fits, and where.
    text: Option<(usize, Rect)>,
}

fn lay(bar: Rect, texts: &[f32]) -> Laid {
    const EDGE: f32 = 16.0;
    let more = Rect::new(bar.x + EDGE, bar.cy() - 12.0, 32.0, 24.0);
    let room = Rect::new(more.r() + EDGE, bar.y, bar.r() - more.r() - 2.0 * EDGE, bar.h);
    Laid { more, text: texts.iter().position(|w| w + 1.0 <= room.w).map(|k| (k, room)) }
}

pub fn draw(app: &App, c: &mut Canvas, t: &Theme, bar: Rect) {
    let texts = texts(app);
    let l = lay(bar, &texts.iter().map(|s| c.measure(s, Font::Caption)).collect::<Vec<_>>());
    let h = Hit::Scope(0);
    crate::placebar::draw_button(app, c, t, h, l.more, "", true);
    let ink = if app.hover == h && t.mode == Mode::HighContrast { t.on_accent } else { t.ink };
    c.icon(crate::phosphor::Ico::DotsThree, crate::phosphor::Weight::Bold, l.more, 16.0, ink);
    if let Some((k, r)) = l.text {
        c.text(&texts[k], r, Font::Caption, t.ink3, Align::End);
    }
    *app.scope_rects.borrow_mut() = vec![l.more];
    c.hline(bar.x, bar.r(), bar.b() - 0.5, t.edge);
}

#[cfg(test)]
#[path = "pair_tests.rs"]
mod tests;
