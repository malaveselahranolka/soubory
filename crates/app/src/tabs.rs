//! Tabs: the strip with more tabs than fit (it scrolls, and a list names them all), its menu,
//! dragging a tab to another place, window or out into its own, closed tabs that come back, and
//! the menu of places behind Back and Forward.
use crate::app::{App, Drag, Hit, Loc, Tab};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::panes;
use crate::theme::Theme;
use std::cell::RefCell;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Narrower than this a tab says nothing, and its close button is half of it.
const MIN_W: f32 = 120.0;
/// The button listing all tabs, beside the plus once they do not fit.
const LIST_W: f32 = 28.0;
/// A tab dragged this far off the strip leaves the window.
const TEAR: f32 = 24.0;
const CAP: usize = 20;
/// Back or Forward held down.
pub const TIMER: usize = 0xD0A2;

thread_local! {
    /// Closed cards of all windows, the last one at the end, each with the place it had.
    static CLOSED: RefCell<Vec<(usize, Vec<Tab>)>> = const { RefCell::new(Vec::new()) };
}

/// `f` for every tab that was closed and can come back; whether it was true for one.
pub fn each_closed(mut f: impl FnMut(&mut Tab) -> bool) -> bool {
    CLOSED.with(|c| c.borrow_mut().iter_mut().flat_map(|c| &mut c.1).fold(false, |any, t| f(t) | any))
}

struct Strip {
    /// Where tabs show (they may reach past it on both sides).
    area: Rect,
    list: Option<Rect>,
    plus: Rect,
    w: f32,
    scroll: f32,
}

fn strip(app: &App, r: Rect) -> Strip {
    let plus = r.right(36.0);
    let mut area = r.cut_right(36.0);
    let n = panes::count(&app.tabs) as f32;
    let mut s = Strip { area, list: None, plus, w: area.w / n, scroll: 0.0 };
    if s.w < MIN_W {
        s.list = Some(area.right(LIST_W));
        area = area.cut_right(LIST_W);
        s.area = area;
        s.w = MIN_W;
        s.scroll = app.tabs_scroll.clamp(0.0, (MIN_W * n - area.w).max(0.0));
    }
    s
}

/// Every tab's rect (both halves of a card have the same one), and the plus button's.
pub fn rects(app: &App, r: Rect) -> (Vec<Rect>, Rect) {
    let s = strip(app, r);
    let mut v: Vec<Rect> = (0..app.tabs.len()).map(|k| Rect::new(s.area.x - s.scroll + s.w * panes::slot(&app.tabs, k) as f32, r.y, s.w, r.h)).collect();
    // The dragged one is under the pointer, not in its slot.
    if let Drag::Tab { grab, to: Some((x, y)), .. } = app.drag {
        if !out(app, y) {
            v[panes::start(&app.tabs, app.cur)].x = (x - grab).clamp(s.area.x, (s.area.r() - s.w).max(s.area.x));
        }
    }
    (v, s.plus)
}

/// The tabs to draw, in the order to draw them: a dragged one over the others.
pub fn shown<'a>(app: &'a App, rects: &'a [Rect]) -> impl Iterator<Item = (usize, &'a Rect)> {
    let last = matches!(app.drag, Drag::Tab { to: Some(_), .. }).then_some(panes::start(&app.tabs, app.cur));
    let view = app.lay.tabs.unwrap_or_default();
    let all = move |k: &(usize, &Rect)| !app.tabs[k.0].right && k.1.r() > view.x && k.1.x < view.r();
    rects.iter().enumerate().filter(move |(k, _)| Some(*k) != last).chain(last.and_then(|k| rects.get(k).map(|r| (k, r)))).filter(all)
}

/// Keeps drawn tabs off what is beside the strip. True: `pop_clip` after them.
pub fn clip(app: &App, c: &mut Canvas, r: Rect) -> bool {
    let s = strip(app, r);
    if s.list.is_some() {
        c.push_clip(s.area);
    }
    s.list.is_some()
}

/// The button with the list of all tabs, when they do not fit.
pub fn paint_list(app: &App, c: &mut Canvas, t: &Theme, r: Rect) {
    let Some(b) = strip(app, r).list else { return };
    let glass = t.glass.is_some();
    if app.hover == Hit::TabList {
        c.round(b.center(26.0, 24.0).offset(0.0, if glass { 1.5 } else { 0.0 }), if glass { 12.0 } else { 5.0 }, t.hover);
    }
    c.icon(crate::phosphor::Ico::CaretDown, crate::phosphor::Weight::Bold, b.offset(0.0, if glass { 1.5 } else { 0.0 }), 11.0, t.ink2);
    if !glass {
        c.vline(b.x, b.y, b.b(), t.edge);
        c.hline(b.x, b.r(), b.b() - 1.0 / c.scale, t.edge);
    } else {
        // As high as the capsules.
        c.vline(b.x, b.y + 5.0, b.b() - 2.0, t.edge);
    }
}

/// The button that lists the tabs, when they do not fit.
pub fn list_rect(app: &App) -> Option<Rect> {
    app.lay.tabs.and_then(|r| strip(app, r).list)
}

/// Where a tab's name goes. A narrow one gives it the whole width until the close button shows.
pub fn label(r: Rect, hot: bool) -> Rect {
    match (r.w < 180.0, hot) {
        (false, _) => r.inset(32.0, 0.0),
        (true, false) => r.inset(10.0, 0.0),
        (true, true) => Rect::new(r.x + 30.0, r.y, r.w - 38.0, r.h),
    }
}

/// Tab `k` comes into sight.
pub fn reveal(app: &mut App, k: usize) {
    let Some(r) = app.lay.tabs else { return };
    let s = strip(app, r);
    if s.list.is_some() {
        let x = s.w * panes::slot(&app.tabs, k) as f32;
        app.tabs_scroll = s.scroll.clamp((x + s.w - s.area.w).max(0.0), x.max(0.0));
    }
}

/// The wheel over the strip scrolls it. False: not over it, or nothing to scroll.
pub fn wheel(app: &mut App, x: f32, y: f32, delta: f32) -> bool {
    let Some(r) = app.lay.tabs.filter(|r| r.contains(x, y)) else { return false };
    let s = strip(app, r);
    if s.list.is_some() {
        app.tabs_scroll = (s.scroll - delta / 120.0 * s.w).clamp(0.0, (s.w * panes::count(&app.tabs) as f32 - s.area.w).max(0.0));
        app.invalidate();
    }
    true
}

pub fn list_menu(app: &mut App) {
    let Some(b) = list_rect(app) else { return };
    let items: Vec<(String, bool)> = panes::starts(&app.tabs).map(|k| (panes::title(&app.tabs, k), k == panes::start(&app.tabs, app.cur))).collect();
    if let Some(k) = crate::shell::pick_menu(app, &items, crate::win::to_screen(app, b.x, b.b() + 2.0)) {
        app.switch_tab(panes::nth(&app.tabs, k));
    }
}

// ---- opening and closing ----------------------------------------------------------------------

/// The same place seen the same way, without its items: they are listed when it is shown.
pub fn copy(t: &Tab) -> Tab {
    let mut new = Tab::new(t.loc.clone(), t.view);
    crate::viewstore::Look::of(t).put(&mut new);
    new.hist = t.hist.clone();
    crate::app::Step::of(t).put(&mut new);
    new.find.from = t.find.from.clone();
    new.stale = true;
    (new.right, new.right_on) = (t.right, t.right_on);
    new
}

/// The card of tab `i` is being closed: Ctrl+Shift+T brings it back. A picker's go with it.
pub fn closing(app: &App, i: usize) {
    let c = panes::card(&app.tabs, i);
    closed(app, c.start, app.tabs[c].iter().map(copy).collect());
}

pub fn closed(app: &App, i: usize, card: Vec<Tab>) {
    if app.pick.is_none() {
        CLOSED.with(|c| {
            let mut c = c.borrow_mut();
            c.push((i, card));
            if c.len() > CAP {
                c.remove(0);
            }
        });
    }
}

/// Its tabs can come back in another window, the shown one first.
pub fn window_closing(app: &App) {
    let cur = panes::start(&app.tabs, app.cur);
    panes::starts(&app.tabs).filter(|&k| k != cur).chain([cur]).for_each(|k| closing(app, k));
}

/// Runs `f` with the tabs it opens put behind the others (the middle button).
pub fn behind(app: &mut App, f: impl FnOnce(&mut App)) {
    app.behind = true;
    f(app);
    app.behind = false;
}

pub fn reopen(app: &mut App) {
    if app.pick.is_some() {
        return;
    }
    let Some((i, t)) = CLOSED.with(|c| c.borrow_mut().pop()) else { return };
    put(app, i, t);
}

fn put(app: &mut App, i: usize, card: Vec<Tab>) {
    crate::win::end_rename(app);
    let i = panes::insert(app, i, card);
    app.cur = panes::landing(&app.tabs, i);
    app.after_tab_switch();
}

fn duplicate(app: &mut App, i: usize) {
    let c = panes::card(&app.tabs, i);
    let new = app.tabs[c.clone()].iter().map(copy).collect();
    put(app, c.end, new);
}

/// Closes all cards but those `keep` wants (asked with the first tab of each); card `i` is one of
/// them and becomes the current one.
fn close_but(app: &mut App, i: usize, keep: impl Fn(usize) -> bool) {
    crate::win::end_rename(app);
    let kept_current = keep(panes::start(&app.tabs, app.cur));
    let out: Vec<usize> = panes::starts(&app.tabs).filter(|&k| !keep(k)).collect();
    for k in out.into_iter().rev() {
        closing(app, k);
        panes::remove(app, k);
    }
    if kept_current {
        app.relayout();
        app.invalidate();
    } else {
        app.cur = panes::landing(&app.tabs, i);
        app.after_tab_switch();
    }
    crate::session::touch();
}

/// The menu of tab `i`, or of the strip's free space.
pub fn menu(app: &mut App, i: Option<usize>, pt: POINT) {
    let closed = app.pick.is_none() && CLOSED.with(|c| !c.borrow().is_empty());
    let n = panes::count(&app.tabs);
    let k = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let sep = || {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        };
        if let Some(i) = i {
            crate::shell::append(m, 1, "Zavřít kartu\tCtrl+W", false, true);
            crate::shell::append(m, 2, "Zavřít ostatní karty", false, n > 1);
            crate::shell::append(m, 3, "Zavřít karty vpravo", false, panes::card(&app.tabs, i).end < app.tabs.len());
            sep();
            crate::shell::append(m, 4, "Duplikovat kartu", false, true);
            if app.pick.is_none() {
                crate::shell::append(m, 5, "Přesunout do nového okna", false, n > 1);
            }
            sep();
        } else {
            crate::shell::append(m, 7, "Nová karta\tCtrl+T", false, true);
        }
        crate::shell::append(m, 6, "Znovu otevřít zavřenou kartu\tCtrl+Shift+T", false, closed);
        let k = crate::shell::track(app, m, pt);
        let _ = DestroyMenu(m);
        k
    };
    match (k, i.filter(|&i| i < app.tabs.len())) {
        (1, Some(i)) => app.close_tab(i),
        (2, Some(i)) => close_but(app, 0, |k| k == i),
        (3, Some(i)) => close_but(app, i, |k| k <= i),
        (4, Some(i)) => duplicate(app, i),
        (5, Some(i)) => to_new_window(app, i, None),
        (6, _) => reopen(app),
        (7, _) => app.new_tab(app.tab().loc.clone()),
        _ => {}
    }
}

// ---- dragging ---------------------------------------------------------------------------------

pub fn press(app: &mut App, i: usize, x: f32, y: f32) {
    if let Some(r) = crate::paint::tab_rect(app, i) {
        app.drag = Drag::Tab { i, at: (x, y), grab: x - r.x, to: None };
    }
}

fn out(app: &App, y: f32) -> bool {
    app.pick.is_none() && app.lay.tabs.is_some_and(|r| y < r.y - TEAR || y > r.b() + TEAR)
}

pub fn drag(app: &mut App, x: f32, y: f32) {
    let Drag::Tab { i, at, grab, to } = app.drag else { return };
    if to.is_none() {
        if (x - at.0).abs().max((y - at.1).abs()) < 6.0 {
            return;
        }
        app.switch_tab(i);
    }
    app.drag = Drag::Tab { i, at, grab, to: Some((x, y)) };
    let Some(r) = app.lay.tabs else { return };
    if out(app, y) {
        // Nothing moves under the pointer out there: the cursor says the tab is still held.
        unsafe {
            SetCursor(LoadCursorW(None, IDC_SIZEALL).ok());
        }
    } else {
        unsafe {
            SetCursor(LoadCursorW(None, IDC_ARROW).ok());
        }
        let s = strip(app, r);
        // The slot its middle is over.
        let k = ((x - grab + s.w / 2.0 - s.area.x + s.scroll) / s.w).clamp(0.0, panes::count(&app.tabs) as f32 - 1.0) as usize;
        if k != panes::slot(&app.tabs, app.cur) {
            panes::shift(app, |t| panes::nth(t, k));
            reveal(app, app.cur);
            crate::session::touch();
        }
    }
    app.invalidate();
}

/// The button is up. False: the tab was only clicked.
pub fn drop(app: &mut App, x: f32, y: f32) -> bool {
    let Drag::Tab { to: Some(_), .. } = app.drag else { return false };
    app.drag = Drag::None;
    app.pressed = Hit::None;
    app.invalidate();
    if out(app, y) {
        let pt = crate::win::to_screen(app, x, y);
        match crate::win::main_window_at(pt) {
            Some(h) if h != app.hwnd => to_window(app, h, pt),
            _ => to_new_window(app, app.cur, Some(pt)),
        }
    }
    app.flush_deferred();
    true
}

/// Esc: back where it was.
pub fn cancel(app: &mut App) {
    if let Drag::Tab { i, to, .. } = std::mem::replace(&mut app.drag, Drag::None) {
        if to.is_some() {
            panes::shift(app, |_| i);
        }
    }
    app.pressed = Hit::None;
    app.flush_deferred();
    app.invalidate();
}

/// Takes the card of tab `i` out of a window that keeps others.
fn take(app: &mut App, i: usize) -> Vec<Tab> {
    crate::win::end_rename(app);
    let mut card = panes::remove(app, i);
    for t in &mut card {
        // Listings under way come back to this window: the other one asks anew.
        t.stale |= t.loading || t.req.is_some();
        (t.req, t.pending_list, t.pending_order, t.again, t.waiting) = (None, None, None, false, false);
        crate::views::forget_requests(t);
    }
    app.after_tab_switch();
    card
}

fn to_window(app: &mut App, h: windows::Win32::Foundation::HWND, pt: POINT) {
    let Some(there) = crate::win::app_at(h) else { return };
    if there.pick.is_some() || there.sheet_open() || there.busy() || panes::count(&app.tabs) < 2 {
        return;
    }
    let (x, y) = crate::win::to_client(there, pt);
    // Only its top is a place for tabs; the list below it is one for files.
    if y > there.lay.tabs.map_or(there.lay.toolbar.b() + TEAR, |r| r.b() + TEAR) {
        return;
    }
    let k = there.lay.tabs.map_or(there.tabs.len(), |r| {
        let s = strip(there, r);
        panes::nth(&there.tabs, ((x - s.area.x + s.scroll) / s.w).round().max(0.0) as usize)
    });
    let card = take(app, app.cur);
    put(there, k, card);
    unsafe {
        let _ = SetForegroundWindow(there.hwnd);
    }
}

/// Tab `i` in a window of its own: under the pointer, or down and right of this one.
fn to_new_window(app: &mut App, i: usize, pt: Option<POINT>) {
    if panes::count(&app.tabs) < 2 {
        return;
    }
    let Some(h) = crate::win::open_window(app.tabs[panes::landing(&app.tabs, i)].loc.clone(), Some(app.hwnd), None) else { return };
    let Some(there) = crate::win::app_at(h) else { return };
    there.tabs = take(app, i);
    there.cur = panes::landing(&there.tabs, 0);
    (there.side_pref, there.sidebar_w, there.preview_on) = (app.side_pref, app.sidebar_w, app.preview_on);
    there.after_tab_switch();
    if let Some(p) = pt {
        crate::win::place_at(app, there, p);
    }
    unsafe {
        let _ = SetForegroundWindow(h);
    }
}

// ---- Back and Forward -------------------------------------------------------------------------

/// Places behind Back or Forward, the nearest first.
fn places(app: &App, back: bool) -> Vec<Loc> {
    let h = &app.tab().hist;
    if back { h.entries_back().map(|x| x.loc.clone()).take(CAP).collect() } else { h.entries_fwd().map(|x| x.loc.clone()).take(CAP).collect() }
}

/// Back or Forward pressed: held for half a second it lists the places.
pub fn hold(app: &App) {
    unsafe {
        SetTimer(Some(app.hwnd), TIMER, 500, None);
    }
}

pub fn held(app: &mut App) {
    unsafe {
        let _ = KillTimer(Some(app.hwnd), TIMER);
    }
    let h = app.pressed;
    if matches!(h, Hit::Back | Hit::Fwd) && app.hover == h {
        app.pressed = Hit::None;
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
        history_menu(app, h == Hit::Back);
    }
}

pub fn history_menu(app: &mut App, back: bool) {
    let items: Vec<(String, bool)> = places(app, back).iter().map(|l| (l.title(), false)).collect();
    if items.is_empty() {
        return;
    }
    let b = if back { app.lay.back } else { app.lay.fwd };
    if let Some(k) = crate::shell::pick_menu(app, &items, crate::win::to_screen(app, b.x, b.b() + 2.0)) {
        app.travel(back, k + 1);
    }
}

/// The place one step back or forward, in a tab of its own.
pub fn step_behind(app: &mut App, back: bool) {
    if let Some(l) = places(app, back).into_iter().next() {
        behind(app, |a| a.new_tab(l));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::View;

    fn app(n: usize) -> App {
        let loc = |k: usize| Loc::Folder(format!(r"X:\{k}").into());
        let mut a = App::new(loc(0));
        a.tabs = (0..n).map(|k| Tab::new(loc(k), View::List)).collect();
        (a.w, a.h) = (1120.0, 720.0);
        a.offscreen = true;
        a.relayout();
        a
    }

    fn names(a: &App) -> Vec<String> {
        a.tabs.iter().map(|t| t.loc.title()).collect()
    }

    #[test]
    fn many_tabs_keep_a_usable_width() {
        for n in [2, 3, 8, 9, 14, 40] {
            let mut a = app(n);
            let r = a.lay.tabs.unwrap();
            for cur in [0, n / 2, n - 1] {
                a.switch_tab(cur);
                let (v, _) = rects(&a, r);
                assert!(v[cur].w >= MIN_W && v[cur].x >= r.x - 0.1 && v[cur].r() <= r.r() - 36.0 + 0.1, "{n} {cur}");
                // Its middle switches, only its left end closes.
                assert_eq!(crate::paint::tab_hit(&a, v[cur].cx(), r.cy()), Hit::Tab(cur));
                assert_eq!(crate::paint::tab_hit(&a, v[cur].x + 10.0, r.cy()), Hit::TabClose(cur));
                assert_eq!(crate::paint::tab_hit(&a, v[cur].x + 30.0, r.cy()), Hit::Tab(cur));
            }
            assert_eq!(list_rect(&a).is_some_and(|b| b.contains(r.r() - 40.0, r.cy())), n > 7, "{n}");
        }
        // The wheel reaches both ends and stops there.
        let mut a = app(40);
        let r = a.lay.tabs.unwrap();
        for _ in 0..60 {
            assert!(wheel(&mut a, r.cx(), r.cy(), -120.0));
        }
        assert!(rects(&a, r).0[39].r() <= r.r());
        for _ in 0..60 {
            wheel(&mut a, r.cx(), r.cy(), 120.0);
        }
        assert_eq!(rects(&a, r).0[0].x, r.x);
    }

    #[test]
    fn a_closed_tab_comes_back_to_its_place_with_its_history() {
        CLOSED.with(|c| c.borrow_mut().clear());
        let mut a = app(3);
        a.switch_tab(1);
        a.go(Loc::Computer);
        a.close_tab(1);
        assert_eq!(names(&a), ["0", "2"]);
        reopen(&mut a);
        assert_eq!((names(&a), a.cur), (vec!["0".into(), "Tento počítač".into(), "2".into()], 1));
        a.back();
        assert_eq!(a.tab().loc.title(), "1");
        reopen(&mut a);
        assert_eq!(a.tabs.len(), 3);
        // Others and right-hand ones come back too, the last closed first.
        close_but(&mut a, 0, |k| k == 2);
        assert_eq!((names(&a), a.cur), (vec!["2".into()], 0));
        reopen(&mut a);
        reopen(&mut a);
        assert_eq!(names(&a), ["0", "1", "2"]);
        for _ in 0..CAP + 5 {
            duplicate(&mut a, 0);
            a.close_tab(1);
        }
        assert_eq!(CLOSED.with(|c| c.borrow().len()), CAP);
        a.switch_tab(2);
        close_but(&mut a, 1, |k| k <= 1);
        assert_eq!((names(&a), a.cur), (vec!["0".into(), "1".into()], 1));
    }

    #[test]
    fn dragging_reorders_and_esc_puts_it_back() {
        let mut a = app(4);
        let r = a.lay.tabs.unwrap();
        let mid = |a: &App, k: usize| rects(a, r).0[k].cx();
        let (from, to) = (mid(&a, 0), mid(&a, 2));
        a.mouse_down(from, r.cy(), false, false);
        a.mouse_move(from + 3.0, r.cy());
        assert_eq!(names(&a), ["0", "1", "2", "3"]);
        a.mouse_move(to, r.cy());
        assert_eq!((names(&a), a.cur), (vec!["1".into(), "2".into(), "0".into(), "3".into()], 2));
        // Drawn last, under the pointer.
        assert_eq!(shown(&a, &rects(&a, r).0).last().unwrap().0, 2);
        assert!(a.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE, false, false, false));
        assert_eq!((names(&a), a.cur), (vec!["0".into(), "1".into(), "2".into(), "3".into()], 0));
        a.mouse_up(to, r.cy(), false, false);
        assert_eq!(a.cur, 0);
        // A plain click only switches.
        a.mouse_down(to, r.cy(), false, false);
        a.mouse_up(to, r.cy(), false, false);
        assert_eq!((names(&a), a.cur), (vec!["0".into(), "1".into(), "2".into(), "3".into()], 2));
    }

    #[test]
    fn history_jumps_keep_both_sides() {
        let mut a = app(1);
        for k in 1..5 {
            a.go(Loc::Folder(format!(r"X:\{k}").into()));
        }
        assert_eq!(places(&a, true).iter().map(Loc::title).collect::<Vec<_>>(), ["3", "2", "1", "0"]);
        a.travel(true, 3);
        assert_eq!(a.tab().loc.title(), "1");
        assert_eq!(places(&a, false).iter().map(Loc::title).collect::<Vec<_>>(), ["2", "3", "4"]);
        a.travel(false, 2);
        assert_eq!(a.tab().loc.title(), "3");
        assert_eq!(places(&a, true).len(), 3);
        a.travel(false, 9);
        assert_eq!(a.tab().loc.title(), "4");
        // The middle button opens a place behind the shown one.
        step_behind(&mut a, true);
        assert_eq!((names(&a), a.cur), (vec!["4".into(), "3".into()], 0));
    }
}
