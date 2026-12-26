//! The keyboard outside the list: Tab goes round the window's parts (list, path bar, progress of
//! file operations and its open panel, the shelf's bar, sidebar, toolbar, search, tabs, the place's bar, column headers,
//! the divider and what the preview pane shows of a file), F6 only between the four big ones
//! (list, address, sidebar, search). Arrows move inside a part, Enter or Space does what a click
//! would. The part in focus is `Focus::Bar`, a click target. With two panes both lists are on the
//! way: for Tab the one in use first, for F6 the left one.
use crate::app::{App, Focus, Hit};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::panes;
use crate::sidebar::Row;
use crate::theme::Theme;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// The parts after the list, each with what arrows step through. Buttons that do nothing now and
/// parts not on screen are left out.
fn parts(app: &App) -> Vec<Vec<Hit>> {
    let l = &app.lay;
    let hist = &app.tab().hist;
    let mut v = vec![std::iter::once(Hit::PathMore).filter(|h| rect(app, *h).is_some()).chain((0..).map(Hit::Crumb).take_while(|h| rect(app, *h).is_some())).collect::<Vec<_>>()];
    v.push(crate::sieve::pill(app).map(|_| Hit::SieveOff).into_iter().collect());
    v.push(crate::progress::view::strip_rect(app).map(|_| Hit::Progress).into_iter().collect());
    v.push(crate::progress::view::controls(app));
    v.push(crate::shelfbar::stops(app));
    if app.sidebar_on {
        v.push((0..app.side_rows.len()).filter(|&k| matches!(app.side_rows[k], Row::Item { .. } | Row::Tag(_)) && !crate::tree::folded(&app.side_rows[k])).map(Hit::SideRow).collect());
    }
    let mut bar = vec![Hit::SidebarBtn];
    bar.extend(hist.can_back().then_some(Hit::Back));
    bar.extend(hist.can_forward().then_some(Hit::Fwd));
    bar.extend((l.up.w > 0.0 && app.can_up()).then_some(Hit::Up));
    // A narrow window folds the views into one button, and an open search covers the rest.
    bar.extend((0..4).map(Hit::View).chain([Hit::ViewMenu, Hit::More]).filter(|h| rect(app, *h).is_some()));
    v.push(bar);
    v.push(vec![Hit::Search]);
    v.push(if l.tabs.is_some() { panes::starts(&app.tabs).map(Hit::Tab).collect() } else { Vec::new() });
    v.push(if l.scope.is_some() { (0..app.scope_rects.borrow().len()).map(Hit::Scope).collect() } else { Vec::new() });
    v.push(if l.header.is_some() { crate::boxes::head(app).map(|_| Hit::CheckAll).into_iter().chain(crate::columns::shown(app).into_iter().map(|c| Hit::Header(c.0))).collect() } else { Vec::new() });
    v.push(crate::sieve::stops(app));
    v.push(if l.pick.is_some() { crate::pick::buttons(app).into_iter().filter(|&k| crate::pick::button_enabled(app, k)).map(Hit::Pick).collect() } else { Vec::new() });
    v.push(l.divider.map(|_| Hit::PaneResize).into_iter().collect());
    // Last, so that Shift+Tab from the list comes to them at once. Each is a stop of its own.
    if l.preview.is_some() {
        v.extend(app.pane.parts().into_iter().map(|p| vec![Hit::Preview(p.0)]));
    }
    v.retain(|p| !p.is_empty());
    v
}

/// Where a target is; None when it is gone.
pub fn rect(app: &App, h: Hit) -> Option<Rect> {
    let l = &app.lay;
    match h {
        Hit::Crumb(k) => crate::paint::crumb_rect(app, k),
        Hit::PathMore => crate::paint::path_more(app),
        Hit::SideRow(k) if app.sidebar_on && k < app.side_rows.len() => Some(crate::paint::side_row_rect(app, k)),
        Hit::SidebarBtn => Some(l.sidebar_btn),
        Hit::Back => Some(l.back),
        Hit::Fwd => Some(l.fwd),
        Hit::Up => Some(l.up).filter(|r| r.w > 0.0),
        Hit::View(k) => l.views.get(k).copied().filter(|r| r.w > 0.0),
        Hit::ViewMenu => Some(l.view_btn).filter(|r| r.w > 0.0),
        Hit::More => Some(l.more).filter(|r| r.w > 0.0),
        Hit::Search => Some(l.search),
        Hit::Tab(k) => crate::paint::tab_rect(app, k),
        Hit::Scope(k) => app.scope_rects.borrow().get(k).copied(),
        Hit::Header(c) => crate::columns::header_rect(app, c),
        Hit::Sieve(k) => crate::sieve::rect(app, k),
        Hit::SieveOff => crate::sieve::pill(app),
        Hit::CheckAll => crate::boxes::head(app).map(|r| r.inset(-4.0, -4.0)),
        Hit::Pick(k) => crate::pick::button_rect(app, k),
        Hit::Progress => crate::progress::view::strip_rect(app),
        Hit::ProgressBtn(id, what) => crate::progress::view::button_rect(app, id, what),
        Hit::Shelf(p) => crate::shelfbar::rect(app, p),
        Hit::PaneResize => l.divider,
        Hit::Preview(p) if l.preview.is_some() => app.pane.rect(p),
        _ => None,
    }
}

/// Tab from where the focus is; `back` with Shift.
pub fn next(app: &mut App, back: bool) {
    // From the open filter it goes on from its header.
    crate::sieve::close(app);
    let mut lists: Vec<usize> = panes::shown(app).collect();
    // The way goes on past the list Tab came to from the other one, not back to that.
    if app.side.second {
        lists.reverse();
    }
    let second = lists.get(1).copied();
    go_round(app, back, lists, parts(app));
    app.side.second = second == Some(app.cur);
}

/// F6: the address opens for typing at once, the other parts as with Tab. In a window too narrow
/// for two panes this is the way to the hidden one.
pub fn next_area(app: &mut App, back: bool) {
    let mut v = parts(app);
    v.retain(|p| matches!(p[0], Hit::SideRow(_) | Hit::Search));
    v.insert(0, vec![Hit::PathBar]);
    go_round(app, back, panes::card(&app.tabs, app.cur).collect(), v);
}

/// The lists come first, then the parts.
fn go_round(app: &mut App, back: bool, lists: Vec<usize>, parts: Vec<Vec<Hit>>) {
    let n = lists.len() + parts.len();
    let path = |h: &Hit| matches!(h, Hit::PathBar | Hit::PathMore | Hit::Crumb(_));
    let part = match app.focus {
        _ if crate::win::path_editing(app) => parts.iter().position(|p| path(&p[0])),
        Focus::Content => None,
        Focus::Search => parts.iter().position(|p| p[0] == Hit::Search),
        Focus::Bar(h) => parts.iter().position(|p| p.contains(&h) || path(&p[0]) && path(&h)),
    };
    let now = part.map_or_else(|| lists.iter().position(|&k| k == app.cur).unwrap_or(0), |k| lists.len() + k);
    let to = if back { (now + n - 1) % n } else { (now + 1) % n };
    if let Some(&k) = lists.get(to) {
        if k != app.cur {
            panes::activate(app);
        }
        return content(app);
    }
    let p = &parts[to - lists.len()];
    let tab = app.tab();
    // Start at what is shown: the open place, the last folder of the path, the current tab.
    let h = match p[0] {
        Hit::Search => return crate::win::focus_search(app),
        Hit::PathBar => return crate::win::go_to_folder(app),
        Hit::PathMore | Hit::Crumb(_) => p[p.len() - 1],
        Hit::Tab(_) => Hit::Tab(crate::panes::start(&app.tabs, app.cur)),
        Hit::SideRow(_) => p
            .iter()
            .copied()
            .find(|h| {
                matches!(h, Hit::SideRow(k) if match &app.side_rows[*k] {
                    Row::Item { loc, .. } => tab.loc.shows(loc),
                    Row::Tag(i) => tab.loc == crate::app::Loc::Tag(*i),
                    _ => false,
                })
            })
            .unwrap_or(p[0]),
        h => h,
    };
    set(app, h);
}

/// Tab and the arrows can come to it.
pub fn reaches(app: &App, h: Hit) -> bool {
    parts(app).iter().any(|p| p.contains(&h))
}

/// A sidebar row comes into view, with a little air.
pub fn reveal_side(app: &mut App, k: usize) {
    let (r, s) = (crate::paint::side_row_rect(app, k), app.lay.sidebar);
    let over = (r.b() + 8.0 - s.b()).max(0.0) - (s.y + 8.0 - r.y).max(0.0);
    app.side_scroll = (app.side_scroll + over).clamp(0.0, (crate::paint::sidebar_height(app) - s.h).max(0.0));
}

/// The keyboard goes to `h`.
pub fn to(app: &mut App, h: Hit) {
    if h == Hit::Search {
        return crate::win::focus_search(app);
    }
    unsafe {
        let _ = SetFocus(Some(app.hwnd));
    }
    set(app, h);
}

fn set(app: &mut App, h: Hit) {
    crate::win::end_field_focus(app);
    app.focus = Focus::Bar(h);
    app.kb = true;
    if let Hit::SideRow(k) = h {
        reveal_side(app, k);
    }
    if let Hit::Tab(k) = h {
        crate::tabs::reveal(app, k);
    }
    if let Hit::Sieve(k) = h {
        crate::sieve::reveal(app, k);
    }
    if let Hit::Header(c) = h {
        crate::columns::reveal(app, c);
    }
    app.invalidate();
}

fn content(app: &mut App) {
    crate::win::end_field_focus(app);
    app.focus = Focus::Content;
    if app.tab().sel.focus.is_none() && !app.tab().entries.is_empty() {
        app.tab_mut().sel.focus = app.geo().open_item(0, true);
    }
    app.kb = true;
    app.invalidate();
}

/// What acts on the list's selection must not do so from another part. (`with` Ctrl or Shift, Insert
/// stands for Ctrl+C and Ctrl+V, which work everywhere.)
fn for_the_list(vk: VIRTUAL_KEY, with: bool) -> bool {
    vk == VK_INSERT && !with || matches!(vk, VK_DELETE | VK_F2 | VK_PRIOR | VK_NEXT | VK_RETURN | VK_SPACE | VK_DOWN)
}

/// A key while no sheet is open. True: taken here.
pub fn key(app: &mut App, vk: VIRTUAL_KEY, ctrl: bool, shift: bool, alt: bool) -> bool {
    if matches!(vk, VK_TAB | VK_F6) && !ctrl && !alt {
        if vk == VK_TAB { next(app, shift) } else { next_area(app, shift) }
        return true;
    }
    let Focus::Bar(h) = app.focus else { return false };
    let steps = !ctrl && !alt && matches!(vk, VK_UP | VK_LEFT | VK_RIGHT | VK_HOME | VK_END);
    let Some(r) = rect(app, h) else {
        // What the key was for has gone (an operation ended, the pane shows another file); the
        // list does not get it. A file that is only read again gives its parts back.
        if vk == VK_ESCAPE || !matches!(h, Hit::Preview(_)) || !app.pane.returns() {
            content(app);
        }
        return steps || vk == VK_ESCAPE || for_the_list(vk, ctrl || shift);
    };
    if !ctrl && !alt && crate::tree::keys(app, h, vk) {
        return true;
    }
    if let Hit::Preview(p) = h
        && !alt
        && (!ctrl && !shift && app.pane.key_on(p, vk) || p == crate::preview::Part::Doc && app.pane.key(vk, ctrl, shift))
    {
        app.invalidate();
        return true;
    }
    if h == Hit::PaneResize && !ctrl && !alt {
        match vk {
            VK_LEFT => panes::move_share(app, Some(-0.05)),
            VK_RIGHT => panes::move_share(app, Some(0.05)),
            VK_HOME => panes::move_share(app, None),
            _ => {}
        }
    }
    if let Hit::Header(c) = h
        && vk == VK_DOWN
        && !ctrl
        && crate::sieve::offered(app.tab(), c)
    {
        crate::sieve::open(app, c);
        return true;
    }
    let step = match vk {
        VK_UP | VK_LEFT => -1isize,
        VK_DOWN | VK_RIGHT => 1,
        VK_HOME => isize::MIN,
        VK_END => isize::MAX,
        _ => 0,
    };
    if !ctrl && !alt && step != 0 {
        if let Some(p) = parts(app).into_iter().find(|p| p.contains(&h)) {
            let at = p.iter().position(|x| *x == h).unwrap_or(0) as isize;
            let to = p[at.saturating_add(step).clamp(0, p.len() as isize - 1) as usize];
            set(app, to);
        }
        return true;
    }
    match vk {
        VK_RETURN | VK_SPACE if !ctrl && !alt => {
            app.activate(h);
            // Going somewhere gives the focus to the list; here it stays with the part that sent it.
            if app.focus == Focus::Content && rect(app, h).is_some() && !app.sheet_open() {
                app.focus = Focus::Bar(h);
            }
            app.kb = true;
            true
        }
        VK_APPS | VK_F10 if vk == VK_APPS || shift => {
            let (x, y) = (r.x + r.w.min(40.0) / 2.0, r.cy());
            let mut p = POINT { x: (x * app.scale) as i32, y: ((r.b() - 4.0) * app.scale) as i32 };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(app.hwnd, &mut p);
            }
            app.right_click(x, y, p);
            true
        }
        VK_ESCAPE => {
            content(app);
            true
        }
        vk if for_the_list(vk, ctrl || shift) => true,
        // Shortcuts work everywhere; letters look for a name in the list again.
        _ => {
            if (VK_0.0..=VK_Z.0).contains(&vk.0) && !ctrl && !alt {
                app.focus = Focus::Content;
            }
            false
        }
    }
}

/// The ring around the part in focus.
pub fn draw(app: &App, c: &mut Canvas, t: &Theme) {
    let Focus::Bar(h) = app.focus else { return };
    if !app.kb || !app.active {
        return;
    }
    if let Hit::Preview(p) = h {
        return app.pane.ring(c, t, p);
    }
    let Some(r) = rect(app, h) else { return };
    let side = matches!(h, Hit::SideRow(_));
    if side {
        c.push_clip(app.lay.sidebar);
    }
    let r = match h {
        Hit::PathMore | Hit::Crumb(_) | Hit::Tab(_) | Hit::Header(_) => r.inset(1.0, 2.0),
        _ => r.inset(1.0, 1.0),
    };
    let (r, rad) = match h {
        Hit::Tab(k) if t.glass.is_some() => (crate::paint::tab_capsule(rect(app, h).unwrap_or(r), k), 12.5),
        Hit::PathMore | Hit::Crumb(_) | Hit::Header(_) | Hit::SideRow(_) | Hit::Sieve(_) => (r, 6.0),
        _ => (r, t.round(6.0, r.h)),
    };
    c.round_stroke(r, rad, t.focus, if matches!(h, Hit::Shelf(_)) && t.mode == crate::theme::Mode::HighContrast { 2.0 } else { 1.5 });
    if side {
        c.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Loc;

    fn app() -> App {
        let mut app = App::new(Loc::Computer);
        app.offscreen = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.tab_mut().view = crate::app::View::List;
        app.reload(None);
        app.relayout();
        app
    }

    #[test]
    fn tab_goes_round_the_window_and_back() {
        let mut app = app();
        let mut seen = Vec::new();
        for _ in 0..20 {
            // The search field needs a window; the round goes on after it.
            next(&mut app, false);
            match app.focus {
                Focus::Content => break,
                Focus::Search => seen.push(Hit::Search),
                Focus::Bar(h) => seen.push(h),
            }
        }
        assert_eq!(app.focus, Focus::Content);
        assert!(seen.iter().any(|h| matches!(h, Hit::SideRow(k) if matches!(&app.side_rows[*k], Row::Item { loc: Loc::Computer, .. }))), "{seen:?}");
        assert!(seen.contains(&Hit::SidebarBtn) && seen.iter().any(|h| matches!(h, Hit::Header(_))), "{seen:?}");
        next(&mut app, true);
        assert!(matches!(app.focus, Focus::Bar(Hit::Header(_))));
    }

    #[test]
    fn the_preview_pane_comes_last_in_the_round() {
        let mut app = app();
        app.preview_on = true;
        app.relayout();
        let p = app.lay.preview.unwrap();
        // The button that plays a video, which is there without reading a file.
        app.pane.content = crate::preview::Content::Media;
        app.pane.play = Some(p.center(44.0, 44.0));
        let play = Hit::Preview(crate::preview::Part::Play);
        next(&mut app, true);
        assert_eq!((app.focus, app.hit(p.cx(), p.cy())), (Focus::Bar(play), play));
        // Its arrows do nothing, and the list's keys do not act from here.
        for vk in [VK_DOWN, VK_DELETE, VK_F2, VK_PRIOR] {
            assert!(key(&mut app, vk, false, false, false) && app.focus == Focus::Bar(play), "{vk:?}");
        }
        assert!(!key(&mut app, VK_ADD, true, false, false), "Ctrl+plus is the list's");
        assert!(key(&mut app, VK_INSERT, false, false, false));
        assert!(!key(&mut app, VK_INSERT, true, false, false) && !key(&mut app, VK_INSERT, false, true, false), "as Ctrl+C and Ctrl+V");
        app.mouse_down(p.cx(), p.cy(), false, false);
        app.mouse_up(p.cx(), p.cy(), false, false);
        assert_eq!(app.focus, Focus::Bar(play), "a click never moves the keyboard");
        assert!(key(&mut app, VK_ESCAPE, false, false, false) && app.focus == Focus::Content);
        app.preview_on = false;
        app.relayout();
        next(&mut app, true);
        assert!(matches!(app.focus, Focus::Bar(Hit::Header(_))));
    }

    /// The part in focus may go with what the pane shows: the key meant for it does nothing in the list.
    #[test]
    fn a_key_for_a_part_that_has_gone_does_not_reach_the_list() {
        let mut app = app();
        app.preview_on = true;
        app.relayout();
        let play = Focus::Bar(Hit::Preview(crate::preview::Part::Play));
        for vk in [VK_DELETE, VK_F2, VK_RETURN, VK_SPACE, VK_DOWN, VK_PRIOR] {
            // The file is read again: the part is back in a moment.
            (app.pane.content, app.focus) = (crate::preview::Content::Loading, play);
            assert!(key(&mut app, vk, false, false, false) && app.focus == play, "{vk:?}");
            app.pane.content = crate::preview::Content::Icon;
            assert!(key(&mut app, vk, false, false, false) && app.focus == Focus::Content, "{vk:?}");
            assert!(!key(&mut app, vk, false, false, false), "{vk:?}: the next one is the list's");
        }
        (app.pane.content, app.focus) = (crate::preview::Content::Loading, play);
        assert!(!key(&mut app, VK_INSERT, true, false, false) && app.focus == play);
        assert!(!key(&mut app, VK_F5, false, false, false) && app.focus == play, "shortcuts work everywhere");
        assert!(key(&mut app, VK_ESCAPE, false, false, false) && app.focus == Focus::Content);
    }

    #[test]
    fn f6_goes_between_the_big_parts() {
        let mut app = app();
        // Without a window the two fields do not open; what F6 comes to is the sidebar and back.
        app.focus = Focus::Bar(Hit::Crumb(0));
        assert!(key(&mut app, VK_F6, false, false, false));
        assert!(matches!(app.focus, Focus::Bar(Hit::SideRow(_))), "{:?}", app.focus);
        key(&mut app, VK_F6, false, false, false);
        assert_eq!(app.focus, Focus::Search);
        key(&mut app, VK_F6, false, false, false);
        assert_eq!(app.focus, Focus::Content);
        key(&mut app, VK_F6, false, true, false);
        assert_eq!(app.focus, Focus::Search);
        // Nothing of the list is opened, renamed or deleted from elsewhere.
        app.focus = Focus::Bar(Hit::SideRow(0));
        for (vk, ctrl, shift, alt) in [(VK_RETURN, true, false, false), (VK_RETURN, true, true, false), (VK_RETURN, false, false, true), (VK_F2, false, false, false)] {
            assert!(key(&mut app, vk, ctrl, shift, alt), "{vk:?}");
        }
        app.toggle_sidebar();
        app.focus = Focus::Search;
        key(&mut app, VK_F6, false, true, false);
        assert_eq!(app.focus, Focus::Content, "past the address, which needs a window");
    }

    #[test]
    fn arrows_and_enter_in_the_sidebar() {
        let mut app = app();
        app.focus = Focus::Bar(Hit::SideRow(0));
        assert!(key(&mut app, VK_END, false, false, false));
        let Focus::Bar(Hit::SideRow(k)) = app.focus else { panic!() };
        assert!(matches!(app.side_rows[k], Row::Item { .. } | Row::Tag(_)));
        assert!(key(&mut app, VK_DELETE, false, false, false), "the list's selection stays");
        let home = app.side_rows.iter().position(|r| matches!(r, Row::Item { ico: crate::phosphor::Ico::House, .. })).unwrap();
        app.focus = Focus::Bar(Hit::SideRow(home));
        assert!(key(&mut app, VK_RETURN, false, false, false));
        assert!(matches!(app.tab().loc, Loc::Folder(_)));
        assert_eq!(app.focus, Focus::Bar(Hit::SideRow(home)));
        assert!(key(&mut app, VK_ESCAPE, false, false, false));
        assert_eq!(app.focus, Focus::Content);
    }
}
