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
use crate::app::{App, Focus, Hit, Loc, Tab};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::layout::{self, Layout};
use crate::theme::{Mode, Theme};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::Path;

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

/// `loc` in the other pane, which opens for it. The work stays in this one.
pub fn open(app: &mut App, loc: Loc) {
    if other(app).is_none() {
        let mut t = Tab::new(loc, crate::app::View::List);
        crate::viewstore::enter(&mut t, false);
        t.stale = true;
        join(app, t);
        app.relayout();
        catch_up(app);
    } else {
        beside(app, |a| a.go(loc));
    }
    app.invalidate();
}

/// The other pane is the one in use now, and the window's own parts follow it.
pub fn activate(app: &mut App) {
    if !both(app) {
        turn(app);
        return app.after_tab_switch();
    }
    swap(app);
    let a = start(&app.tabs, app.cur);
    app.tabs[a].right_on = app.cur > a;
    app.focus = Focus::Content;
    app.tsel = Default::default();
    crate::win::set_title(app);
    crate::win::sync_search_field(app);
    app.flush_deferred();
    app.invalidate();
}

/// Brings the pane beside the one in use up to date: before every painting, and when a press, a
/// drag or a rename is over. Whoever learns that it is not only says so (`Tab::stale`) and
/// repaints the window.
pub fn catch_up(app: &mut App) {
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
    lay: Layout,
    hover: Hit,
    drop_hl: Option<(Rect, bool)>,
    pub bars: crate::scroll::State,
    scope_rects: RefCell<Vec<Rect>>,
    picked_sum: Cell<(u64, u64)>,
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
    shown(app).find(|&k| dir.is_some() && app.tabs[k].loc.folder() == dir)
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

/// What two panes have more than one: the line between them, and one along the top of the pane in
/// use, from the end of one round corner to the start of the other.
pub fn paint(app: &App, c: &mut Canvas, t: &Theme) {
    let Some(d) = app.lay.divider else { return };
    c.vline(d.cx(), d.y, d.b(), t.edge);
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
    use std::path::PathBuf;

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
