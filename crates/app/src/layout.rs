//! Window layout in DIPs (docs/DESIGN.md metrics) and hit-testing targets.
use crate::geom::Rect;

pub const TOOLBAR_H: f32 = 52.0;
pub const CAPTION_W: f32 = 46.0;
pub const CAPTION_H: f32 = 32.0;
pub const SIDEBAR_MIN: f32 = 160.0;
pub const SIDEBAR_MAX: f32 = 320.0;
pub const SIDE_ROW: f32 = 32.0;
pub const HEADER_H: f32 = 28.0;
/// Row heights of the list and columns: compact, usual, roomy (Nastavení, Vzhled).
pub const ROWS: [f32; 3] = [22.0, 26.0, 34.0];
pub const STATUS_H: f32 = 28.0;
pub const TABS_H: f32 = 32.0;
pub const SCOPE_H: f32 = 36.0;
/// The shelf's bar under everything else in the card.
pub const SHELF_H: f32 = 36.0;
/// The picker's bottom bar (file types, Zrušit, the OK button): the toolbar's height.
pub const PICK_H: f32 = 52.0;
pub const CARD_RADIUS: f32 = 8.0;
pub const BTN_W: f32 = 32.0;
pub const BTN_H: f32 = 28.0;
pub const SEARCH_W: f32 = 220.0;
pub const INSET: f32 = 8.0;
pub const COL_W: f32 = 240.0;
/// Group headers (Group by) in the list and icon views.
pub const GROUP_LIST_H: f32 = 32.0;
pub const GROUP_ICONS_H: f32 = 40.0;

thread_local! {
    static ROW: std::cell::Cell<f32> = const { std::cell::Cell::new(ROWS[1]) };
}

/// The same in all windows, as every setting is.
pub fn row_h() -> f32 {
    ROW.with(|r| r.get())
}

pub fn set_rows(k: u8) {
    ROW.with(|r| r.set(ROWS[k.min(2) as usize]));
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub size: (f32, f32),
    pub toolbar: Rect,
    pub caption: [Rect; 3],
    pub sidebar_btn: Rect,
    pub back: Rect,
    pub fwd: Rect,
    /// The Up arrow; empty while it is switched off or the window has no room for it.
    pub up: Rect,
    pub title: Rect,
    /// The four view buttons; empty while they are folded into `view_btn`.
    pub views: [Rect; 4],
    /// A narrow window's one button for the views (empty otherwise): it opens the view menu.
    pub view_btn: Rect,
    pub more: Rect,
    pub search: Rect,
    /// The search field is folded to its magnifier.
    pub search_icon: bool,
    pub sidebar: Rect,
    pub side_resize: Rect,
    /// The glass look's sidebar panel; it reaches up behind the sidebar button.
    pub side_pane: Rect,
    pub card: Rect,
    pub tabs: Option<Rect>,
    /// Search scope bar (Finder): "Tento počítač" or the folder the search started in.
    pub scope: Option<Rect>,
    pub header: Option<Rect>,
    pub body: Rect,
    pub status: Rect,
    pub preview: Option<Rect>,
    /// This pane, from the tab strip down over its bottom bar; the preview is beside it.
    pub pane: Rect,
    /// The handle between two panes, over the line in its middle.
    pub divider: Option<Rect>,
    /// The picker's bottom bar, under the sidebar and the card.
    pub pick: Option<Rect>,
    /// The shelf's bar, over the whole width of the card.
    pub shelf: Option<Rect>,
}

pub struct LayoutIn {
    pub w: f32,
    pub h: f32,
    pub sidebar: Option<f32>,
    /// The search field is in use: a folded one opens over the title and the buttons beside it.
    pub search_open: bool,
    /// Width of the caption buttons at the top right.
    pub caption_w: f32,
    /// Off-screen strip at the top of a maximized window.
    pub top: f32,
    pub tabs: bool,
    pub scope: bool,
    pub header: bool,
    pub preview: Option<f32>,
    pub pick: bool,
    /// The shelf holds something.
    pub shelf: bool,
    /// The user wants the Up arrow.
    pub up: bool,
    /// The glass look: the sidebar and the content float as panels, [`GAP`] from every edge.
    pub glass: bool,
}

/// Below this width the sidebar hides by itself, and the content always keeps [`CONTENT_MIN`].
pub const SIDE_FITS: f32 = 600.0;
pub const CONTENT_MIN: f32 = 392.0;
/// The smallest window (DIPs): a third of a 1920 px screen at 125 % is 512, a quarter at 100 % 480.
pub const WIN_MIN: (f32, f32) = (420.0, 320.0);
/// What the title keeps before the toolbar folds further.
const TITLE_MIN: f32 = 80.0;
/// The narrowest of two panes: a window over half of a 1920 px screen at 125 % holds both beside
/// the sidebar, in both looks.
pub const PANE_MIN: f32 = 260.0;
/// The divider's width for the pointer; to see, it is a hairline.
const DIVIDER_W: f32 = 7.0;

/// Space around the glass look's panels, and their corners.
pub const GAP: f32 = 8.0;
pub const PANE_RADIUS: f32 = 14.0;

pub fn compute(i: &LayoutIn) -> Layout {
    let full = Rect::new(0.0, 0.0, i.w, i.h);
    let toolbar = Rect::new(0.0, i.top, i.w, TOOLBAR_H);
    let mut caption = [Rect::default(); 3];
    let cw = i.caption_w / 3.0;
    for (k, c) in caption.iter_mut().enumerate() {
        *c = Rect::new(i.w - cw * (3 - k) as f32, i.top, cw, CAPTION_H);
    }
    let cy = i.top + (TOOLBAR_H - BTN_H) / 2.0;
    let sidebar_btn = Rect::new(if i.glass { 16.0 } else { 12.0 }, cy, BTN_W, BTN_H);
    let sw = i.sidebar.unwrap_or(0.0);
    let nav_x = if i.sidebar.is_some() {
        sw + INSET + if i.glass { 4.0 } else { 0.0 }
    } else {
        sidebar_btn.r() + 4.0
    };
    // Right group, from the caption buttons leftwards. A narrow window folds it step by step until
    // the title fits: (search width, view buttons, Back beside the sidebar button). The
    // Up arrow goes last.
    let right_end = i.w - i.caption_w - 12.0;
    let wide = if i.w < 760.0 { 150.0 } else { SEARCH_W };
    let steps = [(wide, 4, false), (150.0, 4, false), (150.0, 1, false), (BTN_W, 1, false), (BTN_W, 1, true), (BTN_W, 0, true)];
    let place = |(search_w, n, left): (f32, usize, bool), up: bool| {
        let gap = if search_w == BTN_W { 0.0 } else { 8.0 };
        let back = Rect::new(if left { sidebar_btn.r() + 4.0 } else { nav_x }, cy, BTN_W, BTN_H);
        let search = Rect::new(right_end - search_w, cy, search_w, BTN_H);
        let more = Rect::new(search.x - gap - BTN_W, cy, BTN_W, BTN_H);
        let vx = if n == 0 { more.x } else { more.x - gap - BTN_W * n as f32 };
        let tx = back.x + if up { 3.0 } else { 2.0 } * BTN_W + 10.0;
        // On the glass sidebar's panel there is room for the arrows; the title stays off its edge.
        let tx = if i.glass && left { tx.max(nav_x) } else { tx };
        let pad = if n == 0 { 4.0 } else { 12.0 };
        (back, search, more, vx, Rect::new(tx, cy, (vx - pad - tx).max(0.0), BTN_H))
    };
    let fits = |up: bool| steps.into_iter().find(|s| place(*s, up).4.w >= TITLE_MIN).map(|s| (s, up));
    let (step, up) = fits(i.up).or_else(|| fits(false)).unwrap_or((steps[5], false));
    let (back, mut search, mut more, vx, mut title) = place(step, up);
    let fwd = back.offset(BTN_W, 0.0);
    let up = if up { fwd.offset(BTN_W, 0.0) } else { Rect::default() };
    // The sidebar opened in the smallest glass window leaves the title no room beside its panel.
    if i.glass && i.sidebar.is_some() && title.w < TITLE_MIN {
        title = Rect::new(fwd.r() + 10.0, cy, 0.0, BTN_H);
    }
    let mut views = [Rect::default(); 4];
    let mut view_btn = Rect::default();
    if step.1 == 4 {
        for (k, v) in views.iter_mut().enumerate() {
            *v = Rect::new(vx + BTN_W * k as f32, cy, BTN_W, BTN_H);
        }
    } else if step.1 == 1 {
        view_btn = Rect::new(vx, cy, BTN_W, BTN_H);
    }
    let search_icon = step.0 == BTN_W && !i.search_open;
    if step.0 == BTN_W && i.search_open {
        search = Rect::new(title.x, cy, right_end - title.x, BTN_H);
        (more, view_btn, title) = Default::default();
    }

    let mut below = full.cut_top(i.top + TOOLBAR_H);
    let pick = i.pick.then(|| {
        let b = below.bottom(PICK_H);
        below = below.cut_bottom(PICK_H);
        b
    });
    let gap = if i.glass { GAP } else { 0.0 };
    if i.glass && !i.pick {
        below = below.cut_bottom(gap);
    }
    let sidebar = Rect::new(gap, below.y, (sw - gap).max(0.0), below.h);
    let side_pane = Rect::new(gap, i.top + gap, (sw - gap).max(0.0), (below.b() - i.top - gap).max(0.0));
    let side_resize = Rect::new(sw - 3.0 + gap / 2.0, below.y, 6.0, below.h);
    let card = below.cut_left(sw + gap).cut_right(gap);
    let mut inner = card;
    let shelf = i.shelf.then(|| {
        let b = inner.bottom(SHELF_H);
        inner = inner.cut_bottom(SHELF_H);
        b
    });
    let tabs = if i.tabs {
        let t = inner.top(TABS_H);
        inner = inner.cut_top(TABS_H);
        Some(t)
    } else {
        None
    };
    let status = inner.bottom(STATUS_H);
    inner = inner.cut_bottom(STATUS_H);
    let preview = i.preview.map(|pw| {
        let p = inner.right(pw);
        inner = inner.cut_right(pw);
        p
    });
    let pane = Rect::new(inner.x, inner.y, inner.w, inner.h + STATUS_H);
    let (scope, header, body) = stack(inner, i.scope, i.header);
    Layout {
        size: (i.w, i.h),
        toolbar,
        caption,
        sidebar_btn,
        back,
        fwd,
        up,
        title,
        views,
        view_btn,
        more,
        search,
        search_icon,
        sidebar,
        side_resize,
        side_pane,
        card,
        tabs,
        scope,
        header,
        body,
        status,
        preview,
        pane,
        divider: None,
        pick,
        shelf,
    }
}

/// The bar above the list, the headers and what is left for the list.
fn stack(mut inner: Rect, scope: bool, header: bool) -> (Option<Rect>, Option<Rect>, Rect) {
    let mut cut = |on: bool, h: f32| {
        on.then(|| {
            let r = inner.top(h);
            inner = inner.cut_top(h);
            r
        })
    };
    let (scope, header) = (cut(scope, SCOPE_H), cut(header, HEADER_H));
    (scope, header, inner)
}

/// Both halves of a divided card. `i` says which bars the left one has, `right` the other's (above
/// the list, headers); `share` is the left one's part of the width. The preview goes before a pane
/// does. None: the window has no room for two.
pub fn compute_two(i: &LayoutIn, right: (bool, bool), share: f32) -> Option<[Layout; 2]> {
    let room = |preview| Some(compute(&LayoutIn { scope: false, header: false, preview, ..*i })).filter(|l| l.body.w >= 2.0 * PANE_MIN + 1.0);
    let l = room(i.preview).or_else(|| room(None))?;
    let (area, w) = (l.body, l.body.w - 1.0);
    let x = area.x + (w * share).round().clamp(PANE_MIN, w - PANE_MIN);
    let half = |x0: f32, x1: f32, end: f32, bars: (bool, bool)| {
        let (scope, header, body) = stack(Rect::new(x0, area.y, x1 - x0, area.h), bars.0, bars.1);
        Layout {
            pane: Rect::new(x0, area.y, x1 - x0, area.h + STATUS_H),
            scope,
            header,
            body,
            // The right one's goes on under the preview.
            status: Rect::new(x0, l.status.y, end - x0, STATUS_H),
            divider: Some(Rect::new(x + 0.5 - DIVIDER_W / 2.0, area.y, DIVIDER_W, area.h + STATUS_H)),
            ..l.clone()
        }
    };
    Some([half(area.x, x, x, (i.scope, i.header)), half(x + 1.0, area.r(), l.status.r(), right)])
}

/// A list column is what the list can be sorted by (columns.rs).
pub use crate::fsys::SortKey as Col;

/// Column rects for a body of width `w` starting at `x`; the name's width 0 is what the others
/// leave.
pub fn columns(x: f32, w: f32, cols: &[(Col, f32)]) -> Vec<(Col, f32, f32)> {
    let fixed: f32 = cols.iter().map(|c| c.1).sum();
    let name_w = (w - fixed - 2.0 * INSET).max(160.0);
    let mut out = Vec::new();
    let mut cx = x + INSET;
    for &(c, cw) in cols {
        let cw = if cw == 0.0 { name_w } else { cw };
        out.push((c, cx, cw));
        cx += cw;
    }
    out
}

/// Icon-grid geometry for an icon size.
pub struct Grid {
    pub cols: usize,
    pub tile_w: f32,
    pub tile_h: f32,
    pub x0: f32,
}

/// Tiles view: tiles at least 240 wide, stretched to fill the row, 64 high.
pub fn tile_grid(body: &Rect) -> Grid {
    let usable = (body.w - 2.0 * 12.0).max(1.0);
    let cols = ((usable / 240.0).floor() as usize).max(1);
    Grid { cols, tile_w: (usable / cols as f32).min(420.0), tile_h: 64.0, x0: body.x + 12.0 }
}

pub fn grid(body: &Rect, icon: f32) -> Grid {
    let tile_w = (icon + 52.0).max(96.0);
    let tile_h = icon + 52.0;
    let usable = body.w - 2.0 * 12.0;
    let cols = ((usable / tile_w).floor() as usize).max(1);
    let x0 = body.x + 12.0 + (usable - cols as f32 * tile_w) / 2.0;
    Grid {
        cols,
        tile_w,
        tile_h,
        x0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_regions_do_not_overlap() {
        let l = compute(&LayoutIn {
            w: 1200.0,
            h: 800.0,
            sidebar: Some(208.0),
            search_open: false,
            caption_w: 3.0 * CAPTION_W,
            top: 0.0,
            tabs: true,
            scope: true,
            header: true,
            preview: None,
            pick: false,
            shelf: false,
            up: false,
            glass: false,
        });
        assert_eq!(l.card.x, 208.0);
        assert_eq!(l.scope.unwrap().y, l.tabs.unwrap().b());
        assert_eq!(l.header.unwrap().y, l.scope.unwrap().b());
        assert!(l.search.r() <= l.caption[0].x);
        assert!(l.views[3].r() <= l.more.x && l.more.r() <= l.search.x);
        assert!(l.title.x >= l.fwd.r());
        assert_eq!(l.tabs.unwrap().h, TABS_H);
        assert!((l.body.b() - l.status.y).abs() < 0.01);
        assert!((l.status.b() - 800.0).abs() < 0.01);
    }

    /// The toolbar at every width the window can have: nothing overlaps, the title stays readable.
    #[test]
    fn toolbar_never_overlaps() {
        for w in (WIN_MIN.0 as i32..1700).map(|w| w as f32) {
            for side in [None, Some(160.0), Some(208.0), Some(320.0f32)] {
                for (glass, search_open, up) in (0..8).map(|k| (k & 1 != 0, k & 2 != 0, k & 4 != 0)) {
                    let sidebar = side.map(|s| s.min((w - CONTENT_MIN).max(SIDEBAR_MIN)));
                    let l = compute(&LayoutIn { w, h: 700.0, sidebar, search_open, caption_w: 3.0 * CAPTION_W, top: 0.0, tabs: false, scope: false, header: true, preview: None, pick: false, shelf: false, up, glass });
                    let mut all = vec![l.sidebar_btn, l.back, l.fwd, l.up, l.title, l.more, l.view_btn, l.search, l.caption[0]];
                    all.extend(l.views);
                    all.retain(|r| r.w > 0.0);
                    all.sort_by(|a, b| a.x.total_cmp(&b.x));
                    for p in all.windows(2) {
                        assert!(p[0].r() <= p[1].x + 0.01, "{w} {side:?} glass {glass}: {:?} over {:?}", p[0], p[1]);
                    }
                    if search_open && l.title.w == 0.0 {
                        assert!(l.search.w >= 130.0, "{w}: {}", l.search.w);
                    } else {
                        let least = if glass && side.is_some() && w < 480.0 { 0.0 } else { TITLE_MIN - if glass { 4.0 } else { 0.0 } };
                        assert!(l.title.w >= least, "{w} {side:?}: title {}", l.title.w);
                    }
                    if up && w >= if glass { 480.0 } else { 460.0 } {
                        assert!(l.up.w > 0.0, "{w} {side:?}: the Up arrow is gone");
                    }
                    // Nothing lies across the edge of the glass sidebar.
                    if glass && sidebar.is_some() && !search_open {
                        assert!(all.iter().all(|r| r.r() <= l.side_pane.r() || r.x >= l.side_pane.r()), "{w} {side:?}: over the panel's edge");
                    }
                }
            }
        }
        // The usual window keeps every control where it was.
        let l = compute(&LayoutIn { w: 1100.0, h: 700.0, sidebar: Some(208.0), search_open: false, caption_w: 138.0, top: 0.0, tabs: false, scope: false, header: true, preview: None, pick: false, shelf: false, up: false, glass: false });
        assert_eq!((l.back.x, l.title.x, l.views[0].x, l.more.x, l.search.x, l.search.w), (216.0, 290.0, 554.0, 690.0, 730.0, 220.0));
    }

    /// Two panes at every width: both keep their minimum, nothing overlaps, and the preview goes
    /// before a pane does. A window over half of a 1920 px screen at 125 % holds them in both looks.
    #[test]
    fn two_panes_share_the_card_or_do_not_open() {
        for w in (WIN_MIN.0 as i32..=2400).map(|w| w as f32) {
            for (side, glass, preview) in [None, Some(208.0), Some(320.0f32)].into_iter().flat_map(|s| (0..4).map(move |k| (s, k & 1 != 0, k & 2 != 0))) {
                let sidebar = side.map(|s| s.min((w - CONTENT_MIN).max(SIDEBAR_MIN)));
                let i = |scope, header| LayoutIn { w, h: 700.0, sidebar, search_open: false, caption_w: 138.0, top: 0.0, tabs: true, scope, header, preview: (preview && w > 900.0).then_some(280.0), pick: false, shelf: false, up: false, glass };
                let one = compute(&i(true, true));
                let at = format!("{w} {side:?} glass {glass} preview {preview}");
                let room = one.card.w >= 521.0;
                assert_eq!(room, compute_two(&i(true, true), (false, true), 0.5).is_some(), "{at}");
                if w >= 768.0 && side.unwrap_or(0.0) <= 208.0 {
                    assert!(room, "{at}");
                }
                for share in [0.0, 0.3, 0.5, 0.9, 1.0] {
                    let Some([l, r]) = compute_two(&i(true, true), (false, true), share) else { continue };
                    assert!(l.pane.w >= PANE_MIN - 0.01 && r.pane.w >= PANE_MIN - 0.01, "{at} {share}");
                    assert_eq!((l.pane.x, l.status.x), (one.card.x, one.card.x), "{at}");
                    assert!((r.pane.x - l.pane.r() - 1.0).abs() < 0.01 && (r.status.x - l.status.r() - 1.0).abs() < 0.01, "{at}");
                    let end = r.preview.map_or(one.card.r(), |p| p.x);
                    assert!((r.pane.r() - end).abs() < 0.01 && (r.status.r() - one.card.r()).abs() < 0.01, "{at}");
                    assert_eq!(r.preview.is_some(), one.preview.is_some() && one.card.w - 280.0 >= 521.0, "{at}");
                    // The line is in the middle of the handle, between the two.
                    assert!((l.divider.unwrap().cx() - l.pane.r() - 0.5).abs() < 0.01 && l.divider == r.divider, "{at}");
                    assert_eq!((l.scope.is_some(), r.scope, r.header.unwrap().y), (true, None, r.pane.y), "{at}");
                    for h in [&l, &r] {
                        assert_eq!((h.body.x, h.body.w, h.status.y), (h.pane.x, h.pane.w, one.status.y), "{at}");
                        assert!((h.body.b() - h.status.y).abs() < 0.01 && (h.pane.b() - h.status.b()).abs() < 0.01, "{at}");
                    }
                }
            }
        }
    }

    #[test]
    fn maximized_inset_moves_the_toolbar_down() {
        let l = compute(&LayoutIn {
            w: 1200.0,
            h: 800.0,
            sidebar: Some(208.0),
            search_open: false,
            caption_w: 3.0 * CAPTION_W,
            top: 6.0,
            tabs: false,
            scope: false,
            header: false,
            preview: None,
            pick: false,
            shelf: false,
            up: false,
            glass: false,
        });
        assert_eq!(l.toolbar.y, 6.0);
        assert_eq!(l.back.y, 6.0 + (TOOLBAR_H - BTN_H) / 2.0);
        assert_eq!(l.card.y, 6.0 + TOOLBAR_H);
        assert!((l.status.b() - 800.0).abs() < 0.01);
    }

    #[test]
    fn picker_bar_spans_the_bottom() {
        let l = compute(&LayoutIn {
            w: 1000.0,
            h: 700.0,
            sidebar: Some(208.0),
            search_open: false,
            caption_w: 3.0 * CAPTION_W,
            top: 0.0,
            tabs: false,
            scope: false,
            header: true,
            preview: None,
            pick: true,
            shelf: false,
            up: false,
            glass: false,
        });
        let bar = l.pick.unwrap();
        assert_eq!((bar.x, bar.w, bar.h), (0.0, 1000.0, PICK_H));
        assert!((bar.b() - 700.0).abs() < 0.01);
        assert!((l.status.b() - bar.y).abs() < 0.01 && (l.sidebar.b() - bar.y).abs() < 0.01);
    }

    #[test]
    fn name_column_takes_the_rest() {
        let cols = columns(
            0.0,
            900.0,
            &[
                (Col::Name, 0.0),
                (Col::Modified, 150.0),
                (Col::Size, 90.0),
                (Col::Kind, 150.0),
            ],
        );
        let total: f32 = cols.iter().map(|c| c.2).sum();
        assert!((total - (900.0 - 2.0 * INSET)).abs() < 0.01);
    }

    #[test]
    fn grid_fits_at_least_one_column() {
        let g = grid(&Rect::new(0.0, 0.0, 50.0, 100.0), 64.0);
        assert_eq!(g.cols, 1);
        let g = grid(&Rect::new(0.0, 0.0, 1000.0, 100.0), 64.0);
        assert!(g.cols >= 8);
    }
}
