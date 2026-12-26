//! Check boxes at the items (Nastavení › Soubory, off by default), Explorer's "Item check boxes":
//! one shows on the item under the pointer or with the keyboard and on every selected one. A click
//! in it adds or takes that item and leaves the others; the one in the list's header takes all.
use crate::app::{App, Focus, Hit, Loc, View};
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::paint::Picked;
use crate::theme::Theme;

const SIDE: f32 = 16.0;
/// What rows of text keep free for it before their icon.
const ROOM: f32 = 22.0;

/// Duplicates have boxes of their own, and where one file is asked for there is nothing to add.
pub fn on(app: &App) -> bool {
    app.prefs.boxes && !matches!(app.tab().loc, Loc::Duplicates(_)) && app.pick.as_ref().is_none_or(|p| p.req.multi)
}

/// How far a row's icon and name move to the right for the box.
pub fn indent(app: &App) -> f32 {
    if on(app) { ROOM } else { 0.0 }
}

/// The box of item `i`, shown or not.
pub fn rect(app: &App, i: usize) -> Option<Rect> {
    if !on(app) || i >= app.tab().entries.len() {
        return None;
    }
    let r = app.item_rect(i);
    let row = |x: f32| Rect::new(x, r.cy() - SIDE / 2.0, SIDE, SIDE);
    Some(match app.tab().view {
        View::List => row(r.x + crate::layout::INSET + 6.0),
        View::Columns | View::Names => row(r.x + crate::layout::INSET / 2.0 + 6.0),
        // Beside the picture, clear of the frame around a selected one.
        View::Icons => {
            let icon = crate::paint::tile_parts(app, i).0;
            Rect::new(icon.x - 6.0 - SIDE, icon.y - 6.0, SIDE, SIDE)
        }
        View::Tiles => Rect::new(r.x + 8.0, r.y + 7.0, SIDE, SIDE),
        View::Gallery => Rect::new(r.x + 4.0, r.y + 4.0, SIDE, SIDE),
    })
}

/// Whether (x, y) is on it; a little beside counts, too.
pub fn at(app: &App, i: usize, x: f32, y: f32) -> bool {
    rect(app, i).is_some_and(|r| r.inset(-3.0, -3.0).contains(x, y))
}

/// A press at (x, y) on item `i`: true when it was for the box.
pub fn press(app: &mut App, i: usize, x: f32, y: f32) -> bool {
    let on = at(app, i, x, y);
    if on {
        toggle(app, i);
    }
    on
}

pub fn toggle(app: &mut App, i: usize) {
    app.focus = Focus::Content;
    app.tab_mut().sel.toggle(i);
    crate::pick::clamp(app);
    crate::views::sync_columns(app);
    app.invalidate();
}

/// The box in the list's header.
pub fn head(app: &App) -> Option<Rect> {
    let h = app.lay.header.filter(|_| on(app))?;
    let x = crate::columns::rects(app).first()?.1;
    Some(Rect::new(x + 6.0, h.cy() - SIDE / 2.0, SIDE, SIDE))
}

/// Every item on show is selected.
pub fn all(app: &App) -> bool {
    let folded: usize = app.shown_groups().iter().filter(|g| g.closed).map(|g| g.len).sum();
    let n = app.tab().entries.len() - folded;
    n > 0 && app.tab().sel.count() == n
}

pub fn toggle_all(app: &mut App) {
    if all(app) {
        return app.select_none();
    }
    app.tab_mut().sel.select_all();
    app.deselect_folded();
    app.invalidate();
}

fn paint(c: &mut Canvas, t: &Theme, r: Rect, ticked: bool, look: Option<Picked>) {
    let (ink, ground, picked) = look.map_or((t.ink, t.card, false), |l| (l.ink, l.ground(t), l.glyph.is_some()));
    // It draws in a cell of a list, 8 px from the left.
    crate::dups::tick_box(c, t, Rect::new(r.x - 8.0, r.y, r.w, r.h), ticked, ink, ground, picked);
}

/// The box of item `i`, if it shows now. `look`: the ground it stands on, where that is the
/// selection's; without one it may stand on a picture and has a ground of its own.
pub fn draw(app: &App, c: &mut Canvas, t: &Theme, i: usize, look: Option<Picked>) {
    let Some(r) = rect(app, i) else { return };
    let ticked = app.tab().sel.is(i);
    let keyboard = app.kb && app.focus == Focus::Content && app.tab().sel.focus == Some(i);
    if !ticked && !keyboard && app.hover != Hit::Row(i) {
        return;
    }
    if look.is_none() && !matches!(app.tab().view, View::List | View::Columns | View::Names) {
        c.round(r.inset(-1.0, -1.0), 5.0, t.card);
    }
    paint(c, t, r, ticked, look);
}

pub fn draw_head(app: &App, c: &mut Canvas, t: &Theme) {
    if let Some(r) = head(app) {
        if app.hover == Hit::CheckAll {
            c.round(r.inset(-4.0, -4.0), 5.0, t.hover);
        }
        paint(c, t, r, all(app), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Focus;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    fn app(view: View) -> App {
        let mut app = App::new(Loc::Folder(r"Q:\políčka".into()));
        app.offscreen = true;
        let t = app.tab_mut();
        (t.loading, t.view) = (false, view);
        t.entries = (0..30)
            .map(|i| crate::fsys::Entry { name: format!("Soubor {i:02}.txt"), is_dir: false, size: 1, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None })
            .collect();
        t.icon_idx = vec![i32::MIN; 30];
        t.sel = crate::sel::Selection::new(30);
        app.prefs.boxes = true;
        (app.w, app.h) = (1100.0, 700.0);
        app.relayout();
        app
    }

    fn click(a: &mut App, x: f32, y: f32) {
        a.mouse_down(x, y, false, false);
        a.mouse_up(x, y, false, false);
    }

    /// Two quick clicks, as the window procedure passes them on.
    fn click_twice(a: &mut App, x: f32, y: f32) {
        a.down_on_row = matches!(a.hit(x, y), Hit::Row(_));
        click(a, x, y);
        a.second_press(x, y, false, false);
        a.mouse_up(x, y, false, false);
    }

    #[test]
    fn a_box_adds_and_takes_one_item_in_every_view() {
        for view in [View::List, View::Icons, View::Tiles, View::Names, View::Columns, View::Gallery] {
            let mut a = app(view);
            // One click opens an item, but not on its box.
            a.prefs.single_click = true;
            for i in [1, 3] {
                let r = rect(&a, i).unwrap();
                assert_eq!(a.hit(r.cx(), r.cy()), Hit::Row(i), "{view:?}");
                click(&mut a, r.cx(), r.cy());
            }
            assert_eq!(a.tab().sel.indices(), [1, 3], "{view:?}");
            let r = rect(&a, 1).unwrap();
            click_twice(&mut a, r.cx(), r.cy());
            assert_eq!((a.tab().sel.indices(), a.focus), (vec![1, 3], Focus::Content), "quick clicks take and add it, {view:?}");
            let r = rect(&a, 2).unwrap();
            click_twice(&mut a, r.cx(), r.cy());
            assert_eq!(a.tab().sel.indices(), [1, 3], "and add and take it, {view:?}");
            a.prefs.single_click = false;
            let r = a.item_rect(5);
            let x = if view == View::Icons { r.cx() } else { r.x + 60.0 };
            click(&mut a, x, r.cy());
            assert_eq!(a.tab().sel.indices(), [5], "beside the box as ever, {view:?}");
            a.prefs.boxes = false;
            assert!(rect(&a, 1).is_none() && indent(&a) == 0.0);
        }
    }

    #[test]
    fn the_header_takes_all_and_lets_all_go() {
        let mut a = app(View::List);
        let r = head(&a).unwrap();
        assert_eq!(a.hit(r.cx(), r.cy()), Hit::CheckAll);
        assert_eq!(a.hit(r.r() + 20.0, r.cy()), Hit::Header(crate::fsys::SortKey::Name));
        click(&mut a, r.cx(), r.cy());
        assert!(all(&a) && a.tab().sel.count() == 30);
        click(&mut a, r.cx(), r.cy());
        assert_eq!(a.tab().sel.count(), 0);
        click_twice(&mut a, r.cx(), r.cy());
        assert_eq!(a.tab().sel.count(), 0, "quick clicks take all and let all go");
        // What a folded group hides is not taken, and does not count.
        let g = |start, len| crate::groups::Group { label: format!("{start}"), start, len, closed: false };
        a.tab_mut().groups = vec![g(0, 10), g(10, 20)];
        a.fold(0);
        a.activate(Hit::CheckAll);
        assert!(all(&a) && a.tab().sel.count() == 20);
        assert!(crate::focus::reaches(&a, Hit::CheckAll));
        // A place with boxes of its own.
        a.tab_mut().loc = Loc::Duplicates(r"Q:\x".into());
        assert!(head(&a).is_none() && rect(&a, 0).is_none());
    }

    #[test]
    fn the_view_menu_switches_them() {
        let mut a = app(View::List);
        for on in [false, true] {
            crate::viewmenu::command(&mut a, crate::shell::C_BOXES);
            assert_eq!((a.prefs.boxes, head(&a).is_some()), (on, on));
        }
    }

    #[test]
    fn space_ticks_what_is_not_ticked() {
        let mut a = app(View::List);
        a.tab_mut().sel.select_only(2);
        a.tab_mut().sel.focus = Some(4);
        a.key(VK_SPACE, false, false, false);
        assert_eq!(a.tab().sel.indices(), [2, 4]);
        a.key(VK_SPACE, true, false, false);
        assert_eq!(a.tab().sel.indices(), [2]);
    }
}
