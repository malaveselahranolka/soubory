//! Two panes: a card of the window divided in two halves, each with a place of its own.
//!
//! A pane is a `Tab`. The right half of a card is the tab right after its left half (`Tab::right`),
//! and the strip, the session and every tab command count cards, not tabs. All of them put tabs in
//! and take them out through the functions here, so no half is ever left without the other.
//!
//! `App::cur` is the pane in use, so `app.tab()` and the fields of `App` are its own. For the other
//! one `with_pane` swaps them for a moment (`Side`) and sets `App::guest`; what belongs to the
//! window alone, the title, the text fields, the rubber band, leaves it out then. What runs inside
//! only changes data, geometry and pixels: no menu, dialog, file operation or COM call, because
//! messages handled there would act on the wrong pane.
use crate::app::{App, Drag, Focus, Hit, Loc, Tab};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::layout::{self, Layout, PANE_MIN};
use crate::theme::{Mode, Theme};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

// ---- cards ------------------------------------------------------------------------------------

/// The left half (or the only tab) of the card tab `i` belongs to: what `Hit::Tab` names.
pub fn start(tabs: &[Tab], i: usize) -> usize {
    i - tabs.get(i).is_some_and(|t| t.right) as usize
}

/// The tabs of the card tab `i` belongs to.
pub fn card(tabs: &[Tab], i: usize) -> Range<usize> {
    let a = start(tabs, i);
    a..a + 1 + tabs.get(a + 1).is_some_and(|t| t.right) as usize
}

/// The first tab of every card.
pub fn starts(tabs: &[Tab]) -> impl DoubleEndedIterator<Item = usize> {
    (0..tabs.len()).filter(|&k| !tabs[k].right)
}

pub fn count(tabs: &[Tab]) -> usize {
    starts(tabs).count()
}

/// Which card in the row tab `i` belongs to.
pub fn slot(tabs: &[Tab], i: usize) -> usize {
    starts(tabs).take_while(|&k| k <= i).count().saturating_sub(1)
}

/// Where the card number `slot` starts; behind the last one, where one more would.
pub fn nth(tabs: &[Tab], slot: usize) -> usize {
    starts(tabs).nth(slot).unwrap_or(tabs.len())
}

/// The half of the card of tab `i` that was used last.
pub fn landing(tabs: &[Tab], i: usize) -> usize {
    let c = card(tabs, i.min(tabs.len().saturating_sub(1)));
    c.start + (tabs[c.start].right_on && c.len() > 1) as usize
}

/// The strip's name for the card: „Dokumenty | Faktury“.
pub fn title(tabs: &[Tab], i: usize) -> String {
    tabs.get(card(tabs, i)).unwrap_or_default().iter().map(|t| t.loc.title()).collect::<Vec<_>>().join(" | ")
}

/// A right half always follows its left one.
pub fn sound(tabs: &[Tab]) -> bool {
    tabs.first().is_none_or(|t| !t.right) && !tabs.windows(2).any(|w| w[0].right && w[1].right)
}

/// A right half that lost its left one is an ordinary tab.
pub fn normalise(tabs: &mut [Tab]) {
    let mut left = false;
    for t in tabs {
        t.right &= left;
        left = !t.right;
    }
}

/// Puts a card in at `i`, or behind the card that place is inside of. Returns where it is.
pub fn insert(app: &mut App, i: usize, mut new: Vec<Tab>) -> usize {
    normalise(&mut new);
    let at = i.min(app.tabs.len());
    let at = at + app.tabs.get(at).is_some_and(|t| t.right) as usize;
    if app.cur >= at {
        app.cur += new.len();
    }
    app.tabs.splice(at..at, new);
    at
}

/// Takes the whole card of tab `i` out. Was it the open one, the next is, or the last.
pub fn remove(app: &mut App, i: usize) -> Vec<Tab> {
    let c = card(&app.tabs, i);
    let gone: Vec<Tab> = app.tabs.drain(c.clone()).collect();
    if app.cur >= c.end {
        app.cur -= gone.len();
    } else if app.cur >= c.start && !app.tabs.is_empty() {
        app.cur = landing(&app.tabs, c.start);
    }
    gone
}

/// Moves the open card to where `to` says, among the others.
pub fn shift(app: &mut App, to: impl FnOnce(&[Tab]) -> usize) {
    let c = card(&app.tabs, app.cur);
    let half = app.cur - c.start;
    let held: Vec<Tab> = app.tabs.drain(c).collect();
    let at = to(&app.tabs);
    app.tabs.splice(at..at, held);
    app.cur = at + half;
}

/// The other half of the open card, if it is divided.
pub fn other(app: &App) -> Option<usize> {
    let c = card(&app.tabs, app.cur);
    (c.len() > 1).then(|| c.start + c.end - 1 - app.cur)
}

/// `new` becomes the right half of the open card, which has one; the work stays in the left one.
fn join(app: &mut App, mut new: Tab) {
    new.right = true;
    app.tabs.insert(app.cur + 1, new);
    app.tabs[app.cur].right_on = false;
}

/// Takes one half out of its card; the other stays as an ordinary tab. The open tab stays open,
/// and when it is the one that goes, the other half opens.
fn part(app: &mut App, k: usize) -> Tab {
    let c = card(&app.tabs, k);
    let mut t = app.tabs.remove(k);
    t.right = false;
    let left = &mut app.tabs[c.start];
    (left.right, left.right_on) = (false, false);
    if app.cur > c.start {
        app.cur -= 1;
    }
    t
}

/// The other half is the one in use now.
fn turn(app: &mut App) {
    let Some(k) = other(app) else { return };
    app.cur = k;
    let a = start(&app.tabs, k);
    app.tabs[a].right_on = k > a;
}

const NARROW: &str = "Okno je na dva panely příliš úzké.";
pub const NO_OTHER: &str = "Druhý panel není otevřený. Otevřete ho klávesami Ctrl+Shift+D.";

/// `new` opens as the other pane of the card, which has one. False: two do not fit in the window.
fn divide(app: &mut App, new: Tab) -> bool {
    join(app, new);
    app.relayout();
    if !both(app) {
        part(app, app.cur + 1);
        app.relayout();
        app.fail(NARROW);
        return false;
    }
    crate::win::watch_current(app);
    catch_up(app);
    app.invalidate();
    true
}

/// „Dva panely“: the same place once more on the right, where the work goes on. With two panes the
/// one not in use closes.
pub fn toggle(app: &mut App) {
    if app.pick.is_some() {
        return;
    }
    if let Some(k) = other(app) {
        return close(app, k);
    }
    crate::win::end_rename(app);
    let new = crate::tabs::copy(app.tab());
    if divide(app, new) {
        activate(app);
    }
}

/// `loc` in the other pane, which opens for it. The work stays in this one.
pub fn open(app: &mut App, loc: Loc) {
    if other(app).is_none() {
        let mut t = Tab::new(loc, crate::app::View::List);
        crate::viewstore::enter(&mut t, false);
        t.stale = true;
        divide(app, t);
    } else if beside(app, |a| a.go(loc)).is_none() {
        app.fail(NARROW);
    }
}

/// The files the keyboard is on and the folder of the other pane, or why they cannot go there.
pub fn across(app: &App, moving: bool) -> Result<(Vec<PathBuf>, PathBuf), &'static str> {
    if let Some(why) = app.tab().loc.refusal().filter(|_| moving) {
        return Err(why);
    }
    let Some(k) = other(app) else { return Err(NO_OTHER) };
    if app.tab().sel.count() == 0 {
        return Err(if moving { "Nejdřív vyberte, co chcete přesunout." } else { "Nejdřív vyberte, co chcete kopírovat." });
    }
    let to = app.tabs[k].loc.folder();
    // The rows of an overview lie in its folder; the biggest files lie all over it.
    let from = match &app.tab().loc {
        Loc::Usage { dir, files: false } => Some(dir.as_path()),
        l => l.folder(),
    };
    if from.zip(to).is_some_and(|(a, b)| crate::shell::ops::same(a, b)) {
        return Err("Oba panely ukazují stejnou složku.");
    }
    let to = to.ok_or("V druhém panelu není složka, do které by šlo kopírovat.")?;
    let files = crate::shellns::selected_files(app).ok_or("Tyto položky nejsou soubory na disku.")?;
    if files.iter().map(PathBuf::as_path).chain([to]).any(crate::fsys::busy) {
        return Err("Jednotka neodpovídá.");
    }
    Ok((files, to.to_path_buf()))
}

/// „Kopírovat (Přesunout) do druhého panelu“. The new items are selected there, the work stays here.
pub fn send(app: &mut App, moving: bool) {
    if app.pick.is_some() {
        return;
    }
    match across(app, moving) {
        Ok(_) if crate::search::declines_part(app) => {}
        Ok((files, dir)) => {
            let after = crate::shell::select_made(dir.clone(), Instant::now());
            crate::shell::transfer(app.hwnd, files, dir, moving, Box::new(after));
        }
        Err(why) => app.fail(why),
    }
}

/// Closes pane `k` of the open card; the other one has the card for itself. Like a closed card it
/// can be opened again, as a tab.
pub fn close(app: &mut App, k: usize) {
    crate::win::end_rename(app);
    if k == app.cur {
        activate(app);
    }
    if other(app) != Some(k) {
        return;
    }
    let t = part(app, k);
    crate::tabs::closed(app, app.cur + 1, vec![crate::tabs::copy(&t)]);
    app.relayout();
    crate::win::watch_current(app);
    crate::win::set_title(app);
    app.invalidate();
}

/// The other pane is the one in use now, and the window's own parts follow it.
pub fn activate(app: &mut App) {
    if !matches!(app.drag, Drag::None) {
        return;
    }
    crate::win::end_rename(app);
    crate::win::end_field_focus(app);
    app.focus = Focus::Content;
    app.tsel = Default::default();
    if !both(app) {
        turn(app);
        return app.after_tab_switch();
    }
    let fresh = std::mem::take(&mut app.side.fresh);
    app.side.second = false;
    swap(app);
    let a = start(&app.tabs, app.cur);
    app.tabs[a].right_on = app.cur > a;
    crate::win::set_title(app);
    crate::win::sync_search_field(app);
    // The search field is as wide as the place needs.
    app.relayout();
    if fresh { app.bring_up() } else { app.flush_deferred() }
    app.invalidate();
}

/// Brings the pane beside the one in use up to date: before every painting, and when a press, a
/// drag or a rename is over. Whoever learns that it is not only says so (`Tab::stale`) and
/// repaints the window.
pub fn catch_up(app: &mut App) {
    crate::compare::follow(app);
    if app.guest || app.busy() || !both(app) {
        return;
    }
    let fresh = std::mem::take(&mut app.side.fresh);
    beside(app, |a| if fresh { a.bring_up() } else { a.flush_deferred() });
}

/// Tab `i` itself opens, whichever half of its card it is.
pub fn show(app: &mut App, i: usize) {
    let a = start(&app.tabs, i);
    if a != start(&app.tabs, app.cur) {
        app.tabs[a].right_on = i > a;
        app.switch_tab(a);
    } else if i != app.cur {
        activate(app);
    }
}

// ---- panes on screen --------------------------------------------------------------------------

/// The pane beside the one in use: what `App` holds for that one.
#[derive(Default)]
pub struct Side {
    /// Its tab's number; 0: there is none on screen.
    id: u64,
    /// It came on screen and was not listed since.
    fresh: bool,
    /// Tab came from this one to the one in use, which is the second list of the round then.
    pub second: bool,
    lay: Layout,
    hover: Hit,
    drop_hl: Option<(Rect, bool)>,
    pub bars: crate::scroll::State,
    scope_rects: RefCell<Vec<Rect>>,
    pub picked_sum: Cell<(u64, u64)>,
}

/// Two panes are on screen, not only in the card.
pub fn both(app: &App) -> bool {
    partner(app).is_some()
}

/// The pane beside the one in use. None also between a change of the tabs and the layout after it.
fn partner(app: &App) -> Option<usize> {
    other(app).filter(|&k| app.tabs[k].id == app.side.id)
}

/// The tabs on screen, the one in use first.
pub fn shown(app: &App) -> impl Iterator<Item = usize> + use<> {
    std::iter::once(app.cur).chain(partner(app))
}

/// The pane tab `id` is in, as long as it is on screen and shows `loc`: an answer that was asked
/// for there.
pub fn still(app: &App, id: u64, loc: &Loc) -> Option<usize> {
    shown(app).find(|&k| app.tabs[k].id == id && app.tabs[k].loc == *loc)
}

/// The pane that shows this folder, the one in use before the other.
pub fn with_folder(app: &App, dir: Option<&Path>) -> Option<usize> {
    let dir = dir.map(crate::fsys::named);
    shown(app).find(|&k| dir.is_some() && app.tabs[k].loc.folder() == dir.as_deref())
}

fn swap(app: &mut App) {
    let Some(k) = other(app) else { return };
    let was = std::mem::replace(&mut app.cur, k);
    app.side.id = app.tabs[was].id;
    let s = &mut app.side;
    std::mem::swap(&mut app.lay, &mut s.lay);
    std::mem::swap(&mut app.hover, &mut s.hover);
    std::mem::swap(&mut app.drop_hl, &mut s.drop_hl);
    std::mem::swap(&mut app.bars, &mut s.bars);
    std::mem::swap(&mut app.scope_rects, &mut s.scope_rects);
    std::mem::swap(&mut app.picked_sum, &mut s.picked_sum);
}

fn enter(app: &mut App) -> (Focus, bool) {
    debug_assert!(both(app) && !app.guest);
    swap(app);
    app.guest = true;
    (app.focus, std::mem::take(&mut app.kb))
}

fn leave(app: &mut App, was: (Focus, bool)) {
    app.guest = false;
    (app.focus, app.kb) = was;
    swap(app);
}

/// Runs `f` with tab `k`, a pane on screen, as `app.tab()`; everything is back in its place after
/// it, also after a panic.
pub fn with_pane<R>(app: &mut App, k: usize, f: impl FnOnce(&mut App) -> R) -> R {
    if k == app.cur {
        return f(app);
    }
    let was = enter(app);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app)));
    leave(app, was);
    r.unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// Runs `f` for the pane beside the one in use, when one is on screen.
pub fn beside<R>(app: &mut App, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let k = partner(app).filter(|_| !app.guest)?;
    Some(with_pane(app, k, f))
}

/// Runs `f` for every pane on screen: something changed that any of them may show.
pub fn each_shown(app: &mut App, mut f: impl FnMut(&mut App)) {
    f(app);
    beside(app, f);
}

// ---- the mouse ----------------------------------------------------------------------------------

/// The tab in the left or in the right pane on screen. The only one counts as the left.
pub fn half(app: &App, right: bool) -> Option<usize> {
    if both(app) { Some(start(&app.tabs, app.cur) + right as usize) } else { (!right).then_some(app.cur) }
}

/// Whether two panes are open and the one in use is the right one.
pub fn is_right(app: &App) -> bool {
    both(app) && app.tab().right
}

/// Where everything of a pane on screen is.
pub fn lay(app: &App, k: usize) -> &Layout {
    if k == app.cur { &app.lay } else { &app.side.lay }
}

/// The one whose bottom bar ends at the window's bottom right corner.
pub fn last(app: &App) -> usize {
    half(app, true).unwrap_or(app.cur)
}

/// `with_pane` for who reads the pane through a reference: this is the app with pane `k` in use,
/// and dropping it gives the real one back.
pub struct Look {
    app: *mut App,
    was: Option<(Focus, bool)>,
}

pub fn look(app: &mut App, k: usize) -> Look {
    let was = (k != app.cur).then(|| enter(app));
    Look { app, was }
}

impl std::ops::Deref for Look {
    type Target = App;
    fn deref(&self) -> &App {
        unsafe { &*self.app }
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        if let Some(was) = self.was.take() {
            leave(unsafe { &mut *self.app }, was);
        }
    }
}

/// Whether the point is on the pane beside the one in use. What lies over it or belongs to the
/// window (the line between the panes, their closing buttons) is not that pane.
fn on_side(app: &App, x: f32, y: f32) -> bool {
    let l = &app.side.lay;
    both(app) && !app.sheet_open() && (l.pane.contains(x, y) || l.status.contains(x, y)) && app.hit(x, y) == Hit::None
}

/// The same for the mouse: while something is dragged only the pane in use counts.
pub fn over(app: &App, x: f32, y: f32) -> bool {
    matches!(app.drag, Drag::None) && on_side(app, x, y)
}

/// Runs `f` for the pane under the point; that does not make it the one in use.
pub fn under<R>(app: &mut App, x: f32, y: f32, f: impl FnOnce(&mut App) -> R) -> R {
    let k = if over(app, x, y) { other(app) } else { None };
    with_pane(app, k.unwrap_or(app.cur), f)
}

/// The pane under the point, also during a drag; elsewhere the one in use.
pub fn at(app: &App, x: f32, y: f32) -> usize {
    other(app).filter(|_| on_side(app, x, y)).unwrap_or(app.cur)
}

/// The button that closes the pane beside the one in use.
pub fn close_beside(app: &App, x: f32, y: f32) -> Hit {
    if both(app) && app.side.lay.status.right(crate::paint::close_w(app)).contains(x, y) { Hit::PaneClose(!app.tab().right as usize) } else { Hit::None }
}

/// A button goes down: in the other pane it makes that one the one in use, and acts there. False:
/// the name being typed cannot be used, so the press only says so.
pub fn press(app: &mut App, x: f32, y: f32) -> bool {
    if !over(app, x, y) {
        return true;
    }
    // The disk can refuse a name too; it has its field again then.
    if !crate::win::commit_rename(app, false) || crate::win::renaming(app) {
        return false;
    }
    activate(app);
    // Like the click that brings the window forward: on the name of what is selected there it does
    // not begin a rename.
    crate::win::activated();
    true
}

/// The pointer moved: what it is on in the other pane.
pub fn hover(app: &mut App, x: f32, y: f32) {
    let now = match app.hover {
        h @ Hit::PaneClose(_) => h,
        _ if over(app, x, y) => beside(app, |a| a.hit(x, y)).unwrap_or_default(),
        _ => Hit::None,
    };
    if app.side.hover != now {
        app.side.hover = now;
        app.invalidate();
    }
}

/// The pane the pointer is in, and what it is on there.
pub fn pointed(app: &App) -> (usize, Hit) {
    match partner(app) {
        Some(k) if app.hover == Hit::None => (k, app.side.hover),
        _ => (app.cur, app.hover),
    }
}

// ---- the line between ---------------------------------------------------------------------------

/// The left end of the panes, and the width they share.
fn span(app: &App) -> Option<(f32, f32)> {
    both(app).then(|| (app.lay.pane.x.min(app.side.lay.pane.x), app.lay.pane.w + app.side.lay.pane.w))
}

/// How much of it the left one has.
pub fn share(app: &App) -> Option<f32> {
    let (x, w) = span(app)?;
    Some((app.lay.divider?.cx() - 0.5 - x) / w)
}

/// The smallest share a pane can have.
pub fn least_share(app: &App) -> f32 {
    span(app).map_or(0.0, |(_, w)| PANE_MIN / w)
}

/// Gives the left pane that share, as far as neither gets too narrow.
pub fn set_share(app: &mut App, s: f32) {
    let Some((_, w)) = span(app) else { return };
    app.prefs.split = (w * s).clamp(PANE_MIN, w - PANE_MIN) / w;
    app.relayout();
    app.invalidate();
}

/// The dragged line follows the pointer.
pub fn drag(app: &mut App, x: f32) {
    if let (Some((x0, w)), Drag::Panes { grab, .. }) = (span(app), &app.drag) {
        set_share(app, (x - grab - 0.5 - x0) / w);
    }
}

/// The line stays where it is now, in every window and the next time; it was at `was`.
pub fn keep_share(app: &mut App, was: f32) {
    let now = std::mem::replace(&mut app.prefs.split, was);
    crate::prefs::change(app, |p| p.split = now);
    app.relayout();
    // It may have gone from under the pointer.
    if app.hover == Hit::PaneResize {
        app.hover = app.hit(app.bars.mouse.0, app.bars.mouse.1);
    }
}

/// By a step or, with None, to the middle.
pub fn move_share(app: &mut App, by: Option<f32>) {
    let was = app.prefs.split;
    if let Some(s) = share(app) {
        set_share(app, by.map_or(0.5, |d| s + d));
        keep_share(app, was);
    }
}

/// The window was laid out with both panes of its card.
pub fn lay_out(app: &mut App, [left, right]: [Layout; 2]) {
    let Some(k) = other(app) else { return };
    if app.side.id != app.tabs[k].id {
        app.side = Side { id: app.tabs[k].id, fresh: true, ..Default::default() };
    }
    (app.lay, app.side.lay) = if k > app.cur { (left, right) } else { (right, left) };
}

/// ... with one.
pub fn alone(app: &mut App) {
    if app.side.id != 0 {
        app.side = Default::default();
    }
}

/// The lists of both panes together.
pub fn bodies(app: &App) -> Rect {
    if both(app) { app.lay.body.union(&app.side.lay.body) } else { app.lay.body }
}

/// The line is held or under the pointer.
fn line_lit(app: &App) -> bool {
    app.hover == Hit::PaneResize || matches!(app.drag, Drag::Panes { .. })
}

/// What two panes have more than one: the line between them, and one along the top of the pane in
/// use, from the end of one round corner to the start of the other.
pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(d) = app.lay.divider else { return };
    c.vline(d.cx(), d.y, d.b(), t.edge);
    // Under the pointer it is two pixels wide, as the edge of the sidebar is.
    if line_lit(app) {
        c.vline(d.cx() - 1.0 / c.scale, d.y, d.b(), t.edge);
    }
    let p = app.lay.pane.inset(if t.glass.is_some() { layout::PANE_RADIUS } else { layout::CARD_RADIUS }, 0.0);
    let ink = if !app.active { t.ink4 } else if t.mode == Mode::HighContrast { t.accent } else { t.accent_glyph };
    c.round(Rect::new(p.x, p.y, p.w, 2.0).snap(c.scale), 1.0, ink);
}

/// Runs `f` for the panes that show `loc`. False: none does.
pub fn showing(app: &mut App, loc: &Loc, mut f: impl FnMut(&mut App)) -> bool {
    let mut any = false;
    each_shown(app, |app| {
        if app.tab().loc == *loc {
            any = true;
            f(app);
        }
    });
    any
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::View;
    use crate::tabs;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    /// Two panes on folders that exist, `a` with 3 files and `b` with 5; the left one is in use.
    pub fn real(tag: &str) -> (App, PathBuf) {
        let d = std::env::temp_dir().join(format!("fm-panes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (n, files) in [("a", 3), ("b", 5)] {
            std::fs::create_dir_all(d.join(n)).unwrap();
            for i in 0..files {
                std::fs::write(d.join(n).join(format!("{n}{i}.txt")), "x").unwrap();
            }
        }
        let mut app = App::new(Loc::Folder(d.join("a")));
        app.offscreen = true;
        (app.w, app.h) = (1120.0, 720.0);
        app.reload(None);
        open(&mut app, Loc::Folder(d.join("b")));
        assert_eq!((app.tabs.len(), app.cur, app.tabs[0].entries.len(), app.tabs[1].entries.len()), (2, 0, 3, 5));
        (app, d)
    }

    /// The mouse's Back and Forward go back where the pointer is, not where the keyboard is; beside the
    /// panes in the one in use.
    #[test]
    fn the_side_buttons_act_under_the_pointer() {
        let (mut app, d) = real("side");
        let at = |app: &App| [0, 1].map(|k| app.tabs[k].loc.folder().unwrap().file_name().unwrap().to_string_lossy().into_owned());
        app.go(Loc::Folder(d.clone()));
        beside(&mut app, |app| app.go(Loc::Folder(d.clone())));
        let root = d.file_name().unwrap().to_string_lossy().into_owned();
        app.relayout();
        let (left, right) = (app.lay.body, app.side.lay.body);
        assert!(app.cur == 0 && right.x > left.x);
        app.side_button(right.cx(), right.cy(), true);
        assert_eq!((at(&app), app.cur), ([root.clone(), "b".into()], 1));
        app.side_button(right.cx(), right.cy(), false);
        assert_eq!(at(&app), [root.clone(), root.clone()]);
        app.side_button(left.cx(), left.cy(), true);
        assert_eq!((at(&app), app.cur), (["a".into(), root.clone()], 0));
        // The sidebar belongs to neither.
        app.side_button(4.0, 300.0, false);
        assert_eq!((at(&app), app.cur), ([root.clone(), root], 0));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn serving_the_other_pane_leaves_everything_as_it_was() {
        let (mut app, d) = real("serve");
        (app.hover, app.focus, app.kb) = (Hit::Row(1), Focus::Search, true);
        app.drop_hl = Some((Rect::new(1.0, 2.0, 3.0, 4.0), true));
        let state = |a: &App| (a.cur, a.guest, a.hover, a.focus, a.kb, a.drop_hl, a.lay.body, a.side.lay.body, a.side.hover, a.side.id);
        let was = state(&app);
        let seen = with_pane(&mut app, 1, |a| {
            let seen = (a.cur, a.guest, a.hover, a.kb, a.drop_hl.is_none(), a.lay.body.x > was.6.r());
            // What it sets of its own stays with it, what belongs to the window is put back.
            (a.hover, a.focus) = (Hit::Row(4), Focus::Content);
            seen
        });
        assert_eq!(seen, (1, true, Hit::None, false, true, true));
        assert_eq!(with_pane(&mut app, 1, |a| a.hover), Hit::Row(4));
        app.side.hover = Hit::None;
        assert_eq!(state(&app), was);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| with_pane(&mut app, 1, |_| panic!("inside"))));
        assert!(r.is_err());
        assert_eq!(state(&app), was);
        // The one in use needs no change, and a pane that is served does not see a third one.
        assert!(!with_pane(&mut app, 0, |a| a.guest));
        assert_eq!(beside(&mut app, |a| beside(a, |_| ()).is_none()), Some(true));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_late_listing_goes_to_the_pane_that_asked() {
        let (mut app, d) = real("late");
        let come = |app: &mut App, dir: &str, id, n: usize| {
            let v = crate::fsys::list_dir(&d.join(dir), false).unwrap().into_iter().take(n).collect();
            crate::app::finish_dir_list(app, crate::fsys::DirListed { path: d.join(dir), result: Ok(v), id, took: Default::default() });
        };
        let ask = |app: &mut App, k: usize, id| app.tabs[k].req = Some(crate::app::ListReq { id, dir: app.tabs[k].dir(), hidden: false });
        let rows = |app: &App| [0, 1].map(|k| app.tabs[k].entries.len());
        app.tabs[1].sel.select_only(0);
        ask(&mut app, 1, 900_001);
        come(&mut app, "b", 900_001, 2);
        // The selection stays with its item.
        assert_eq!((rows(&app), app.tabs[1].sel.indices(), app.cur, app.guest), ([3, 2], vec![0], 0, false));
        // The same folder in both: the number says whose it is.
        open(&mut app, Loc::Folder(d.join("a")));
        ask(&mut app, 0, 900_002);
        ask(&mut app, 1, 900_003);
        come(&mut app, "a", 900_003, 1);
        assert_eq!(rows(&app), [3, 1]);
        come(&mut app, "a", 900_002, 2);
        assert_eq!(rows(&app), [2, 1]);
        // Under a press it waits, in either.
        ask(&mut app, 1, 900_004);
        app.pressed = Hit::Row(0);
        come(&mut app, "a", 900_004, 3);
        assert_eq!(rows(&app), [2, 1]);
        app.pressed = Hit::None;
        app.flush_deferred();
        assert_eq!(rows(&app), [2, 3]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The middle of row `i` of the pane beside the one in use.
    fn row_beside(app: &mut App, i: usize) -> (f32, f32) {
        beside(app, |a| (a.row_rect(i).x + 60.0, a.row_rect(i).cy())).unwrap()
    }

    /// Its item is selected already, but the click only means the pane.
    #[test]
    fn the_click_that_changes_the_pane_does_not_begin_a_rename() {
        let (mut app, d) = real("rename");
        app.tabs[1].sel.select_only(2);
        let (x, y) = row_beside(&mut app, 2);
        let click = |app: &mut App| {
            assert!(press(app, x, y));
            app.mouse_down(x, y, false, false);
            app.mouse_up(x, y, false, false);
            (app.cur, app.tab().sel.indices(), crate::win::slow_armed())
        };
        assert_eq!(click(&mut app), (1, vec![2], false));
        // Later one there is the slow second click.
        std::thread::sleep(std::time::Duration::from_millis(450));
        assert_eq!(click(&mut app), (1, vec![2], true));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_press_in_the_other_pane_acts_there_at_once() {
        let (mut app, d) = real("press");
        let (x, y) = row_beside(&mut app, 2);
        // Under the pointer it lights up and scrolls, without becoming the one in use.
        app.mouse_move(x, y);
        assert_eq!((app.hover, app.side.hover, pointed(&app), app.cur), (Hit::None, Hit::Row(2), (1, Hit::Row(2)), 0));
        app.h = 200.0;
        app.relayout();
        under(&mut app, x, y, |a| a.wheel(x, y, -60.0, false));
        assert!(app.tabs[1].scroll > 0.0 && app.tabs[0].scroll == 0.0 && app.cur == 0);
        app.tabs[1].scroll = 0.0;
        app.h = 720.0;
        app.relayout();
        assert!(press(&mut app, x, y));
        app.mouse_down(x, y, false, false);
        app.mouse_up(x, y, false, false);
        assert_eq!((app.cur, app.tab().sel.indices(), app.tabs[0].right_on, app.focus), (1, vec![2], true, Focus::Content));
        // On something of the window it changes nothing.
        let l = app.lay.clone();
        for (x, y) in [(l.sidebar.cx(), l.sidebar.b() - 60.0), (l.toolbar.cx(), 5.0), (l.divider.unwrap().cx(), 300.0)] {
            assert!(press(&mut app, x, y));
            assert_eq!(app.cur, 1);
        }
        // While something is dragged only the pane it began in counts.
        app.drag = Drag::Band { origin: (0.0, 0.0), now: (0.0, 0.0), keep: Vec::new() };
        let (x, y) = row_beside(&mut app, 0);
        assert!(press(&mut app, x, y) && app.cur == 1);
        app.drag = Drag::None;
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_pane_closes_and_comes_back_as_a_tab() {
        let (mut app, d) = real("close");
        let places = |app: &App| app.tabs.iter().map(|t| (t.loc.title(), t.right)).collect::<Vec<_>>();
        let is = |v: &[(&str, bool)]| v.iter().map(|x| (x.0.to_string(), x.1)).collect::<Vec<_>>();
        // The button in the other pane's bar closes that one without going there.
        let s = app.side.lay.status;
        let at = (s.r() - 20.0, s.cy());
        app.mouse_move(at.0, at.1);
        assert_eq!((app.hover, app.side.hover), (Hit::PaneClose(1), Hit::PaneClose(1)));
        assert!(press(&mut app, at.0, at.1) && app.cur == 0);
        app.mouse_down(at.0, at.1, false, false);
        app.mouse_up(at.0, at.1, false, false);
        assert_eq!((places(&app), app.cur, both(&app)), (is(&[("a", false)]), 0, false));
        tabs::reopen(&mut app);
        assert_eq!((places(&app), app.cur), (is(&[("a", false), ("b", false)]), 1));
        // The same place on the right, where the work goes on; again: the left one goes.
        toggle(&mut app);
        assert_eq!((places(&app), app.cur, both(&app)), (is(&[("a", false), ("b", false), ("b", true)]), 2, true));
        assert_eq!(app.tab().entries.len(), 5);
        toggle(&mut app);
        assert_eq!((places(&app), app.cur), (is(&[("a", false), ("b", false)]), 1));
        // The one in use closes too: the other takes over.
        toggle(&mut app);
        app.go(Loc::Folder(d.join("a")));
        app.activate(Hit::PaneClose(1));
        assert_eq!((places(&app), app.cur), (is(&[("a", false), ("b", false)]), 1));
        // A whole card closes and comes back whole.
        toggle(&mut app);
        app.close_tab(app.cur);
        assert_eq!(places(&app), is(&[("a", false)]));
        tabs::reopen(&mut app);
        assert_eq!((places(&app), app.cur, both(&app)), (is(&[("a", false), ("b", false), ("b", true)]), 2, true));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Columns in a pane: the preview beside the active column is whole or not there, never a cut strip.
    #[test]
    fn columns_have_a_whole_preview_or_none() {
        let (mut app, d) = real("columns");
        let mut seen = [false; 2];
        for w in 760..1300 {
            app.w = w as f32;
            app.relayout();
            for k in shown(&app).collect::<Vec<_>>() {
                with_pane(&mut app, k, |a| {
                    a.tab_mut().view = View::Columns;
                    let (all, room) = (crate::views::columns_width(a), a.lay.body.w);
                    assert!(all <= room, "{w}: {all} in {room}");
                    seen[(all > crate::layout::COL_W) as usize] = true;
                });
            }
        }
        assert_eq!(seen, [true; 2]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn two_panes_need_room() {
        let (mut app, d) = real("room");
        app.w = 500.0;
        app.relayout();
        // Only the one in use shows, and the strip says that there is more.
        assert!(!both(&app) && app.lay.tabs.is_some() && app.lay.divider.is_none());
        open(&mut app, Loc::Computer);
        assert_eq!(app.status_note.as_ref().map(|n| n.text.as_str()), Some(NARROW));
        assert_eq!(app.tabs[1].loc, Loc::Folder(d.join("b")));
        // F6 goes to the hidden one.
        crate::focus::next_area(&mut app, false);
        assert_eq!((app.cur, app.tab().entries.len(), app.focus), (1, 5, Focus::Content));
        crate::focus::next_area(&mut app, true);
        assert_eq!(app.cur, 0);
        app.w = 1120.0;
        app.relayout();
        assert!(both(&app) && app.lay.tabs.is_none());
        // With one pane there is nothing to open for in a narrow window.
        toggle(&mut app);
        app.w = 500.0;
        app.relayout();
        app.status_note = None;
        toggle(&mut app);
        assert_eq!((app.tabs.len(), app.lay.tabs.is_some(), app.status_note.as_ref().map(|n| n.text.as_str())), (1, false, Some(NARROW)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_line_between_moves_by_mouse_and_keys() {
        let (mut app, d) = real("line");
        let was = share(&app).unwrap();
        assert!((was - 0.5).abs() < 0.01);
        let at = app.lay.divider.unwrap();
        assert!(!line_lit(&app));
        app.mouse_move(at.x + 1.0, 300.0);
        assert!(line_lit(&app));
        app.mouse_down(at.x + 1.0, 300.0, false, false);
        app.mouse_move(at.x + 81.0, 300.0);
        assert!((app.lay.divider.unwrap().x - at.x - 80.0).abs() <= 1.0);
        // Neither gets narrower than it may.
        app.mouse_move(5000.0, 300.0);
        assert_eq!(app.side.lay.pane.w, PANE_MIN);
        app.mouse_move(-5000.0, 300.0);
        assert_eq!(app.lay.pane.w, PANE_MIN);
        assert!(line_lit(&app));
        // The line stopped before the pointer did: it goes out without another move.
        app.mouse_up(-5000.0, 300.0, false, false);
        assert!(!line_lit(&app));
        let left = share(&app).unwrap();
        crate::focus::to(&mut app, Hit::PaneResize);
        assert!(crate::focus::key(&mut app, VK_RIGHT, false, false, false));
        assert!((share(&app).unwrap() - left - 0.05).abs() < 0.005);
        assert_eq!(app.focus, Focus::Bar(Hit::PaneResize));
        crate::focus::key(&mut app, VK_HOME, false, false, false);
        assert_eq!(app.prefs.split, 0.5);
        crate::focus::key(&mut app, VK_LEFT, false, false, false);
        // A double click takes it to the middle, away from the pointer.
        let x = app.lay.divider.unwrap().cx();
        app.mouse_move(x, 300.0);
        assert!(line_lit(&app));
        app.second_press(x, 300.0, false, false);
        assert_eq!(app.prefs.split, 0.5);
        assert!(!line_lit(&app));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_keyboard_goes_through_both_lists() {
        let (mut app, d) = real("keys");
        let round = |app: &mut App, back| {
            let mut v = Vec::new();
            for _ in 0..40 {
                crate::focus::next(app, back);
                v.push((app.cur, app.focus));
                if v.len() > 2 && app.focus == Focus::Content && v.iter().filter(|x| x.1 == Focus::Content).count() == 2 {
                    break;
                }
            }
            v
        };
        // From the left list to the right one, then the parts, the line last, and the left one.
        let v = round(&mut app, false);
        assert_eq!((v[0], v[v.len() - 1]), ((1, Focus::Content), (0, Focus::Content)));
        assert_eq!(v[v.len() - 2], (1, Focus::Bar(Hit::PaneResize)));
        assert!(v.contains(&(1, Focus::Search)));
        // Back the same way: past the line to the list Tab was in.
        let w = round(&mut app, true);
        assert_eq!((w[0], w[w.len() - 2], w[w.len() - 1]), ((0, Focus::Bar(Hit::PaneResize)), (1, Focus::Content), (0, Focus::Content)));
        // Begun on the right the left one is the second.
        activate(&mut app);
        let v = round(&mut app, false);
        assert_eq!((v[0].0, v[v.len() - 1].0), (0, 1));
        // F6 takes them as they lie; the address needs a window.
        crate::focus::next_area(&mut app, true);
        assert_eq!((app.cur, app.focus), (0, Focus::Content));
        crate::focus::next_area(&mut app, false);
        assert_eq!((app.cur, app.focus), (1, Focus::Content));
        app.focus = Focus::Search;
        crate::focus::next_area(&mut app, false);
        assert_eq!((app.cur, app.focus), (0, Focus::Content));
        crate::focus::next_area(&mut app, true);
        assert_eq!((app.cur, app.focus), (0, Focus::Search));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// One preview stands beside both: whichever pane is in use, it takes the mouse and is one
    /// Shift+Tab from that pane's list, and a change of the pane gives the keyboard to the list.
    #[test]
    fn both_panes_share_the_preview() {
        use crate::preview::{Content, Part};
        let (mut app, d) = real("preview");
        app.w = 1500.0;
        app.preview_on = true;
        app.relayout();
        let p = app.lay.preview.unwrap();
        assert!(both(&app) && app.side.lay.preview == Some(p) && p.x >= app.side.lay.pane.r());
        // Shown without reading a file.
        app.pane.content = Content::Media;
        app.pane.play = Some(p.center(44.0, 44.0));
        let play = Hit::Preview(Part::Play);
        for used in [0, 1] {
            assert_eq!((app.cur, app.focus, app.hit(p.cx(), p.cy())), (used, Focus::Content, play));
            assert!(press(&mut app, p.cx(), p.cy()) && !over(&app, p.cx(), p.cy()));
            crate::focus::next(&mut app, true);
            assert_eq!((app.cur, app.focus), (used, Focus::Bar(play)));
            assert!(crate::focus::key(&mut app, VK_ESCAPE, false, false, false) && app.focus == Focus::Content);
            crate::focus::next(&mut app, true);
            activate(&mut app);
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_picker_has_one_pane() {
        let (mut app, d) = real("pick");
        toggle(&mut app);
        app.pick = Some(crate::pick::Picker::offline(Default::default()));
        app.key(VK_D, true, true, false);
        assert_eq!(app.tabs.len(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Whoever learns that a pane is out of date only marks it.
    #[test]
    fn the_other_pane_catches_up() {
        let (mut app, d) = real("stale");
        std::fs::write(d.join("b").join("new.txt"), "x").unwrap();
        app.tabs[1].stale = true;
        app.pressed = Hit::Row(0);
        catch_up(&mut app);
        assert_eq!(app.tabs[1].entries.len(), 5);
        app.pressed = Hit::None;
        catch_up(&mut app);
        assert_eq!((app.tabs[1].entries.len(), app.tabs[1].stale, app.cur), (6, false, 0));
        // It was hidden meanwhile: listed again when its card opens.
        app.new_tab(Loc::Computer);
        std::fs::remove_file(d.join("b").join("new.txt")).unwrap();
        app.switch_tab(0);
        catch_up(&mut app);
        assert_eq!((app.cur, app.tabs[1].entries.len()), (0, 5));
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn loc(k: usize) -> Loc {
        Loc::Folder(format!(r"X:\{k}").into())
    }

    /// `cards` as text, the halves of each: "0", "1|2" (of places X:\0, X:\1 …).
    pub fn window(cards: &[&str]) -> App {
        let mut a = App::new(Loc::Computer);
        a.offscreen = true;
        (a.w, a.h) = (1120.0, 720.0);
        a.tabs.clear();
        for c in cards {
            for (k, n) in c.split('|').enumerate() {
                let mut t = Tab::new(loc(n.parse().unwrap()), View::List);
                t.right = k > 0;
                a.tabs.push(t);
            }
        }
        a.relayout();
        a
    }

    fn cards(a: &App) -> Vec<String> {
        starts(&a.tabs).map(|k| title(&a.tabs, k)).collect()
    }

    #[test]
    fn only_the_shown_tab_is_reached() {
        let mut app = App::new(Loc::Computer);
        app.tabs.push(Tab::new(Loc::Recents, View::List));
        let mut ids = Vec::new();
        each_shown(&mut app, |a| ids.push(a.tab().id));
        assert_eq!(ids, [app.tabs[0].id]);
        assert!(showing(&mut app, &Loc::Computer, |a| a.tab_mut().stale = true));
        assert!(!showing(&mut app, &Loc::Recents, |a| a.tab_mut().stale = true));
        assert_eq!((app.tabs[0].stale, app.tabs[1].stale), (true, false));
        assert_ne!(app.tabs[0].id, app.tabs[1].id);
    }

    #[test]
    fn a_card_is_counted_moved_and_closed_whole() {
        let mut a = window(&["0", "1|2", "3"]);
        assert_eq!((count(&a.tabs), slot(&a.tabs, 2), slot(&a.tabs, 3), nth(&a.tabs, 2)), (3, 1, 2, 3));
        // One divided card alone is one tab: no strip.
        assert!(a.lay.tabs.is_some() && window(&["0|1"]).lay.tabs.is_none());
        a.switch_tab(1);
        turn(&mut a);
        assert_eq!((a.cur, a.tab().loc.title()), (2, "2".into()));
        // The half used last opens again.
        a.switch_tab(0);
        a.switch_tab(1);
        assert_eq!(a.cur, 2);
        shift(&mut a, |t| nth(t, 0));
        assert_eq!((cards(&a), a.cur), (vec!["1 | 2".into(), "0".into(), "3".into()], 1));
        // A new tab opens behind the whole card.
        a.new_tab(loc(7));
        assert_eq!((cards(&a), a.cur), (vec!["1 | 2".into(), "7".into(), "0".into(), "3".into()], 2));
        a.switch_tab(0);
        a.close_tab(a.cur);
        assert_eq!((cards(&a), a.cur), (vec!["7".into(), "0".into(), "3".into()], 0));
        tabs::reopen(&mut a);
        assert_eq!((cards(&a), a.cur), (vec!["1 | 2".into(), "7".into(), "0".into(), "3".into()], 1));
        // One half alone: the other stays, in use.
        let gone = part(&mut a, 1);
        assert_eq!((gone.loc.title(), gone.right, a.cur), ("2".into(), false, 0));
        assert_eq!(cards(&a), ["1", "7", "0", "3"]);
    }

    /// The place a closed card had may be inside another one by now.
    #[test]
    fn a_card_never_lands_inside_another() {
        for card in ["8", "8|9"] {
            window(&["0", "1", card]).close_tab(2);
            // Its place is a right half here.
            let mut b = window(&["3", "1|2", "4"]);
            tabs::reopen(&mut b);
            assert_eq!(cards(&b), ["3", "1 | 2", &title(&window(&[card]).tabs, 0), "4"]);
            assert_eq!(b.cur, 3);
        }
        let mut a = window(&["1|2"]);
        assert_eq!(insert(&mut a, 1, window(&["8|9"]).tabs), 2);
        assert_eq!((cards(&a), a.cur), (vec!["1 | 2".into(), "8 | 9".into()], 0));
        // A half without its left one is a tab like any other.
        let mut t = window(&["1|2"]).tabs;
        t.remove(0);
        insert(&mut a, 0, t);
        assert_eq!((cards(&a), a.cur), (vec!["2".into(), "1 | 2".into(), "8 | 9".into()], 1));
    }

    /// Any order of tab and pane commands leaves whole cards and loses no tab.
    #[test]
    fn any_sequence_keeps_the_halves_together() {
        let mut seed = 20260823u32;
        let mut dice = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as usize % n
        };
        for round in 0..60 {
            let mut a = window(&["0", "1|2", "3", "4|5"]);
            let mut next = 6;
            // Closed ones, the last at the end: what comes back is known.
            let mut gone: Vec<Vec<usize>> = Vec::new();
            let num = |t: &Tab| t.loc.title().parse::<usize>().unwrap();
            let mut here: Vec<usize> = (0..6).collect();
            for step in 0..60 {
                let k = nth(&a.tabs, dice(count(&a.tabs)));
                let c: Vec<usize> = a.tabs[card(&a.tabs, k)].iter().map(num).collect();
                match dice(10) {
                    0 => {
                        a.new_tab(loc(next));
                        here.push(next);
                        next += 1;
                    }
                    1 if other(&a).is_none() => {
                        join(&mut a, Tab::new(loc(next), View::List));
                        here.push(next);
                        next += 1;
                    }
                    2 => turn(&mut a),
                    3 if other(&a).is_some() => {
                        let which = if dice(2) == 0 { a.cur } else { other(&a).unwrap() };
                        let t = part(&mut a, which);
                        here.retain(|n| *n != num(&t));
                    }
                    4 if count(&a.tabs) > 1 => {
                        a.close_tab(k + dice(c.len()));
                        here.retain(|n| !c.contains(n));
                        gone.push(c);
                    }
                    5 if !gone.is_empty() => {
                        tabs::reopen(&mut a);
                        let back = gone.pop().unwrap();
                        assert_eq!(a.tabs[card(&a.tabs, a.cur)].iter().map(num).collect::<Vec<_>>(), back);
                        here.extend(back);
                    }
                    6 => {
                        let to = dice(count(&a.tabs));
                        shift(&mut a, |t| nth(t, to));
                    }
                    7 => a.switch_tab(k),
                    8 => show(&mut a, k + dice(c.len())),
                    9 => a.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB, true, dice(2) == 0, false).then_some(()).unwrap(),
                    _ => {}
                }
                a.relayout();
                assert!(sound(&a.tabs) && a.cur < a.tabs.len(), "{round} {step}");
                let on = start(&a.tabs, a.cur);
                assert!(card(&a.tabs, on).len() == 1 || a.tabs[on].right_on == a.tabs[a.cur].right, "{round} {step}: the half in use");
                let mut have: Vec<usize> = a.tabs.iter().map(num).collect();
                have.sort();
                here.sort();
                assert_eq!(have, here, "{round} {step}");
            }
        }
    }
}
