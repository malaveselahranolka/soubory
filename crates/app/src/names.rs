//! The view „Názvy“, Explorer's List: names with small icons in columns side by side, filled from
//! the top down, scrolling sideways. Groups stand beside each other, each under its own header.
use crate::app::{App, Focus};
use crate::geom::Rect;
use crate::gfx::{Align, Canvas, Font};
use crate::groups::Group;
use crate::layout::{GROUP_LIST_H, INSET, row_h};
use crate::theme::Theme;

/// Before the first column and above the first row.
const PAD: f32 = 4.0;
/// Between two groups.
const GAP: f32 = 16.0;
/// After the last column, where the folder itself can be reached.
const END: f32 = 48.0;
/// The narrowest and the widest column; under a group's header there has to be room for its label.
const WIDTH: (f32, f32) = (112.0, 320.0);
const GROUPED: f32 = 200.0;
/// How narrow a header gets before it goes away with its last column.
const LABEL: f32 = 140.0;
/// What a column has besides the name: the icon before it and some air after it.
const BESIDE: f32 = NAME_X + 14.0;
const NAME_X: f32 = INSET / 2.0 + 28.0;
/// The keys and lengths that a measured width belongs to.
pub type Measured = std::cell::Cell<Option<((usize, usize, bool), f32)>>;

/// The layout: `n` items in columns of `rows`, each group starting a new column. Content x starts at 0.
pub struct Geo<'a> {
    groups: &'a [Group],
    n: usize,
    rows: usize,
    col: f32,
}

impl Geo<'_> {
    fn spans(&self) -> usize {
        self.groups.len().max(1)
    }
    /// (start, items on show) of span `g`; a folded group shows none.
    fn span(&self, g: usize) -> (usize, usize) {
        self.groups.get(g).map_or((0, self.n), |x| (x.start, if x.closed { 0 } else { x.len }))
    }
    /// Its columns; the header takes one even where nothing is under it.
    fn cols(&self, g: usize) -> usize {
        self.span(g).1.div_ceil(self.rows).max(1)
    }
    fn group_of(&self, i: usize) -> usize {
        self.groups.partition_point(|g| g.start <= i).saturating_sub(1)
    }
    /// Where span `g` begins and how wide it is.
    fn block(&self, g: usize) -> (f32, f32) {
        let before: usize = (0..g).map(|k| self.cols(k)).sum();
        (before as f32 * self.col + g as f32 * GAP, self.cols(g) as f32 * self.col)
    }
    /// Content x of item `i`'s column, and its row.
    fn pos(&self, i: usize) -> (f32, usize) {
        let g = self.group_of(i);
        let (start, shown) = self.span(g);
        let k = if shown == 0 { 0 } else { i - start };
        (self.block(g).0 + (k / self.rows) as f32 * self.col, k % self.rows)
    }
    fn at(&self, x: f32, row: usize) -> Option<usize> {
        let mut left = 0.0;
        for g in 0..self.spans() {
            let w = self.cols(g) as f32 * self.col;
            if x < left + w {
                let (start, shown) = self.span(g);
                let k = ((x - left).max(0.0) / self.col) as usize * self.rows + row;
                return (x >= left && row < self.rows && k < shown).then_some(start + k);
            }
            left += w + GAP;
        }
        None
    }
    fn width(&self) -> f32 {
        let (x, w) = self.block(self.spans() - 1);
        x + w
    }
    /// The item `by` columns to the side in the same row, or the last one of a shorter column;
    /// over folded groups to the next open one. Stays put at either end.
    fn side(&self, i: usize, by: isize) -> usize {
        let (mut at, row) = (i, self.pos(i).1);
        for _ in 0..by.unsigned_abs() {
            let g = self.group_of(at);
            let (start, shown) = self.span(g);
            let c = (at - start) / self.rows;
            let in_col = |g: usize, c: usize| {
                let (start, shown) = self.span(g);
                start + (c * self.rows + row).min(shown - 1)
            };
            at = if by > 0 && (c + 1) * self.rows < shown {
                in_col(g, c + 1)
            } else if by < 0 && c > 0 {
                in_col(g, c - 1)
            } else {
                let open = |g: &usize| self.span(*g).1 > 0;
                let to = if by > 0 { (g + 1..self.spans()).find(open) } else { (0..g).rev().find(open) };
                let Some(g) = to else { return at };
                in_col(g, if by > 0 { 0 } else { self.cols(g) - 1 })
            };
        }
        at
    }
}

fn header_h(app: &App) -> f32 {
    if app.shown_groups().is_empty() { 0.0 } else { GROUP_LIST_H }
}

fn geo(app: &App) -> Geo<'_> {
    let b = app.lay.body;
    // The scroll bar has a strip of its own, so that a folder with one column more moves no rows.
    let rows = ((b.h - 2.0 * PAD - crate::scroll::STRIP - header_h(app)) / row_h()).max(1.0) as usize;
    Geo { groups: app.shown_groups(), n: app.tab().entries.len(), rows, col: col_w(app) }
}

/// Every column is as wide as the longest name, within reason; the whole name is in the tooltip.
fn col_w(app: &App) -> f32 {
    let t = app.tab();
    let key = (t.entries.as_ptr() as usize, t.entries.len(), app.prefs.show_ext);
    let w = t.names_w.get().filter(|m| m.0 == key).map_or_else(
        || {
            let w = longest(app);
            t.names_w.set(Some((key, w)));
            w
        },
        |m| m.1,
    );
    let w = w + crate::boxes::indent(app);
    let least = if app.shown_groups().is_empty() { WIDTH.0 } else { GROUPED };
    (w + BESIDE).ceil().clamp(least, WIDTH.1).min((app.lay.body.w - 2.0 * INSET).max(WIDTH.0))
}

/// The width of the longest name. Only the names with the most letters are measured.
fn longest(app: &App) -> f32 {
    const TRIED: usize = 32;
    let (t, dir) = (app.tab(), app.tab().dir());
    let mut by: Vec<(usize, usize)> = t.entries.iter().enumerate().map(|(i, e)| (e.shown(app.prefs.show_ext).chars().count(), i)).collect();
    if by.len() > TRIED {
        by.select_nth_unstable_by(TRIED, |a, b| b.cmp(a));
        by.truncate(TRIED);
    }
    let one = |&(n, i): &(usize, usize)| {
        let e = &t.entries[i];
        let path = e.path_in(&dir);
        let dots = crate::tags::mask(&path).count_ones() as f32;
        let name = app.gfx().map_or(n as f32 * 7.0, |g| g.measure(e.shown(app.prefs.show_ext), Font::Body));
        name + crate::cloudstate::room(&path, e) + if dots > 0.0 { 14.0 + 6.0 * dots } else { 0.0 }
    };
    by.iter().map(one).fold(0.0, f32::max)
}

pub fn item_rect(app: &App, i: usize) -> Rect {
    let (b, g) = (app.lay.body, geo(app));
    let (x, row) = g.pos(i);
    Rect::new(b.x + PAD + x - app.tab().scroll, b.y + PAD + header_h(app) + row as f32 * row_h(), g.col, row_h())
}

pub fn item_at(app: &App, x: f32, y: f32) -> Option<usize> {
    let b = app.lay.body;
    let down = y - b.y - PAD - header_h(app);
    if down < 0.0 { None } else { geo(app).at(x - b.x - PAD + app.tab().scroll, (down / row_h()) as usize) }
}

/// The header over its group's columns. It keeps to the left edge as long as any of them is there.
pub fn header_rect(app: &App, g: usize) -> Rect {
    let (b, geo) = (app.lay.body, geo(app));
    let (x, w) = geo.block(g);
    let r = b.x + PAD + x - app.tab().scroll + w;
    // Its label stands over the icons.
    let left = r - w - INSET / 2.0;
    let left = left.max(b.x.min(r - LABEL));
    Rect::new(left, b.y, r - left, GROUP_LIST_H)
}

/// How far the content reaches to the side.
pub fn width(app: &App) -> f32 {
    PAD + geo(app).width() + END
}

/// Where group `g` begins.
pub fn group_x(app: &App, g: usize) -> f32 {
    geo(app).block(g).0
}

/// The width of one column: a notch of the wheel.
pub fn column(app: &App) -> f32 {
    geo(app).col
}

/// From item `f` a column to the side, or with `page` as many as the window shows.
pub fn beside(app: &App, f: usize, right: bool, page: bool) -> usize {
    let g = geo(app);
    let by = if page { ((app.lay.body.w / g.col) as isize - 1).max(1) } else { 1 };
    let to = g.side(f, if right { by } else { -by });
    // Nothing further: to the very end, as a page does elsewhere.
    if page && to == f { if right { g.n.saturating_sub(1) } else { 0 } } else { to }
}

/// Where the name stands.
pub fn name_rect(app: &App, r: Rect) -> Rect {
    let x = NAME_X + crate::boxes::indent(app);
    Rect::new(r.x + x, r.y, r.w - x - INSET / 2.0 - 6.0, r.h)
}

/// Where it is renamed: a narrow column gives the field some of the next one.
pub fn edit_rect(app: &App, i: usize) -> Rect {
    let r = item_rect(app, i);
    let n = name_rect(app, r);
    Rect::new(n.x - 3.0, r.cy() - 9.0, n.w.max(180.0).min(app.lay.body.r() - n.x), 18.0)
}

pub fn paint(app: &mut App, c: &mut Canvas, t: &Theme) {
    let b = app.lay.body;
    if app.tab().entries.is_empty() {
        return crate::paint::empty_state(app, c, t, b);
    }
    let look = crate::paint::picked(app, t);
    let renaming = crate::win::renaming_index(app);
    for i in app.visible_items() {
        let r = item_rect(app, i);
        let cap = r.inset(INSET / 2.0, 1.0);
        let selected = app.tab().sel.is(i);
        if selected {
            look.draw(c, cap, 6.0);
        } else if app.kb && app.tab().sel.focus == Some(i) && app.focus == Focus::Content {
            c.round_stroke(cap, 6.0, t.focus, 1.5);
        }
        let e = app.tab().entries[i].clone();
        let path = app.tab().path_of(i);
        let (dim, faint) = crate::shell::dim(&e, || path.clone());
        let (ink, ground) = if selected { (look.ink, look.ground(t)) } else { (crate::paint::name_ink(app, t, &e), t.card) };
        crate::boxes::draw(app, c, t, i, selected.then_some(look));
        let icon = Rect::new(cap.x + 6.0 + crate::boxes::indent(app), r.cy() - 8.0, 16.0, 16.0);
        let own = crate::paint::own_icon(app, &e);
        crate::paint::item_icon(app, c, t, i, &e, own, icon, look.glyph.filter(|_| selected), dim);
        crate::overlay::draw(app, c, &path, &e, icon, dim);
        let mut name = name_rect(app, r);
        let on = look.glyph.filter(|_| selected);
        let cloud = crate::cloudstate::of(&path, &e);
        name = name.cut_right(crate::cloudstate::marks(c, t, name, cloud, if selected { look.ink } else { t.ink3 }, on, on.map_or(t.card, |_| ground)));
        let shown = e.shown(app.prefs.show_ext);
        let mask = crate::tags::mask(&path);
        if mask != 0 {
            // Right after the name, as in the list.
            let w = 10.0 + 6.0 * (mask.count_ones() as f32 - 1.0);
            let right = (name.x + c.measure(shown, Font::Body) + 8.0 + w).min(name.r());
            crate::paint::tag_dots(c, mask, right, r.cy(), t.ring(ground));
            name.w = (right - w - 6.0 - name.x).max(0.0);
        }
        if renaming != Some(i) {
            c.text(shown, name, Font::Body, crate::paint::with_alpha(ink, faint), Align::Start);
        }
    }
    crate::paint::group_headers(app, c, t);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Hit, Loc, View};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    fn group(start: usize, len: usize, closed: bool) -> Group {
        Group { label: format!("g{start}"), start, len, closed }
    }

    #[test]
    fn columns_fill_from_the_top_and_groups_stand_side_by_side() {
        let g = Geo { groups: &[], n: 7, rows: 3, col: 100.0 };
        assert_eq!([0, 2, 3, 6].map(|i| g.pos(i)), [(0.0, 0), (0.0, 2), (100.0, 0), (200.0, 0)]);
        assert_eq!((g.width(), g.at(150.0, 1), g.at(250.0, 1), g.at(-1.0, 0), g.at(10.0, 3)), (300.0, Some(4), None, None, None));
        // Beside: the same row, or the end of a shorter column.
        assert_eq!([(1, 1), (4, 1), (4, -1), (1, -1), (6, 1), (0, 5)].map(|(i, by)| g.side(i, by)), [4, 6, 1, 1, 6, 6]);
        // 4 items, a folded group, 2 items: the folded one keeps a column for its header.
        let groups = [group(0, 4, false), group(4, 5, true), group(9, 2, false)];
        let g = Geo { groups: &groups, n: 11, rows: 3, col: 100.0 };
        assert_eq!([0, 3, 9, 10].map(|i| g.pos(i)), [(0.0, 0), (100.0, 0), (300.0 + 2.0 * GAP, 0), (300.0 + 2.0 * GAP, 1)]);
        assert_eq!((g.at(210.0, 0), g.at(200.0 + GAP + 5.0, 0), g.at(300.0 + 2.0 * GAP + 5.0, 1)), (None, None, Some(10)));
        assert_eq!([(1, 1), (3, 1), (10, -1), (9, -2), (2, 9)].map(|(i, by)| g.side(i, by)), [3, 9, 3, 0, 10]);
        for i in [0, 1, 2, 3, 9, 10] {
            let (x, row) = g.pos(i);
            assert_eq!(g.at(x + 50.0, row), Some(i));
        }
    }

    fn app(n: usize) -> App {
        let mut app = App::new(Loc::Folder(r"Q:\nazvy".into()));
        app.offscreen = true;
        let t = app.tab_mut();
        (t.loading, t.view) = (false, View::Names);
        t.entries = (0..n)
            .map(|i| crate::fsys::Entry { name: format!("Soubor {i:03}.txt"), is_dir: false, size: 1, modified: 0, created: 0, attrs: 0, full: None, shell: None, origin: None, sized: false, label: None })
            .collect();
        t.icon_idx = vec![i32::MIN; n];
        t.sel = crate::sel::Selection::new(n);
        (app.w, app.h) = (1100.0, 700.0);
        app.relayout();
        app
    }

    #[test]
    fn keys_go_both_ways_and_the_view_follows() {
        let mut a = app(400);
        let rows = geo(&a).rows;
        let mut go = |vk, shift| {
            assert!(a.key(vk, false, shift, false));
            let f = a.tab().sel.focus.unwrap();
            let (r, b) = (a.item_rect(f), a.lay.body);
            assert!(r.x >= b.x && r.r() <= b.r() && r.y >= b.y && r.b() <= b.b(), "{f}: {r:?}");
            (f, a.tab().sel.count())
        };
        assert_eq!(go(VK_RIGHT, false), (0, 1));
        assert_eq!(go(VK_DOWN, false), (1, 1));
        assert_eq!(go(VK_RIGHT, false), (rows + 1, 1));
        assert_eq!(go(VK_UP, false), (rows, 1));
        assert_eq!(go(VK_UP, false), (rows - 1, 1), "over the top to the column before");
        assert_eq!(go(VK_RIGHT, true), (2 * rows - 1, rows + 1));
        assert_eq!(go(VK_LEFT, false), (rows - 1, 1));
        let page = go(VK_NEXT, false).0;
        assert!(page > 2 * rows && page % rows == rows - 1);
        assert_eq!(go(VK_PRIOR, false), (rows - 1, 1));
        assert_eq!(go(VK_END, false), (399, 1));
        assert_eq!(go(VK_NEXT, false), (399, 1));
        assert_eq!(go(VK_HOME, false), (0, 1));
        assert_eq!(go(VK_LEFT, false), (0, 1));
    }

    #[test]
    fn the_pointer_finds_names_columns_and_the_folder() {
        let mut a = app(400);
        for i in a.visible_items().into_iter().filter(|&i| a.item_rect(i).r() < a.lay.body.r()) {
            let r = a.item_rect(i);
            assert_eq!(a.hit(r.x + 20.0, r.cy()), Hit::Row(i));
        }
        let b = a.lay.body;
        assert_eq!(a.hit(b.x + 60.0, b.b() - 14.0), Hit::Empty, "under the columns");
        // The band takes whole columns, and what it took stays when the view moves on.
        let (from, to) = (a.item_rect(0), a.item_rect(geo(&a).rows + 2));
        a.mouse_down(from.x + 6.0, b.b() - 14.0, false, false);
        a.mouse_move(to.x + 40.0, to.y + 4.0);
        assert_eq!(a.tab().sel.count(), geo(&a).rows - 2 + geo(&a).rows - 2);
        a.mouse_up(to.x + 40.0, to.y + 4.0, false, false);
        // A notch is a column.
        a.wheel_at(b.cx(), b.cy(), -120.0, false);
        assert!((a.tab().scroll - column(&a) * crate::win::wheel_lines() as f32 / 3.0).abs() < 0.01);
        a.tab_mut().scroll = f32::MAX;
        a.clamp_scroll();
        assert_eq!(a.hit(b.r() - 20.0, b.y + 40.0), Hit::Empty, "after the last column");
    }

    /// A header keeps to the edge while its group is there, and folding takes the names away.
    #[test]
    fn grouped_names_fold() {
        let mut a = app(200);
        a.tab_mut().groups = vec![group(0, 120, false), group(120, 80, false)];
        a.tab_mut().scroll = column(&a) + 30.0;
        let (h, b) = (a.group_header_rect(0), a.lay.body);
        assert_eq!((h.x, a.hit(h.x + 20.0, h.cy())), (b.x, Hit::Group(0)));
        assert!(a.item_rect(0).y >= h.b());
        // The arrow of a header at the edge stays under the pointer: another click takes the fold back.
        let arrow = |a: &App| crate::paint::group_parts(a, a.group_header_rect(0), &a.shown_groups()[0]).1;
        let at = arrow(&a);
        for closed in [true, false] {
            assert_eq!(a.hit(at.cx(), at.cy()), Hit::GroupFold(0));
            a.mouse_down(at.cx(), at.cy(), false, false);
            a.mouse_up(at.cx(), at.cy(), false, false);
            assert_eq!((a.shown_groups()[0].closed, a.group_header_rect(0).x <= b.x), (closed, true));
        }
        // Quick clicks on it, too; on the label they fold once.
        for (x, closed) in [(at.cx(), false), (at.r() + 20.0, true)] {
            a.mouse_down(x, at.cy(), false, false);
            a.mouse_up(x, at.cy(), false, false);
            a.second_press(x, at.cy(), false, false);
            a.mouse_up(x, at.cy(), false, false);
            assert_eq!(a.shown_groups()[0].closed, closed);
        }
        assert_eq!(a.visible_items()[0], 120);
        a.tab_mut().sel.focus = Some(121);
        a.key(VK_LEFT, false, false, false);
        assert_eq!(a.tab().sel.focus, Some(121), "nothing open before it");
        a.reveal(3);
        assert!(!a.shown_groups()[0].closed);
    }
}
