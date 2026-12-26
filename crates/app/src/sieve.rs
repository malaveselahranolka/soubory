//! The filter in the list's column headers, as in Explorer's Podrobnosti: the arrow at a header's
//! right end opens a list of what the place holds in that column, with check boxes. Ticked values
//! of one column add up, columns narrow each other. It hides rows of the list on show and does
//! nothing else, so whatever works with `Tab::entries` (selection, counts, groups, commands) goes
//! by what is seen. Leaving the place drops it (viewstore::enter); going back in the history has it
//! as it was left (Step).
use crate::app::{App, Focus, Hit, Loc, Tab, View};
use crate::fsys::{self, Entry, SortKey as Col};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::media::Prop;
use crate::theme::Theme;
use fm_index::Query;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// A tab's filter.
#[derive(Default)]
pub struct Sieve {
    /// The ticked values of each filtered column, by their labels; no column without one.
    pub picks: Picks,
    /// The whole list, while anything is ticked. In its order; in the groups it had.
    all: Vec<Entry>,
    /// Names shown whatever is ticked: what was made or renamed under the filter.
    also: Vec<String>,
    /// Grows with every new list.
    rev: u64,
}

pub type Picks = Vec<(Col, Vec<String>)>;

/// The open list under a header.
pub struct Menu {
    tab: u64,
    loc: Loc,
    pub col: Col,
    /// The keyboard opened it.
    kb: bool,
    /// The first row on show.
    top: usize,
    rows: RefCell<((u64, u64), Rc<Vec<Row>>)>,
}

pub struct Row {
    pub label: String,
    /// How many items it stands for, among those the other columns let through.
    pub n: usize,
    pub on: bool,
}

// ---- what is in a column -----------------------------------------------------------------------

/// Last in its list: what has nothing in the column.
const LAST: i64 = i64::MAX;

/// Needed once for a whole list.
struct By {
    col: Col,
    dir: PathBuf,
    /// The filter menu of the search has the same classes (filters.rs).
    classes: Vec<(&'static str, Query)>,
}

impl By {
    fn new(t: &Tab, col: Col) -> By {
        let of = |v: &[(&'static str, &str)]| v.iter().map(|(l, q)| (*l, fm_index::parse_query(q))).collect();
        let classes = match col {
            Col::Modified | Col::Created | Col::Opened => of(crate::filters::DATES),
            Col::Media(p) if crate::media::is_date(p) => of(crate::filters::DATES),
            Col::Size => of(crate::filters::SIZES),
            _ => Vec::new(),
        };
        By { col, dir: t.dir(), classes }
    }

    fn date(&self, when: u64) -> Vec<(i64, String)> {
        if when == 0 {
            return vec![(LAST, "Bez data".into())];
        }
        let v = self.fitting(|q| q.matches("", String::new, 0, 0, when as i64));
        if v.is_empty() { vec![(LAST - 1, if when < now() { "Starší" } else { "Jindy" }.into())] } else { v }
    }

    fn fitting(&self, fits: impl Fn(&Query) -> bool) -> Vec<(i64, String)> {
        self.classes.iter().enumerate().filter(|(_, c)| fits(&c.1)).map(|(i, c)| (i as i64, c.0.to_string())).collect()
    }

    /// What `e` counts as: the place in the list and the label. (An item of today is one of this
    /// week, too.)
    fn of(&self, e: &Entry) -> Vec<(i64, String)> {
        let text = |s: String, none: &str| vec![if s.is_empty() { (LAST, none.to_string()) } else { (0, s) }];
        let path = || e.path_in(&self.dir);
        match self.col {
            Col::Name => {
                let (rank, label) = crate::groups::initial(e.label.as_ref().unwrap_or(&e.name));
                vec![(rank, label.into())]
            }
            Col::Modified => self.date(e.modified),
            Col::Created => self.date(e.created),
            Col::Opened => self.date(crate::facts::opened(&path())),
            Col::Media(p) if crate::media::is_date(p) => self.date(crate::media::number(&path(), e, p)),
            Col::Media(Prop::Length) => vec![crate::media::length_class(crate::media::number(&path(), e, Prop::Length))],
            Col::Media(p) => {
                let label = crate::media::label(&path(), e, p);
                match p {
                    _ if label.is_empty() => vec![(LAST, NONE.into())],
                    // Several authors: each is a value.
                    Prop::Win(_) if !crate::media::is_number(p) => label.split("; ").map(|l| (0, l.trim().to_string())).collect(),
                    _ if crate::media::is_number(p) => vec![((crate::media::number(&path(), e, p) >> 1) as i64, label)],
                    _ => vec![(0, label)],
                }
            }
            Col::Size if e.is_dir => vec![(-1, "Složky".into())],
            Col::Size => self.fitting(|q| q.matches("", String::new, 0, e.size, 0)),
            Col::Tags => {
                let m = crate::tags::mask(&path());
                let v: Vec<_> = (0..7).filter(|i| m & (1 << i) != 0).map(|i| (i as i64, crate::theme::TAGS[i].1.to_string())).collect();
                if v.is_empty() { vec![(LAST, "Bez štítku".into())] } else { v }
            }
            Col::Ext => text(crate::columns::text(e, Col::Ext), "Bez přípony"),
            c => text(crate::columns::text(e, c), NONE),
        }
    }
}

/// As the times of files are.
fn now() -> u64 {
    let t = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

/// What a file says nothing about.
pub const NONE: &str = "Neuvedeno";

/// Whether the column can be filtered here.
pub fn offered(t: &Tab, col: Col) -> bool {
    let place = matches!(t.loc, Loc::Folder(_) | Loc::Recents | Loc::Tag(_) | Loc::Shelf | Loc::Search { .. } | Loc::Shell { .. });
    place && t.compare.is_none() && !matches!(col, Col::Compare | Col::Ticked | Col::Advice | Col::Share | Col::Free)
}

// ---- the list and its filter -------------------------------------------------------------------

pub fn on(t: &Tab) -> bool {
    !t.sieve.picks.is_empty()
}

pub fn holds(t: &Tab, col: Col) -> bool {
    t.sieve.picks.iter().any(|p| p.0 == col)
}

/// All the place holds, what the filter hides as well.
pub fn whole(t: &Tab) -> &Vec<Entry> {
    if on(t) { &t.sieve.all } else { &t.entries }
}

/// Which of `v` the ticked values let through; `but` does not count.
fn passing(t: &Tab, v: &[Entry], but: Option<Col>) -> Vec<bool> {
    let by: Vec<(By, &Vec<String>)> = t.sieve.picks.iter().filter(|p| Some(p.0) != but).map(|p| (By::new(t, p.0), &p.1)).collect();
    v.iter().map(|e| by.iter().all(|(b, on)| b.of(e).iter().any(|c| on.contains(&c.1)))).collect()
}

/// The tab's list is a new one (`t.entries` is all of it): what is filtered out leaves it. Whoever
/// calls groups and selects anew.
pub fn narrow(t: &mut Tab) {
    t.sieve.rev += 1;
    if t.compare.is_some() || t.view == View::Columns {
        t.sieve.picks.clear();
    }
    t.sieve.all = Vec::new();
    if on(t) {
        let all = std::mem::take(&mut t.entries);
        let fits = passing(t, &all, None);
        t.entries = all.iter().zip(fits).filter(|(e, fits)| *fits || t.sieve.also.contains(&e.name)).map(|x| x.0.clone()).collect();
        t.sieve.all = all;
    }
}

/// Back to all of it, for `narrow` after something about the items or the filter has changed.
pub fn widen(t: &mut Tab) {
    if !t.sieve.all.is_empty() {
        t.entries = std::mem::take(&mut t.sieve.all);
        // Sizes of folders came for the rows on show.
        let dir = t.dir();
        crate::search::known_sizes(&mut t.entries, &dir);
    }
}

/// The item is to be seen whatever is ticked, once it is listed.
pub fn also(t: &mut Tab, name: &str) {
    if on(t) && !t.sieve.also.iter().any(|n| n == name) {
        t.sieve.also.push(name.to_string());
    }
}

/// Items just made in this folder (their names in lower case): the filter must not hide them.
pub fn show(app: &mut App, names: &std::collections::HashSet<String>) {
    let t = app.tab_mut();
    let hidden: Vec<String> = if on(t) { t.sieve.all.iter().filter(|e| names.contains(&e.name.to_lowercase()) && !t.entries.iter().any(|x| x.name == e.name)).map(|e| e.name.clone()).collect() } else { Vec::new() };
    if !hidden.is_empty() {
        t.sieve.also.extend(hidden);
        again(app);
    }
}

/// An item of the list was renamed in its row.
pub fn renamed(t: &mut Tab, old: &Entry, new: &Entry) {
    if let Some(e) = t.sieve.all.iter_mut().find(|e| e.name == old.name && e.full == old.full && e.shell == old.shell) {
        *e = new.clone();
    }
    also(t, &new.name);
}

/// The filter changed: the same list anew.
fn again(app: &mut App) {
    let folders_first = app.prefs.folders_first;
    let was = app.tab().sel.focus;
    app.tab_mut().refilter(folders_first);
    app.clamp_scroll();
    app.stay_near(was);
    if app.tab().sel.count() > 0 {
        app.reveal_focus();
    }
    crate::pick::clamp(app);
    app.relayout();
    app.invalidate();
}

/// Ticks these values of the column and no others.
pub fn set(app: &mut App, col: Col, values: Vec<String>) {
    crate::win::end_rename(app);
    let s = &mut app.tab_mut().sieve;
    s.also.clear();
    match s.picks.iter().position(|p| p.0 == col) {
        Some(k) if values.is_empty() => drop(s.picks.remove(k)),
        Some(k) => s.picks[k].1 = values,
        None if values.is_empty() => {}
        None => s.picks.push((col, values)),
    }
    again(app);
}

/// Columns have gone: a filter without a header to say so goes with its column.
pub fn headless(app: &mut App) {
    let gone = app.tab().sieve.picks.iter().map(|p| p.0).find(|c| crate::columns::shown(app).iter().all(|s| s.0 != *c));
    if let Some(c) = gone {
        set(app, c, Vec::new());
        headless(app);
    }
}

/// The whole filter off.
pub fn clear(app: &mut App) {
    let t = app.tab_mut();
    if on(t) {
        t.sieve.also.clear();
        t.sieve.picks.clear();
        if app.focus == Focus::Bar(Hit::SieveOff) {
            app.focus = Focus::Content;
        }
        again(app);
    }
}

/// The filter in words, a line for each column.
pub fn words(t: &Tab) -> String {
    t.sieve.picks.iter().map(|(c, v)| format!("{}: {}", crate::columns::title(&t.loc, *c), v.join(", "))).collect::<Vec<_>>().join("\n")
}

/// "12 z 340 položek"; of a search that found more than the list holds "5 z prvních 10 000, nalezeno 48 312".
pub fn count(t: &Tab) -> String {
    let n = t.sieve.all.len();
    if let Some(of) = crate::search::cut(t) {
        return format!("{} z prvních {}, nalezeno {of}", crate::search::thousands(t.entries.len()), crate::search::thousands(n));
    }
    // After "z" the second case: of 1, 21 or 101 no less than of 2.
    format!("{} z {n} {}", t.entries.len(), if n == 1 { "položky" } else { "položek" })
}

// ---- the open list -----------------------------------------------------------------------------

const ROW: f32 = 28.0;
const PAD: f32 = 6.0;
const WIDTH: f32 = 256.0;
/// The strip of the header that opens it.
pub const ARROW: f32 = 22.0;

pub fn open(app: &mut App, col: Col) {
    if !offered(app.tab(), col) || app.lay.header.is_none() {
        return;
    }
    crate::win::end_rename(app);
    crate::suggest::close(app);
    crate::progress::view::close(app);
    let t = app.tab();
    app.sieve = Some(Menu { tab: t.id, loc: t.loc.clone(), col, kb: app.kb, top: 0, rows: Default::default() });
    app.focus = Focus::Bar(Hit::Sieve(0));
    app.invalidate();
}

/// The keyboard goes back to the header it came from, or to the list. False when it was not open.
pub fn close(app: &mut App) -> bool {
    let Some(m) = app.sieve.take() else { return false };
    if matches!(app.focus, Focus::Bar(Hit::Sieve(_))) {
        app.focus = if m.kb && app.kb && crate::columns::header_rect(app, m.col).is_some() { Focus::Bar(Hit::Header(m.col)) } else { Focus::Content };
    }
    app.invalidate();
    true
}

/// The open list, as long as what it belongs to is on screen.
pub fn menu(app: &App) -> Option<&Menu> {
    let t = app.tab();
    app.sieve.as_ref().filter(|m| !app.guest && m.tab == t.id && m.loc == t.loc && crate::columns::header_rect(app, m.col).is_some())
}

/// Before a frame: another tab or place is on screen, or the column has gone.
pub fn tidy(app: &mut App) {
    if app.sieve.is_some() && menu(app).is_none() {
        app.sieve = None;
        if matches!(app.focus, Focus::Bar(Hit::Sieve(_))) {
            app.focus = Focus::Content;
        }
    }
}

pub fn rows(app: &App) -> Rc<Vec<Row>> {
    let Some(m) = menu(app) else { return Default::default() };
    let t = app.tab();
    let now = (t.sieve.rev + 1, crate::media::news());
    let mut known = m.rows.borrow_mut();
    if known.0 != now {
        *known = (now, Rc::new(values(t, m.col)));
    }
    known.1.clone()
}

/// Every value of the column among what the other columns let through, and those that are ticked.
fn values(t: &Tab, col: Col) -> Vec<Row> {
    let (all, by) = (whole(t), By::new(t, col));
    let ticked: &[String] = t.sieve.picks.iter().find(|p| p.0 == col).map_or(&[], |p| &p.1);
    let mut found: HashMap<String, (i64, usize)> = ticked.iter().map(|l| (l.clone(), (0, 0))).collect();
    for (e, _) in all.iter().zip(passing(t, all, Some(col))).filter(|x| x.1) {
        for (rank, label) in by.of(e) {
            let f = found.entry(label).or_default();
            *f = (rank, f.1 + 1);
        }
    }
    let mut v: Vec<(i64, Row)> = found.into_iter().map(|(label, (rank, n))| (rank, Row { n, on: ticked.contains(&label), label })).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| fsys::name_cmp(&a.1.label, &b.1.label)).then_with(|| a.1.label.cmp(&b.1.label)));
    v.into_iter().map(|x| x.1).collect()
}

/// Values from inside the files are still being read.
fn waiting(app: &App) -> bool {
    menu(app).is_some_and(|m| matches!(m.col, Col::Media(_))) && crate::media::reading(app)
}

struct Card {
    whole: Rect,
    list: Rect,
    /// Rows with room in the list.
    fit: usize,
    off: Rect,
}

fn card(app: &App) -> Option<Card> {
    let (m, h, b) = (menu(app)?, app.lay.header?, app.lay.body);
    let at = crate::columns::header_rect(app, m.col)?;
    let n = rows(app).len();
    let w = WIDTH.min(b.w - 16.0);
    // From the header's left end; at the right edge of the pane it ends there.
    let x = at.x.min(b.r() - 8.0 - w).max(b.x + 8.0);
    let y = h.b() + 2.0;
    let room = b.b() - 8.0 - y - 2.0 * PAD - ROW - 9.0 - if waiting(app) { ROW } else { 0.0 };
    let fit = ((room / ROW) as usize).clamp(1, n.max(1));
    let list = Rect::new(x + PAD, y + PAD, w - 2.0 * PAD, fit as f32 * ROW);
    let off = Rect::new(list.x, list.b() + if waiting(app) { ROW } else { 0.0 } + 9.0, list.w, ROW);
    Some(Card { whole: Rect::new(x, y, w, off.b() + PAD - y), list, fit, off })
}

/// The row that takes the ticks of this column off comes after the values.
pub fn stops(app: &App) -> Vec<Hit> {
    if menu(app).is_some() { (0..=rows(app).len()).map(Hit::Sieve).collect() } else { Vec::new() }
}

/// Row `k`, also where it is scrolled out of the list.
pub fn rect(app: &App, k: usize) -> Option<Rect> {
    let (c, m, n) = (card(app)?, menu(app)?, rows(app).len());
    match k {
        // (Beside the thumb, where there is one.)
        _ if k < n => Some(Rect::new(c.list.x, c.list.y + (k as f32 - top(m, n, c.fit) as f32) * ROW, c.list.w - if n > c.fit { 6.0 } else { 0.0 }, ROW)),
        _ if k == n => Some(c.off),
        _ => None,
    }
}

/// The value in a row, before its number `w` wide.
fn words_at(line: Rect, w: f32) -> Rect {
    line.cut_left(34.0).cut_right(w + 22.0)
}

/// The value in row `k` and the room it has.
pub fn value(app: &App, k: usize) -> Option<(String, f32)> {
    let (all, g) = (rows(app), app.gfx()?);
    let r = all.get(k)?;
    Some((r.label.clone(), words_at(rect(app, k)?, g.measure(&r.n.to_string(), Font::Caption)).w))
}

fn top(m: &Menu, n: usize, fit: usize) -> usize {
    m.top.min(n.saturating_sub(fit))
}

/// Whether the row is one of those with room.
pub fn seen(app: &App, k: usize) -> bool {
    let (Some(c), Some(r)) = (card(app), rect(app, k)) else { return false };
    k == rows(app).len() || r.y > c.list.y - 1.0 && r.b() < c.list.b() + 1.0
}

pub fn reveal(app: &mut App, k: usize) {
    let (n, Some(c)) = (rows(app).len(), card(app)) else { return };
    if let Some(m) = app.sieve.as_mut().filter(|_| k < n) {
        m.top = top(m, n, c.fit).clamp((k + 1).saturating_sub(c.fit), k);
    }
}

/// What lies under the pointer; None: not the list.
pub fn hit(app: &App, x: f32, y: f32) -> Option<Hit> {
    let (c, m, n) = (card(app)?, menu(app)?, rows(app).len());
    let from = top(m, n, c.fit);
    let k = (from..n.min(from + c.fit)).chain([n]).find(|&k| rect(app, k).is_some_and(|r| r.contains(x, y)));
    c.whole.contains(x, y).then(|| Hit::Sieve(k.unwrap_or(usize::MAX)))
}

pub fn wheel(app: &mut App, delta: f32) {
    let (n, Some(c)) = (rows(app).len(), card(app)) else { return };
    if let Some(m) = &mut app.sieve {
        m.top = top(m, n, c.fit).saturating_add_signed(if delta > 0.0 { -3 } else { 3 }).min(n - c.fit.min(n));
    }
    app.invalidate();
}

/// A click on row `k`, Space or Enter on it.
pub fn pick(app: &mut App, k: usize) {
    let Some(col) = menu(app).map(|m| m.col) else { return };
    app.focus = Focus::Bar(Hit::Sieve(k.min(rows(app).len())));
    let r = rows(app);
    if k < r.len() {
        let on = r.iter().enumerate().filter(|(i, r)| r.on != (*i == k)).map(|x| x.1.label.clone()).collect();
        set(app, col, on);
        // A value nothing has any more goes with its tick.
        let at = rows(app).iter().position(|x| x.label == r[k].label).unwrap_or(k.min(rows(app).len()));
        app.focus = Focus::Bar(Hit::Sieve(at));
        if app.kb {
            reveal(app, at);
        }
    } else if k == r.len() {
        set(app, col, Vec::new());
        close(app);
    }
}

/// A key while the list is open. The arrows, Space and Enter are those of any part (focus.rs).
pub fn key(app: &mut App, vk: VIRTUAL_KEY, ctrl: bool, alt: bool) -> bool {
    if menu(app).is_none() {
        return false;
    }
    if vk == VK_ESCAPE || vk == VK_F4 && !ctrl && !alt || vk == VK_UP && alt {
        return close(app);
    }
    // What the pointer did last does not matter: the keyboard is in the list.
    if !matches!(app.focus, Focus::Bar(Hit::Sieve(_))) {
        app.focus = Focus::Bar(Hit::Sieve(0));
    }
    // A letter goes to a value (`letter`).
    !ctrl && !alt && (VK_0.0..=VK_Z.0).contains(&vk.0)
}

/// To the next value that begins with it.
pub fn letter(app: &mut App, ch: char) {
    let (r, c) = (rows(app), fm_fs::fold(&ch.to_string()));
    let from = if let Focus::Bar(Hit::Sieve(k)) = app.focus { k + 1 } else { 0 };
    if let Some(k) = (0..r.len()).map(|i| (from + i) % r.len()).find(|&i| fm_fs::fold(&r[i].label).starts_with(&c)) {
        crate::focus::to(app, Hit::Sieve(k));
    }
}

/// Three lines, each shorter: a filter.
pub fn mark(c: &mut Canvas, r: Rect, ink: crate::theme::Color) {
    for (k, w) in [10.0, 6.0, 2.0].into_iter().enumerate() {
        c.round(Rect::new(r.cx() - w / 2.0, r.cy() - 4.0 + k as f32 * 3.25, w, 1.5), 0.75, ink);
    }
}

pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let (Some(k), Some(m)) = (card(app), menu(app)) else { return };
    crate::paint::popover(c, t, k.whole);
    let r = rows(app);
    let (from, radius) = (top(m, r.len(), k.fit), t.round(6.0, 20.0));
    let more = r.len() > k.fit;
    for (i, x) in r.iter().enumerate().skip(from).take(k.fit) {
        let Some(line) = rect(app, i) else { continue };
        let line = line.inset(0.0, 1.0);
        if app.hover == Hit::Sieve(i) {
            c.round(line, radius, t.hover);
        }
        crate::dups::tick_box(c, t, line, x.on, t.ink, t.card, false);
        let n = x.n.to_string();
        let w = c.measure(&n, Font::Caption);
        c.text(&n, line.cut_right(10.0).right(w + 2.0), Font::Caption, t.ink3, Align::End);
        c.text(&x.label, words_at(line, w), Font::Body, t.ink, Align::Start);
    }
    if more {
        let h = k.list.h * k.fit as f32 / r.len() as f32;
        let y = k.list.y + (k.list.h - h) * from as f32 / (r.len() - k.fit) as f32;
        c.round(Rect::new(k.list.r() - 3.0, y, 4.0, h), 2.0, t.ink4);
    }
    if waiting(app) {
        c.text("Načítám další hodnoty…", Rect::new(k.list.x + 8.0, k.list.b(), k.list.w - 16.0, ROW), Font::Small, t.ink3, Align::Start);
    }
    c.hline(k.whole.x + 12.0, k.whole.r() - 12.0, k.off.y - 4.5, t.edge);
    let on = holds(app.tab(), m.col);
    let line = k.off.inset(0.0, 1.0);
    if on && app.hover == Hit::Sieve(r.len()) {
        c.round(line, radius, t.hover);
    }
    let ink = if on { t.ink } else { t.ink4 };
    c.icon(crate::phosphor::Ico::X, crate::phosphor::Weight::Bold, Rect::new(line.x + 8.0, line.y, 16.0, line.h), 11.0, ink);
    c.text("Zrušit filtr sloupce", line.cut_left(34.0), Font::Body, ink, Align::Start);
}

// ---- where it is switched off ------------------------------------------------------------------

/// What the mark and the ✕ take beside the count in the bottom bar.
pub const PILL: f32 = 50.0;

/// The count in the bottom bar is a button while the filter is on.
pub fn pill(app: &App) -> Option<Rect> {
    let r = crate::paint::bar_slots(app).count;
    (on(app.tab()) && r.w > 0.0 && crate::shelfbar::chip(app).is_none()).then(|| Rect::new(r.x, r.cy() - 11.0, r.w, 22.0))
}

pub fn paint_pill(app: &App, c: &mut Canvas, t: &Theme, r: Rect, text: &str) {
    let hc = t.mode == crate::theme::Mode::HighContrast;
    let hot = app.hover == Hit::SieveOff;
    let radius = t.round(6.0, r.h);
    c.round(r, radius, if app.pressed == Hit::SieveOff && hot { t.press } else if hot { t.hover } else { t.field });
    if hc {
        c.round_stroke(r, radius, t.edge, 0.0);
    }
    mark(c, Rect::new(r.x + 7.0, r.y, 14.0, r.h), t.accent_glyph);
    // Beside the strip of a running operation there may be room for the mark and the ✕ only.
    if r.w > PILL + 1.0 {
        c.text(text, r.cut_left(26.0).cut_right(23.0), Font::Caption, t.ink, Align::Start);
    }
    c.icon(crate::phosphor::Ico::X, crate::phosphor::Weight::Bold, Rect::new(r.r() - 20.0, r.y, 14.0, r.h), 9.0, if hot { t.ink } else { t.ink2 });
}

/// `size` opens the list of a column, `kind=Složka|Dokument PDF` ticks values, `;` between them;
/// `off` (the step `sieve:`, also `--render --sieve`).
pub fn dev(app: &mut App, what: &str) {
    for s in what.split(';') {
        let (id, v) = s.split_once('=').map_or((s, None), |(id, v)| (id, Some(v)));
        match (crate::columns::from_id(id), v) {
            (Some(c), Some(v)) => set(app, c, v.split('|').map(str::to_string).collect()),
            (Some(c), None) => open(app, c),
            _ => {
                clear(app);
                close(app);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::GroupKey;
    use crate::swap::tests::Dir;

    fn names(app: &App) -> Vec<&str> {
        app.tab().entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// A folder with these files (their sizes) and one folder, in a list.
    fn real(tag: &str) -> (App, Dir) {
        let d = Dir::new(&format!("sieve-{tag}"));
        for (n, size) in [("alfa.txt", 0), ("beta.log", 10), ("kapr.txt", 20), ("ryba.log", 2 << 20), ("šneček.txt", 30)] {
            d.file(n, &vec![b'x'; size]);
        }
        std::fs::create_dir(d.0.join("mapy")).unwrap();
        let mut app = App::new(Loc::Folder(d.0.clone()));
        app.offscreen = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.tab_mut().view = View::List;
        app.reload(None);
        app.relayout();
        assert_eq!(names(&app), ["mapy", "alfa.txt", "beta.log", "kapr.txt", "ryba.log", "šneček.txt"]);
        (app, d)
    }

    fn tick(app: &mut App, col: Col, v: &[&str]) {
        set(app, col, v.iter().map(|s| s.to_string()).collect());
    }

    fn list(app: &App, col: Col) -> Vec<(String, usize, bool)> {
        values(app.tab(), col).into_iter().map(|r| (r.label, r.n, r.on)).collect()
    }

    #[test]
    fn columns_narrow_each_other_and_values_add_up() {
        let (mut app, _d) = real("facets");
        let row = |l: &str, n, on| (l.to_string(), n, on);
        assert_eq!(list(&app, Col::Name), [row("A–H", 2, false), row("I–P", 2, false), row("Q–Z", 2, false)]);
        assert_eq!(list(&app, Col::Size), [row("Složky", 1, false), row("Prázdné", 1, false), row("Do 1 MB", 4, false), row("1 až 100 MB", 1, false)]);
        assert_eq!(list(&app, Col::Ext), [row("log", 2, false), row("txt", 3, false), row("Bez přípony", 1, false)]);
        assert_eq!(list(&app, Col::Modified)[0], row("Dnes", 6, false));
        assert_eq!(list(&app, Col::Tags), [row("Bez štítku", 6, false)]);
        tick(&mut app, Col::Ext, &["log", "txt"]);
        assert_eq!(names(&app), ["alfa.txt", "beta.log", "kapr.txt", "ryba.log", "šneček.txt"]);
        tick(&mut app, Col::Name, &["Q–Z"]);
        assert_eq!(names(&app), ["ryba.log", "šneček.txt"]);
        // What the other columns let through is counted; its own ticks take nothing away.
        assert_eq!(list(&app, Col::Name), [row("A–H", 2, false), row("I–P", 1, false), row("Q–Z", 2, true)]);
        assert_eq!(list(&app, Col::Ext), [row("log", 1, true), row("txt", 1, true)]);
        assert_eq!((count(app.tab()).as_str(), words(app.tab()).as_str()), ("2 z 6 položek", "Přípona: log, txt\nNázev: Q–Z"));
        assert!(crate::paint::status_text(&app, app.cur).starts_with("2 z 6"));
        tick(&mut app, Col::Ext, &[]);
        tick(&mut app, Col::Size, &["Prázdné"]);
        assert!(names(&app).is_empty(), "nothing fits both");
        assert_eq!(list(&app, Col::Size).last(), Some(&row("1 až 100 MB", 1, false)));
        clear(&mut app);
        assert_eq!(app.tab().entries.len(), 6);
        assert!(!on(app.tab()) && app.tab().sieve.all.is_empty());
    }

    /// Whatever happens to the list under a filter, all of it is there afterwards.
    #[test]
    fn nothing_is_lost_under_a_filter() {
        let (mut app, d) = real("whole");
        app.tab_mut().sel.set_many([1, 3], &[]);
        tick(&mut app, Col::Ext, &["txt"]);
        assert_eq!(app.tab().sel.count(), 2);
        app.sort_by(Col::Name, false);
        assert_eq!(names(&app), ["šneček.txt", "kapr.txt", "alfa.txt"]);
        app.tab_mut().resort(true);
        app.set_group(GroupKey::Size);
        assert_eq!(app.tab().groups.iter().map(|g| (g.label.as_str(), g.len)).collect::<Vec<_>>(), [("Drobné (do 16 kB)", 2), ("Prázdné", 1)]);
        app.reload(None);
        assert_eq!((app.tab().entries.len(), app.tab().sel.count()), (3, 2));
        app.tab_mut().sel.select_all();
        assert_eq!(app.tab().selected_paths().len(), 3, "a command gets what is seen");
        // Found by its watch: it fits, or it does not.
        d.file("nový.txt", b"");
        d.file("nový.log", b"");
        app.reload(None);
        assert_eq!((app.tab().entries.len(), whole(app.tab()).len()), (4, 8));
        app.set_view(View::Icons);
        assert_eq!(app.tab().entries.len(), 4, "the other views show the same items");
        app.set_view(View::Columns);
        assert_eq!(app.tab().entries.len(), 8);
        app.set_view(View::List);
        app.set_group(GroupKey::None);
        app.sort_by(Col::Name, true);
        assert!(!on(app.tab()) && names(&app) == ["mapy", "alfa.txt", "beta.log", "kapr.txt", "nový.log", "nový.txt", "ryba.log", "šneček.txt"]);
    }

    #[test]
    fn what_was_just_made_is_seen_under_a_filter() {
        let (mut app, d) = real("made");
        tick(&mut app, Col::Ext, &["txt"]);
        std::fs::create_dir(d.0.join("Nová složka")).unwrap();
        app.reload(None);
        assert_eq!(app.tab().entries.len(), 3);
        show(&mut app, &["nová složka".to_string()].into());
        assert_eq!(names(&app), ["Nová složka", "alfa.txt", "kapr.txt", "šneček.txt"]);
        // Renamed: it stays under its new name.
        std::fs::rename(d.0.join("kapr.txt"), d.0.join("kapr.log")).unwrap();
        app.reload(Some("kapr.log"));
        assert_eq!(names(&app), ["Nová složka", "alfa.txt", "kapr.log", "šneček.txt"]);
        assert_eq!(app.tab().focused_name().as_deref(), Some("kapr.log"));
        // Until the filter is another one.
        tick(&mut app, Col::Ext, &["log"]);
        assert_eq!(names(&app), ["beta.log", "kapr.log", "ryba.log"]);
    }

    #[test]
    fn it_goes_with_the_place_and_comes_back_with_the_history() {
        let (mut app, d) = real("history");
        tick(&mut app, Col::Ext, &["log"]);
        app.go(Loc::Folder(d.0.join("mapy")));
        assert!(!on(app.tab()));
        app.back();
        assert_eq!(names(&app), ["beta.log", "ryba.log"]);
        app.up();
        app.forward();
        app.go(Loc::Folder(d.0.join("mapy")));
        app.go(Loc::Folder(d.0.clone()));
        assert_eq!(app.tab().entries.len(), 6, "come to anew it is whole");
    }

    /// The arrow at a header's end, the list under it and the button in the bottom bar.
    #[test]
    fn with_the_mouse() {
        let (mut app, _d) = real("mouse");
        let click = |app: &mut App, r: Rect| {
            app.mouse_down(r.cx(), r.cy(), false, false);
            app.mouse_up(r.cx(), r.cy(), false, false);
        };
        let r = crate::columns::header_rect(&app, Col::Kind).unwrap();
        let arrow = r.right(ARROW);
        assert_eq!((app.hit(arrow.cx(), r.cy()), app.hit(r.cx(), r.cy()), app.hit(r.r() - 1.0, r.cy())), (Hit::HeaderMenu(Col::Kind), Hit::Header(Col::Kind), Hit::HeaderEdge(Col::Kind)));
        let sort = app.tab().sort;
        click(&mut app, arrow);
        assert_eq!((menu(&app).unwrap().col, app.tab().sort), (Col::Kind, sort));
        let n = rows(&app).len();
        let first = rect(&app, 0).unwrap();
        assert_eq!(app.hit(first.cx(), first.cy()), Hit::Sieve(0));
        let kind = rows(&app)[0].label.clone();
        click(&mut app, first);
        assert!(app.tab().entries.iter().all(|e| fsys::kind_name(e) == kind) && rows(&app).len() == n, "the list stays open for more");
        // The arrow again closes it, and so does a click beside it.
        click(&mut app, arrow);
        assert!(menu(&app).is_none() && on(app.tab()));
        // Esc closes it too, and the keys are the list's: it was not opened from the header.
        click(&mut app, arrow);
        app.key(VK_ESCAPE, false, false, false);
        assert_eq!((menu(&app).is_none(), app.focus, on(app.tab())), (true, Focus::Content, true));
        click(&mut app, arrow);
        let b = app.lay.body;
        app.mouse_down(b.x + 20.0, b.b() - 20.0, false, false);
        app.mouse_up(b.x + 20.0, b.b() - 20.0, false, false);
        assert!(menu(&app).is_none() && on(app.tab()));
        // In a window without text sizes the button has no width.
        if let Some(p) = pill(&app) {
            assert_eq!(app.hit(p.cx(), p.cy()), Hit::SieveOff);
        }
        app.activate(Hit::SieveOff);
        assert_eq!((on(app.tab()), app.tab().entries.len()), (false, 6));
    }

    #[test]
    fn with_the_keyboard() {
        let (mut app, _d) = real("keys");
        let press = |app: &mut App, vk| app.key(vk, false, false, false);
        (app.focus, app.kb) = (Focus::Bar(Hit::Header(Col::Ext)), true);
        crate::columns::toggle(&mut app, Col::Ext);
        press(&mut app, VK_DOWN);
        assert_eq!((menu(&app).map(|m| m.col), app.focus), (Some(Col::Ext), Focus::Bar(Hit::Sieve(0))));
        press(&mut app, VK_DOWN);
        press(&mut app, VK_SPACE);
        assert_eq!((names(&app).len(), app.focus), (3, Focus::Bar(Hit::Sieve(1))));
        letter(&mut app, 'L');
        press(&mut app, VK_RETURN);
        assert_eq!((names(&app).len(), app.focus), (5, Focus::Bar(Hit::Sieve(0))));
        press(&mut app, VK_ESCAPE);
        assert_eq!((menu(&app).is_none(), app.focus, on(app.tab())), (true, Focus::Bar(Hit::Header(Col::Ext)), true), "first only the list closes");
        press(&mut app, VK_ESCAPE);
        assert_eq!((app.focus, on(app.tab())), (Focus::Content, true), "then the keyboard is back in the files");
        press(&mut app, VK_ESCAPE);
        assert_eq!((on(app.tab()), app.tab().entries.len()), (false, 6));
        // The last row takes the ticks of its column off.
        tick(&mut app, Col::Ext, &["log"]);
        open(&mut app, Col::Ext);
        press(&mut app, VK_END);
        press(&mut app, VK_RETURN);
        assert!(!on(app.tab()) && menu(&app).is_none());
        // Opened with the keys, closed with the mouse: the keys are the files'.
        tick(&mut app, Col::Ext, &["log"]);
        (app.focus, app.kb) = (Focus::Bar(Hit::Header(Col::Ext)), true);
        press(&mut app, VK_DOWN);
        let last = rect(&app, rows(&app).len()).unwrap();
        app.mouse_down(last.cx(), last.cy(), false, false);
        app.mouse_up(last.cx(), last.cy(), false, false);
        assert_eq!((on(app.tab()), menu(&app).is_none(), app.focus), (false, true, Focus::Content));
        // A place that has nothing to filter has no arrows.
        app.go(Loc::Computer);
        assert!(!offered(app.tab(), Col::Kind));
    }

    /// The band keeps row numbers: Esc ends it and the rows stay.
    #[test]
    fn esc_during_a_rubber_band_leaves_the_filter_and_the_selection() {
        let (mut app, _d) = real("band");
        tick(&mut app, Col::Ext, &["log"]);
        app.tab_mut().sel.select_all();
        let b = app.lay.body;
        let (x, y) = (b.x + 20.0, b.b() - 20.0);
        app.mouse_down(x, y, true, false);
        app.mouse_move(x + 30.0, y - 10.0);
        app.key(VK_ESCAPE, false, false, false);
        app.mouse_move(x + 40.0, y - 15.0);
        let picked = |app: &App| app.tab().selected_paths().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!((picked(&app), on(app.tab()), app.busy()), (vec!["beta.log".to_string(), "ryba.log".into()], true, false));
        app.mouse_up(x + 40.0, y - 15.0, false, false);
        assert_eq!((picked(&app).len(), on(app.tab())), (2, true));
    }

    /// The bar, the header's menu and the empty list promise it.
    #[test]
    fn the_first_esc_ends_the_filter_wherever_it_is() {
        let (mut app, _d) = real("esc");
        app.pick = Some(crate::pick::Picker::offline(Default::default()));
        tick(&mut app, Col::Ext, &["log"]);
        app.key(VK_ESCAPE, false, false, false);
        assert!(!on(app.tab()), "not the dialog");
        app.pick = None;
        app.tab_mut().loc = Loc::Search { text: "a".into(), scope: None };
        tick(&mut app, Col::Ext, &["log"]);
        app.key(VK_ESCAPE, false, false, false);
        assert_eq!((on(app.tab()), crate::search::on(app.tab()), app.tab().entries.len()), (false, true, 6), "not the search");
    }

    /// Only the results the list holds are narrowed, and the bar says so.
    #[test]
    fn the_count_of_a_cut_search_says_that_it_was_cut() {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let (mut app, _d) = real("cut");
        let e = app.tab().entries[1].clone();
        let t = app.tab_mut();
        t.loc = Loc::Search { text: "a".into(), scope: None };
        t.entries = (0..crate::search::LIMIT).map(|i| Entry { name: format!("{}{i}", if i < 5 { "q" } else { "a" }), ..e.clone() }).collect();
        t.sel = crate::sel::Selection::new(crate::search::LIMIT);
        t.find.rest = 38_312;
        tick(&mut app, Col::Name, &["Q–Z"]);
        let text = crate::paint::status_text(&app, app.cur);
        assert_eq!(text, "5 z prvních 10\u{a0}000, nalezeno 48\u{a0}312");
        assert!(app.gfx().unwrap().measure(&text, Font::Caption) <= 260.0, "it has room in the bar");
        app.tab_mut().find.rest = 0;
        assert_eq!(crate::paint::status_text(&app, app.cur), "5 z 10000 položek");
    }

    /// What was just made in the results is there under a filter that would hide it, and only the user's rows stay chosen.
    #[test]
    fn a_copy_made_in_the_results_shows_under_a_filter() {
        let (mut app, _d) = real("results");
        let e = app.tab().entries[1].clone();
        let list = |names: &[&str]| names.iter().map(|n| Entry { name: (*n).into(), full: Some(PathBuf::from(r"X:\q").join(n)), ..e.clone() }).collect::<Vec<_>>();
        let t = app.tab_mut();
        (t.loc, t.by_rank) = (Loc::Search { text: "a".into(), scope: None }, false);
        t.entries = list(&["a.txt", "b.txt", "x.log"]);
        t.sel = crate::sel::Selection::new(3);
        tick(&mut app, Col::Ext, &["log"]);
        crate::search::resort(&mut app);
        assert_eq!((app.tab().entries.len(), whole(app.tab()).len()), (1, 3), "the hidden ones are not lost");
        let was = crate::search::chosen(app.tab());
        crate::search::expect(&mut app, vec![PathBuf::from(r"X:\q\b.txt")], std::time::Instant::now(), was);
        crate::search::resort(&mut app);
        assert_eq!(app.tab().entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["b.txt", "x.log"]);
        assert_eq!(app.tab().selected_paths(), [PathBuf::from(r"X:\q\b.txt")]);
    }

    /// Many values in a low window: the row with the keyboard is always among those on show.
    #[test]
    fn a_long_list_scrolls() {
        let (mut app, d) = real("long");
        (0..60).for_each(|i| _ = d.file(&format!("x.e{i:02}"), b""));
        (app.w, app.h) = (600.0, 330.0);
        app.reload(None);
        crate::columns::toggle(&mut app, Col::Ext);
        app.relayout();
        open(&mut app, Col::Ext);
        let n = rows(&app).len();
        assert!(n == 63 && !seen(&app, n - 1) && seen(&app, n));
        for (vk, k) in [(VK_END, n), (VK_UP, n - 1), (VK_HOME, 0)] {
            app.key(vk, false, false, false);
            assert!(app.focus == Focus::Bar(Hit::Sieve(k)) && seen(&app, k), "{k}");
        }
        (0..100).for_each(|_| wheel(&mut app, -120.0));
        assert!(seen(&app, n - 1) && !seen(&app, 0));
        let c = card(&app).unwrap().whole;
        assert!(c.b() <= app.lay.body.b() && c.x >= app.lay.body.x && c.r() <= app.lay.body.r());
    }

    /// Results keep their own order, and more of them come under the filter.
    #[test]
    fn a_search_is_filtered_too() {
        let (mut app, d) = real("search");
        let dir = app.tab().entries.clone();
        app.tab_mut().loc = Loc::Search { text: "a".into(), scope: None };
        let hit = |i: usize| Entry { full: Some(d.0.join(&dir[i].name)), ..dir[i].clone() };
        let t = app.tab_mut();
        (t.by_rank, t.entries) = (true, [5, 2, 1].map(hit).to_vec());
        t.sel = crate::sel::Selection::new(3);
        tick(&mut app, Col::Name, &["A–H"]);
        assert_eq!(names(&app), ["beta.log", "alfa.txt"]);
        app.tab_mut().by_rank = false;
        app.sort_by(Col::Name, true);
        assert_eq!(names(&app), ["alfa.txt", "beta.log"]);
        clear(&mut app);
        assert_eq!(names(&app), ["alfa.txt", "beta.log", "šneček.txt"]);
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_a_big_folder_takes() {
        let (mut app, _d) = real("big");
        let e = app.tab().entries[1].clone();
        app.tab_mut().entries = (0..100_000).map(|i| Entry { name: format!("{}{i}.e{}", ["a", "k", "š", "7"][i % 4], i % 40), size: i as u64 * 999, modified: e.modified - i as u64 * 9_000_000_000, ..e.clone() }).collect();
        app.tab_mut().sel = crate::sel::Selection::new(100_000);
        for (c, l) in [(Col::Kind, "Soubor E7"), (Col::Modified, "Letos"), (Col::Name, "A–H"), (Col::Tags, "Bez štítku")] {
            let at = std::time::Instant::now();
            let n = values(app.tab(), c).len();
            let list = at.elapsed();
            tick(&mut app, c, &[l]);
            println!("{c:?}: {n} values {list:?}, ticked {:?} later, {} items", at.elapsed() - list, app.tab().entries.len());
            clear(&mut app);
        }
    }
}
